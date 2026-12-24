# Local state and recovery

## Phase 2 physical layout

Before phase 3, [LocalServices::new](../crates/composition/src/lib.rs) opened two SQLite files under `$XDG_DATA_HOME/revolution-drive/`. The adapter uses bundled SQLite via rusqlite 0.44.0, requests WAL and creates tables inline. Account metadata in `accounts.toml` and settings in `settings.toml` use the corresponding XDG config prefix. These files contain no login secrets by design. Neither database provides encrypted credential storage.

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

## Inherited identity and pending work

The Google adapter maps `user.permissionId` to an internal account key. Never join or dispatch on the email, path, visible account or item name alone. The parent relation includes the account and stable child ID. Mirror uses saved paths and `assign_names_keeping`. Stream retains its local names across index rebuilds. Forgetting the account removes them. Phase 2 could lose a contended name write. Phase 3 propagates the failure and invalidates the affected listing. Two equal filenames are legal. An ambiguous mapping must block a mutation.

[Stream staging](../crates/adapter-localfs/src/staging.rs) pairs `staging/<account_id>/<key>.data` with `.json` metadata. An existing item records identity and base version. A new item records its parent. The metadata includes the original account, key and data inode. Reject missing ownership, unsafe links, inconsistent pairs and mismatched filenames. Preserve old records without this evidence for recovery review. Offline selections are in settings. Mirror rescans and uses the cursor and mappings. Changed and already absent files keep their mappings during exclusion because a missing path may be an unprocessed rename. Before persisting a deselection that removes copies, the worker invalidates identity evidence for the affected mappings with the existing unknown-inode value `0`. It retains the original snapshots in memory for cleanup only. File removal starts after settings are saved. Even an interrupted or failed cleanup requires content verification on reselection. Keep the account, Drive ID and original digest. Re-adopt a copy at the old path only after a stable byte comparison with the mapped Drive content or generated shortcut. A rename or a matching timestamp and size cannot restore write authority. Shortcut digests come from the expected generated HTML, independently of the current file bytes. A remote deletion during that interval must raise a conflict on reselection. Never forget the retained mapping because a narrower scan finds neither the old path nor its remote ID. Phase 2 had no durable mutation journal or deferred conflict record. Its index contained durable naming decisions. Exclusion cleanup intent and linked export revision remain outstanding in phase 3. Never discard pending bytes as part of rebuilding it.

## Historical upgrade behavior

The inherited open path created missing tables and inspects `pragma_table_info` before adding `local_inode INTEGER NOT NULL DEFAULT 0` to older databases. Zero means unknown. Initial DDL and migration are separate steps. In a disposable legacy schema, denying ALTER preserved prior rows but left the new cursors table. Retrying supplied zero inodes. The imported Rust tests also cover the legacy upgrade, reopening, cursor storage, locking and isolation. A full interruption and pending-work recovery test is outstanding.

On failed open or migration, stop the affected worker and retain the original database, WAL, settings and staging. Diagnose on an isolated copy. A missing database must trigger conservative reconciliation before any write. The inherited open path could create an empty store and lacked a separate lost-state marker. Never interpret that state as proof of deletion. The versioned migration described below supersedes this historical procedure. Require failure injection for future exclusion and export records.

## Approved phase 3 design

Keep independent SQLite responsibilities. Treat `state.sqlite3` as authoritative for mappings, cursors and operations. Treat `drive-index.sqlite3` as a rebuildable projection for Stream browsing. This separates heavy index rebuilds from mutation commits. Avoid requiring a joint commit across WAL databases. Move any naming decisions required for durable identity into authoritative state before treating the entire index as disposable. Never rebuild a pending upload from cache alone. Compare lock contention and recovery time on representative drives before considering consolidation.

Both inherited schemas have `PRAGMA user_version=0`. Introduce independent schema versions and transactionally apply ordered migrations, including version increments. Identify known version-zero layouts by actual columns and indexes. Stop writes for unknown or newer layouts. Preserve a consistent backup and verify recovery on disposable copies with two accounts, duplicate names, injected failures and interrupted upgrades.

Put a durable operation journal in `state.sqlite3`, outside the rebuildable index. Record a unique operation ID, account, drive, stable item or parent ID, intent, base revision, staged data reference and digest, retry state and evidence before dispatch. Commit confirmed results, mapping changes and journal acknowledgement together. After a timeout or crash, inspect the original remote identity and revision before retrying. Hold uncertain creates, restores and conflicts for review. Never retry by filename, transfer an operation to another account, or discard unacknowledged bytes. Keep login data and upload session URLs out of this journal. The inventory above describes the starting point. See the implementation boundaries below.

