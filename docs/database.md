# Local state and recovery

## Physical layout

[LocalServices::new](../crates/composition/src/lib.rs) opens two SQLite files under `$XDG_DATA_HOME/revolution-drive/`. The adapter uses bundled SQLite via rusqlite 0.44.0, requests WAL and creates tables inline. Account metadata in `accounts.toml` and settings in `settings.toml` use the corresponding XDG config prefix. These files contain no login secrets by design. Neither database provides encrypted credential storage.

The following inventory comes from the embedded DDL and inspection of disposable databases. Each primary key creates an automatic index. There are no foreign keys, no unique local path constraint and no schema version ledger. Relationships are enforced by the application.

| File / table | Primary key, in order | Other columns and meaning |
| --- | --- | --- |
| state.sqlite3 / synced_items | account_id, item_id | selection_id, path relative to the account, kind, remote_modified, nullable remote_md5 (the local generated fingerprint for a Google document shortcut), local_size, local_modified, local_inode |
| state.sqlite3 / cursors | account_id | cursor for remote change detection |
| drive-index.sqlite3 / index_status | account_id | cursor and built time |
| drive-index.sqlite3 / index_drives | account_id, position | root_id and nullable name. NULL identifies My Drive. |
| drive-index.sqlite3 / index_items | account_id, item_id | name, kind, nullable size, md5 and url, modified, newline-separated ordered parents, can_edit, can_trash and legacy can_remove |
| drive-index.sqlite3 / index_parents | account_id, parent_id, item_id | Reverse membership index for folder enumeration |
| drive-index.sqlite3 / index_local_names | account_id, folder_id, item_id | Assigned local name for duplicate siblings |

[Mirror schema and migration](../crates/adapter-sqlite/src/lib.rs) use Unix nanoseconds for timestamps. [Stream schema](../crates/adapter-sqlite/src/drive_index.rs) adds the nonunique index `index_parents_by_item(account_id,item_id)`. The seven automatic primary-key indexes and this secondary index are the complete observed set. Stream has separate reader and writer connections. Explicit write transactions protect index replacement. The two files and TOML settings have no joint commit.

## Identity and pending work

The Google adapter maps `user.permissionId` to an internal account key. Never join or dispatch on the email, path, visible account or item name alone. The parent relation includes the account and stable child ID. Mirror uses saved paths and `assign_names_keeping`. Stream retains its local names across index rebuilds. Forgetting the account removes them. A contended best-effort name write may be lost. Two equal filenames are legal. An ambiguous mapping must block a mutation.

[Stream staging](../crates/adapter-localfs/src/staging.rs) pairs `staging/<account_id>/<key>.data` with `.json` metadata. An existing item records identity and base version. A new item records its parent. Incomplete pairs need recovery review. Offline selections are in settings. Mirror rescans and uses the cursor and mappings. Changed and already absent files keep their mappings during exclusion because a missing path may be an unprocessed rename. Before persisting a deselection that removes copies, the worker invalidates identity evidence for the affected mappings with the existing unknown-inode value `0`. It retains the original snapshots in memory for cleanup only. File removal starts after settings are saved. Even an interrupted or failed cleanup requires content verification on reselection. Keep the account, Drive ID and original digest. Re-adopt a copy at the old path only after a stable byte comparison with the mapped Drive content or generated shortcut. A rename or a matching timestamp and size cannot restore write authority. Shortcut digests come from the expected generated HTML, independently of the current file bytes. A remote deletion during that interval must raise a conflict on reselection. Never forget the retained mapping because a narrower scan finds neither the old path nor its remote ID. It has no durable mutation journal, exclusion cleanup intent, deferred conflict record or linked export revision. The index is replaceable metadata. Never discard pending bytes as part of rebuilding it.

## Upgrades and failure recovery

Open creates missing tables and inspects `pragma_table_info` before adding `local_inode INTEGER NOT NULL DEFAULT 0` to older databases. Zero means unknown. Initial DDL and migration are separate steps. In a disposable legacy schema, denying ALTER preserved prior rows but left the new cursors table. Retrying supplied zero inodes. The imported Rust tests also cover the legacy upgrade, reopening, cursor storage, locking and isolation. A full interruption and pending-work recovery test is outstanding.

On failed open or migration, stop the affected worker and retain the original database, WAL, settings and staging. Diagnose on an isolated copy. A missing database must trigger conservative reconciliation before any write. The inherited open path can create an empty store and lacks a separate lost-state marker. Never interpret that state as proof of deletion. Future migrations should be transactional and versioned, preserve both accounts, and introduce explicit operation, conflict, exclusion and export records with failure-injection tests before use. No new user-data migration is introduced here.