## Recovery and related state contracts

The [backup and recovery specification](sqlite-recovery.md) requires installation identity, initialization, independent pauses, incident phase and reviewed revision outside backup rotation. Validate private local storage before every open. Preserve matching sidecars under recovery/damaged per incident. Use separate hourly, daily, pre-migration, pre-recovery and manual classes under backups. Require verified online snapshots and retain previous usable generations during failures. On confirmed loss or damage restore a compatible verified backup into an isolated incident candidate automatically if one is available. Compare every account without mutations, then require a fresh, complete, explicitly approved report before activation, even for zero differences.

Keep [mass incidents](mass-change-protection.md) independent of restored state. Track the original operation, version and archive binding outside the rebuildable [versions.sqlite3 lookup index](versioning.md#responsibilities). Rebuild only from verified committed manifests, objects and pending evidence. Keep versioning/pending in private hidden local home storage. Apply [space checks](storage-management.md#space-checks) to backups, migrations, staging and recovery. No generic cleanup may touch these records.

## Phase 3.1 storage requirements

- Keep setup history and former roots outside the database rotation. Write and verify a new profile generation separately from the preserved originals. Make interrupted reconfiguration recoverable with no implicit activation. A change to an account list must never overwrite the installation marker of a known earlier generation.
- Bind proposed choices to the exact incident, candidate, identity and evidence. Store those choices independently of an untrusted snapshot. Track unresolved blockers separately from the total differences seen. Preserve a reason for each rejected action. If durable evidence cannot be saved, keep the pause.
- Persist [upload retry state](synchronization.md#upload-retries), the deadline, verification outcome, issue identity and reminder status. Use stable local references for notification targets. Store neither secrets nor session URLs. Reconcile pending work across process death. If the schema changes, upgrade transactionally after a verified backup and a migration rehearsal.
- Check for partial loss of mappings and journal entries as well as a completely emptied table. Exercise missing individual rows in otherwise populated tables. Distinguish legitimate retirement from unexplained loss using durable consistency evidence. Document which cases remain undetectable. Never use an ambiguous absence to infer deletion.
- Complete safe replacement of a damaged Stream projection only after its authoritative names and pending edits are protected and the isolated rebuild is fully verified. A delayed creation receipt cannot revive stale metadata or authorize a write to an obsolete identity.

## Phase 3 implementation

[Profile startup](../crates/adapter-sqlite/src/profile.rs) checks local storage, installation.json and recovery.json before normal services. An exclusive directory lock coordinates maintenance. Normal handles share a lease. Existing files open without CREATE. Only an explicit setup action on an empty profile without account, settings, credential or state evidence selects initialization. A failed initialization, ambiguous marker or unknown layout stops startup.

[Schema validation](../crates/adapter-sqlite/src/schema.rs) compares catalog object types, names, owning tables, SQL tokens and ordered column metadata with disposable reference layouts and checks integrity, foreign keys and selected application relationships. The state and Stream versions are independently 1. Both add a singleton identity with profile and generation. State retains synced_items and cursors and adds stream_names keyed by account, folder and item with a unique sibling name. A legacy Stream migration copies naming decisions into state before dropping index_local_names. The Stream projection retains the other four original tables. The versions.sqlite3 projection is still planned.

State also defines operations keyed by operation_id, with account, drive, item and parent evidence, replacement ID, original provider name or intended provider name, intent, local path, revision, staging, digest, version, phase, attempts, retry time and result. The operation_queue index covers account, phase and retry time. A partial unique index allows one open conflict per account, item, path and reason. Resolved revisions and decisions remain as history when a path is reused. Table presence alone cannot guarantee dispatch coverage.

[Backups](../crates/adapter-sqlite/src/backup.rs) use bounded Online Backup steps, closed standalone files and a final JSON manifest with SHA-256. Startup checks hourly and daily classes under backups. Manual snapshots are separate. Before upgrading a legacy layout, the adapter verifies a pre-migration snapshot and rehearses on a disposable copy. The live schema and version change together.

[Recovery](../crates/adapter-sqlite/src/recovery.rs) preserves damaged state and matching sidecars under recovery/damaged and prepares a verified candidate under the incident directory. The incident record blocks service startup. The comparison API accepts stable inventory evidence. Activation requires a viewed current report, complete unchanged evidence and zero unresolved differences. It invalidates stale cursors and keeps the previous files. Interactive conflict decisions, reconstruction of missing identities, configurable scheduling and extended crash coverage require further work. Never remove the incident record manually to bypass review.

If the Stream projection is missing after name migration, exclusive startup moves any detached sidecars together under recovery/damaged before creating an unbuilt index. It never attaches those sidecars to a fresh projection. An unverified legacy index cannot use this path.

[Journal transitions](../crates/adapter-sqlite/src/journal.rs) run in immediate transactions. Duplicate enqueue returns only a matching queued or deferred intent. Dispatch claims that exact revision. A bounded retry schedule is for proven pre-dispatch failures only. Exclusive startup converts interrupted sends to uncertain. Confirmation and Mirror mapping changes commit together. Cursor advancement refuses pending work. A lost create response currently needs review, even when a name and digest match. A path is never a substitute for provider identity.

A refused local removal with a proven unchanged outcome ends in preserved. Keep the mapping and remote-deletion conflict. An interrupted or unverified removal instead remains uncertain.

Application services reject volatile backing storage before opening the profile. Disposable fixtures run on isolated temporary filesystems. Leases bind both open file identities. A lock serializes authority changes and a durable generation floor detects rollback. The installation marker holds a distinct provisional generation during COMMIT. Exclusive startup clears it only when the supported database proves the old or the committed generation. Recovery rollback restores the original inode and generation without clearing other pauses. Incomplete setup retains original file requirements and can continue recognized layouts under exclusive access. An inaccessible generation stops backup selection. Activation rejects unexpected candidate sidecars and preflights every original before replacement.

The background host checks for maintenance on active polling cycles at least a minute apart. A dedicated blocking worker validates both databases and evaluates hourly and daily backup classes. The same cross-process lock serializes manual and scheduled copies. An error pauses the host and reports the failure.

Approval prepares a distinct activation file and keeps the reviewed candidate immutable. Interruption during activation, verification or final marker publication returns the original set to its previous location under exclusive access, invalidates the consent and requires a new comparison. An ambiguous file set stays blocked. Failed preservation or selection is retried with a separate evidence directory. Pre-migration retention keeps the newest verified capture and two earlier verified captures per database.

The [recovery session](../crates/composition/src/recovery.rs) obtains a fresh account revision, configuration, selected Mirror trees, local digests and provider identities without the normal dispatcher. Stream surveys enumerate metadata and check saved item and parent identities. The SQLite adapter independently gates on staging, conflicts, pending operations, orphaned accounts and lost generations. A generation gap is held for review even if the visible listings match. Current recovery cannot resolve such a gap automatically.

Background verification writes a maintenance marker before the first check. Every client must stop while the marker exists. After interruption or a failed check, only an exclusive startup with both databases revalidated and successful backup checks may remove the matching marker. Stream recovery checks assigned names against the original item and folder or virtual shared-drive root. Production Stream uploads bind the stage key and fingerprint, validate provider size and digest and recheck unchanged staging before cleanup.

The host persists a manual pause separately from recovery. Reopening for inspection does not enable dispatch. Only explicit Resume can clear the manual flag. A provisional COMMIT cannot be resolved from an older backup after state loss. Quarantine remains in effect. SQLite subdirectories stay on the profile device. A required version reference in an operation blocks dispatch until support for verified capture is implemented.

The original phase 3 reconstruction request could only prepare an isolated schema. It is superseded by [explicit reconfiguration](sqlite-recovery.md#when-no-backup-is-usable). A missing or unreadable database alone never authorizes fresh initialization.

Under an installation, open descriptors must match both the device and Linux mount ID of their parent. Unknown mount identity or a nested bind mount blocks access, including on the same filesystem. A busy maintenance lock stops the attempted operation without selecting an older snapshot.

Settings validation compares the device and filesystem-relative locations of the synchronization root and private directories. It resolves paths through the mount IDs of existing ancestors, including bind mounts above the installation. Unavailable mount evidence blocks validation before setup and profile replacement.

The state journal loads unresolved content conflicts per account before reconciling pending operations. The reason is independent of the UI language. A local inode, when available, supplements the original path, provider ID and saved revision. Mapping removal and dispatch check unresolved records in the write transaction. Deselecting can invalidate an inode without releasing a conflict. An exact confirmed Trash or a separately verified uncertain result records the corresponding decision. Neither clears a conflicting version.

A state-only legacy installation may migrate only when no Stream configuration, pins, pending files or detached index sidecars require the lost naming evidence. The client supplies mode and pin information before the first upgrade. An incomplete upgrade applies the same guard. Once the transfer is verified, an absent projection can be rebuilt separately.

An acknowledged folder Trash retires deletion prompts for the exact saved revision of each verified member. Other revisions, accounts and content decisions stay untouched.

Both the dispatch claim and capacity deferral compare the saved retry deadline in their transactions. An early rescan cannot consume the retry budget.

Unnamed Stream operations reserve the provider item ID. Creates and moves still reserve the destination parent and visible name. An outstanding item update cannot prevent unrelated sibling operations solely because the parent matches.

State schema v1 records which of the five authoritative tables contain evidence. Check that record before a write, during startup and when validating snapshots. Refresh it in the transaction that changes the data, including migration, name transfer and cursor invalidation. After layout, identity, integrity and record validation, unexpected loss of table contents requires isolation. Missing occupancy evidence or newly populated tables without a recorded commit stop processing without selecting a backup, even when other tables lost data. This check cannot prove the completeness of a partially populated table. A mass pause permits preparation of an isolated recovery candidate while still blocking normal operation. Recovery approval preserves the original incident.

Each open profile pins both SQLite schema cookies from the same snapshots used to validate their respective layouts. Dispatch rechecks user versions, cookies and owners for both files. Each immediate write transaction verifies its own database before mutation. A newer version or changed layout stops clients before the next maintenance cycle. Only reopening with full validation can establish new pins.

Stream persists all displayed Drive ID assignments, including unnumbered names, before publishing the directory. A stale folder write fails the transactional comparison with the last observed assignments. Pinning before the first mount also records names. The v0 transfer reads a consistent snapshot, keeps explicit exceptions and derives plain names from indexed membership for complete accounts. Ambiguous unrecorded collisions stop the transfer and retain the original index for review.

Stream rebuilds reject duplicate IDs, malformed membership, repeated roots and empty cursors. Both directions of parent membership, schema and ownership are checked in the private write transaction before publication. Readers retain the previous generation on failure. Incremental drive roots, ordered changes and the feed cursor commit together. Separate database file replacement for a damaged projection remains pending.

A cached listing can predate an offline pin. A changed or missing assignment triggers an uncached membership check. If that check fails, reserve missing names without showing absent items and refuse ambiguous renames. Only successful fresh membership can retire a missing name. Never infer a Trash request or unpin from this check.

A private installation-bound manual-pause.json records Pause independently of the SQLite writer. Dispatch checks both the installation flag and the marker under the manual lock. Explicit Resume validates the profile and other pauses under the writer lock. If marker publication fails after locking, the host keeps the lock and reports the error. A failed disk write cannot guarantee a pause across restart.

A Stream folder Trash intent reserves the sorted member IDs, including the root, in its digest field. The recorded set blocks overlapping item, parent and replacement claims while the operation is pending. Active and recovered stages and unresolved content holds must pass inspection before the request. Confirmed unrelated operations remain independent.

A child hidden by a change in content availability keeps its recorded name in Stream and during pinning. Filter it only from the displayed and selectable entries. Check raw IDs for duplicates before display filtering.

Pause requests stop dispatch on the requesting lease immediately. The host waits off the async executor for short manual reader sections to finish. Dispatch checks the durable marker after database validation. An explicit successful Resume clears a manual hold only if independent safeguards allow it.

Reject blank account IDs or cursors at the Mirror state writer before changing the profile. A rejected update retains the last complete cursor. A byte-verified reappearance uses a single conditional transaction to replace the exact prior mapping and retire only its matching undecided deletion prompt.

The Mirror cursor writer checks pending operations and undecided conflicts in the same transaction. An unresolved row for another account does not block a verified cursor.

Every Stream recovery survey validates account-wide root and item identities, parent types, drive ownership and acyclic membership before comparison. A shared item with an invisible parent remains an observation. Only a complete, unique chain to the recorded drive can validate a durable Stream name. Repeat the same inventory checks for explicit activation.

Validate all Stream parent edges in each account, including disconnected components, on opening or migrating a projection and before publishing a rebuild or ordered batch. Reject cycles and known nonfolder parents. Invisible parents alone are not proof of corruption. Validation uses memory proportional to the membership graph. A new Stream upload or folder also snapshots known IDs before dispatch. Large accounts still require performance and peak memory testing.

Stream receipt checks include IDs reserved in prior tree manifests and parent-only evidence. Projection publication after journal confirmation conditionally inserts the new item or accepts an identical projection. A newer conflicting observation is never overwritten by that publication.

Mirror recovery requires consistent drive roots, parentless canonical roots and exactly one observed parent per nonroot edge, including ancestors of the selection. Compare each current provider item, ordinary file length, digest and stable local metadata on both surveys. An ordinary reconciliation can still present an ambiguous multi-parent update as a conflict.
