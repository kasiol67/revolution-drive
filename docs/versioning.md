# Revolution Drive file versioning and whole-file deduplication

**Implementation specification for Revolution Drive 0.1.0**

It defines the expected behavior and acceptance tests. It does not certify that the feature has shipped.

A verified [identity refresh](atomic-save-recovery.md#decide-once-per-verified-pair) with unchanged contents or a [filter change](temporary-files.md) alone creates no file version. Preserve required history and private displaced copies independently. Apply normal capture protections before an eligible content replacement.

Start with [Storage rules](#storage-rules). Then read only the section relevant to the task.

- [Local storage](#local-application-data) and [ownership](#archive-ownership)
- [File format](#archive-format), [deduplication](#whole-file-deduplication) and [capture policy](#capture-policy)
- [Transfer and retry](#publishing-and-recovering-a-version), [retention and restore](#recovery-retention-and-restore)
- [Repository integration](#integration-checklist-for-codex) and [acceptance tests](#minimum-automated-acceptance-tests)

The [project instructions](../AGENTS.md) and [test selection procedure](test-selection.md) apply to every edit.

## Storage rules

| Decision | Required behavior |
| --- | --- |
| Ownership | One installation owns one archive. A second installation cannot attach to it as a writer. Multiple computers sharing an archive are outside scope. |
| Accounts | Offer versioning separately for each account. Keep each account's content, history, pending data and cleanup independent within the one archive. |
| Deduplication | Store identical whole-file content once per account in the archive. Keep independent file identities and historical events. No block splitting or delta chains. |
| Archive location | Accept a local folder or a CIFS share already mounted by the user through the operating system. Never mount a share, request SMB credentials or change mount settings. |
| SQLite | All Revolution Drive databases stay in the local, private application data directory. This also applies to journals, WAL, SHM, temporary database files, backups and migration copies. |
| Offline operation | Keep pending versions in durable storage under a hidden directory in the user's local home. Drain automatically after verifying the returning archive and all dispatch conditions. |
| Privacy | Store original file bytes and archive metadata without application-level encryption. Explain this before opt-in. Existing OAuth and keyring protections remain mandatory. |
| Compatibility | Use Revolution Drive's own format. Google Drive Sync and Google Drive Sync Timeline have independent formats. No compatibility requirement, import or migration. |

Mirror waits for the safety delay before preparing a displaced copy for a reviewed overwrite. Recheck the reviewed version before publishing that copy. This does not implement archive retention or automatic publication.

Versioning is optional. [Mass change protection](mass-change-protection.md) and [database recovery](sqlite-recovery.md) suspend publication and pruning. Revalidate each pending version after the applicable reviews. Follow [queue and space limits](storage-management.md#pending-versions) before staging. A capacity failure holds the dependent mutation. Crash recovery, protection of unsent edits, account isolation and the Google Drive Trash rule apply even when history is disabled. Local retention must never generate a Google Drive operation.

## Local application data

Resolve the existing [application data directory](../crates/adapter-config/src/lib.rs) in the same way as [LocalServices](../crates/composition/src/lib.rs). Keep the path independent of the selected archive. Do not write into the executable directory or Flatpak runtime.

| Installation | Default application data directory |
| --- | --- |
| Native | `~/.local/share/revolution-drive/` |
| Flatpak | `~/.var/app/io.github.kasiol67.RevolutionDrive/data/revolution-drive/` |

Resolve `$XDG_DATA_HOME/revolution-drive/` at runtime. Validate the actual backing filesystem before creating or reopening any database, including during repairs and migrations. An XDG path, a path under home or a directory named `.local` does not prove locality. Inspect the resolved directory and mount, including bind mounts, symlinks and Flatpak filesystem views. Reject remote, ambiguous or unverified storage. If a valid local data directory is unavailable, stop the affected work and explain how to restore local storage. Never silently relocate or initialize an empty replacement database.

Keep SQLite temporary storage in memory or within the verified local application directory. Check the effective SQLite configuration. Never open a SQLite file from the network, even for read-only indexing. Reject archive and sync paths that overlap each other or private application data, including aliases. Keep version data out of every sync root.

### Responsibilities

| Local component | Owns |
| --- | --- |
| `state.sqlite3` | Authoritative sync identities and the required durable operation journal. Record the original account, file, operation and any required version ID before a dependent mutation. |
| `drive-index.sqlite3` | Existing Stream browsing index. Cache eviction and index rebuilds cannot remove history. |
| `versions.sqlite3` | Planned rebuildable lookup index for history, content references and search. Never use an index count alone to authorize deletion. |
| `versioning/pending/` | Durable pending bytes and the metadata needed to recover outstanding versions after a restart. Exclude from routine cache eviction. |

The third database is approved for the local index. The layout below describes the target format. Keep the existing databases local regardless of the index design. Follow [database recovery](sqlite-recovery.md) for schema versions, migrations and rollback. Never assume one atomic transaction across two databases, a filesystem and a NAS.

Put the pending directory under the hidden local home paths shown above. If a custom XDG directory would place pending files outside a hidden local home directory, use a validated private hidden home location for pending files. If none is available, pause affected work. Keep pending data separate from the configured destination even when both are local.

## Archive ownership

1. Generate a stable installation ID once per local user profile. Keep it across application restarts and upgrades. Store the archive binding outside the rebuildable index.
2. On explicit setup, initialize an empty, selected destination with `archive.json` containing the format version, archive ID and owner installation ID. Create it exclusively. Refuse an existing unknown, incompatible or foreign archive. Never initialize on reconnect.
3. Use a single local writer for GUI, CLI and background work. Serialize publication, retention and repair. Keep a second process from writing concurrently. An owner ID detects a mismatch and is not an authentication mechanism.
4. Before writing, verify the expected storage type, mount identity and archive marker. Revalidate on reconnect, mount changes and before cleanup. Use directory handles anchored to the verified location. Never write into the bare mount directory after CIFS disappears.
5. A missing marker, changed share, copied profile with uncertain ownership or competing writer requires review. Preserve queued data and disable archive writes and pruning. Never claim ownership automatically after reinstall or local state loss.

Changing the archive location is a migration of the existing binding. Keep outstanding work tied to its original archive ID. Do not switch to a second active archive. A deliberate transfer of ownership after loss of the installation needs a separate recovery decision.

## Archive format

The following paths are relative to the selected archive root. The archive contains ordinary files and JSON metadata only. Use opaque, stable identifiers for account directories. Persist the binding to the original account in durable local state. Require explicit reconciliation if that binding is lost. Never use an email address or a user-supplied filename as a storage key.

| Relative path | Purpose |
| --- | --- |
| `archive.json` | Archive identity, owner and supported format version. |
| `accounts/<account-key>/objects/sha256/<first-two-hex>/<full-digest>` | One immutable file containing the complete original bytes. |
| `accounts/<account-key>/versions/<YYYY>/<MM>/<DD>/<version-id>.json` | One committed history entry, dated by capture time in UTC. |
| `accounts/<account-key>/temporary/` | Unpublished, operation-specific files. Ignore these when listing committed history. |

Store all 64 lowercase hexadecimal SHA-256 characters. Derive the object path from the account and digest. Keep original filenames, case, extension and relative paths in metadata. This permits two filenames with different extensions to reference identical bytes. Offer a recovery export that reconstructs human-readable filenames from the manifests if the local index is lost.

### Example version record

This synthetic example describes exactly three bytes, `abc`, without a newline. A real record uses the installation's stable IDs. A file awaiting its first upload may have a null Drive file ID.

```json
{
  "schema": 1,
  "archive_id": "44244477-bf78-4e31-b782-55a210dd65ad",
  "account_key": "45ac34e3-1c0c-46c9-b7f1-c3213d58c1a8",
  "version_id": "947c9575-956a-4a2c-b20c-b5558842b479",
  "operation_id": "36666454-ff35-4ae3-85d8-c50045bd89c4",
  "local_file_id": "2a4916d8-bf3a-4171-8796-61d8207fc684",
  "drive_id": null,
  "drive_file_id": null,
  "original_path": "Documents/example.txt",
  "captured_at": "2026-12-23T12:00:00Z",
  "modified_at": "2026-12-23T11:58:00Z",
  "origin": "local",
  "reason": "content_change",
  "length_bytes": 3,
  "sha256": "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
}
```

Preserve the local file identity across a rename, move or later assignment of a Drive ID. Record the applicable drive and revision when known. Treat relative paths as display and restore metadata. Validate them before use. Reject absolute paths, traversal, links outside the destination and ambiguous identities. Never put tokens, OAuth settings, session URLs or keyring material into archive metadata or logs.

## Whole-file deduplication

Use Rust's `sha2::Sha256` with bounded reads, `serde_json` for manifests and `rusqlite` for the local index. Use the existing filesystem adapter and declare direct dependencies in the appropriate crate. No external deduplication daemon, filesystem-specific deduplication or command-line backup tool is required.

1. Capture a stable snapshot of the exact bytes being protected, streaming into a new private file while computing SHA-256 and length. Detect a changing or replaced source. Discard an incomplete attempt safely and retry from a stable snapshot. Never hard-link mutable user content into the archive.
2. Identify the logical file using the original account, stable local identity and mapped Drive identity. Compare the candidate with the most recent protected content for that file. Repeated notifications, identical saves, timestamp changes, renames and moves alone create no content version. Record path changes separately. Track the newest protected event across both committed and pending records so that A → B → A remains visible during an outage.
3. For each eligible change, assign a durable version ID once. Reuse it for retries. A return to an older value after an intervening change is a new history event.
4. Look up content by archive ID, account key, SHA-256 and length. Validate any candidate object's actual bytes before reuse. Compare byte for byte with the staged copy when matching an existing object. A mismatch, short read or unreadable object stops publication. Retain the staged source, report the problem and never overwrite an existing object.
5. If content is absent, publish a complete immutable object. Publish one independent manifest per logical version. Never deduplicate across accounts or merge Google Drive items because they have equal names or bytes.

| Observed state | New history entries | New archive objects |
| --- | ---: | ---: |
| Photo starts as A | 1 | 1 |
| A is saved unchanged | 0 | 0 |
| A changes to B | 1 | 1 |
| B is restored to A | 1 | 0 |
| A different file on the same account contains A | 1 | 0 |
| A file on another account contains A | 1 | 1 |

A one-byte difference creates a new digest. Store the complete file if that content is absent. Track logical history size, physical object usage and local pending storage separately.

## Capture policy

Offer per-account opt-in, capture on every stable observed content change or a user-selected interval per logical file. With an interval, coalesce intermediate changes and capture the latest stable eligible content when the interval expires, even if no further event arrives. Persist the pending decision across restart. Keep safety copies required for replacement and conflict handling independent of the frequency setting.

Capture the initial stable content of in-scope, locally available files. Retain a protected baseline before relying on future change notifications. A watcher cannot reconstruct overwritten bytes from a notification. Explain incomplete initial coverage and never promise to capture saves that disappeared between observations.

Protect local content before a sync operation overwrites or removes it. Recheck that the source still matches before replacement. In Stream, preserve pending writes and pinned data. Do not download the entire cloud drive to seed history or treat cache eviction as deletion. Distinguish exported Google documents from shortcuts. A shortcut contains no copy of the native document.

Follow the [sync rules](synchronization.md). An exclusion removes only verified synchronized copies, produces no cloud mutations and preserves existing history. Never allow archive housekeeping to empty Google Drive Trash or permanently delete a remote item.

## Publishing and recovering a version

The same procedure covers normal capture and recovery after CIFS downtime. A version is pending until its complete object and matching manifest have been verified at the bound destination.

| Step | Durable evidence and restart behavior |
| --- | --- |
| 1. Stage locally | Write a private temporary file and pending record containing the archive, account, operation and version IDs, digest, length and source metadata. Flush, publish and persist the record before allowing destructive replacement. Retain unpaired files for reconciliation. |
| 2. Wait if unavailable | If the correct mount or Flatpak access is absent, mark the version pending. Retry with bounded backoff and on reconnect. Keep the queue across restart, logout and account switching. Never redirect a queued version to the active account. |
| 3. Publish content | Revalidate ownership. Reuse an identical verified object or copy to a unique destination-side temporary file. Flush, close and verify it. Publish without replacing an existing object. Reopen the final object and verify its length and digest. |
| 4. Publish metadata | Write the manifest last through a destination-side temporary file. Flush and publish without replacement. Reopen and verify the full record and its object. If a previous attempt left the same version ID, require an exact semantic match. |
| 5. Acknowledge locally | Recheck archive identity and both destination files if the connection changed. Record success durably for the original operation and version. Update or rebuild the local index idempotently. On an uncertain result, inspect both destination files before retrying. |
| 6. Release local space | Only after verified publication and durable acknowledgement, remove that pending record and local bytes no longer needed by another pending version, upload, restore or unresolved conflict. Retry interrupted cleanup without creating new history. |

Never use a cross-filesystem move as the commit protocol. Use destination operations whose flush and non-replacement behavior has been verified for the target. An unsupported operation, uncertain write, disconnected session or failed readback leaves the local copy intact. An object without a committed manifest is not a visible version.

When local capacity is exhausted, keep every outstanding copy. Pause only the work that cannot proceed safely. Show the affected account, queued bytes, reason and retry action. Never evict unsent data to satisfy a quota. Pending data is private application data, not disposable cache.

## Recovery, retention and restore

**Rebuilding the index.** Read the verified archive marker and committed manifests. Check account boundaries, unique IDs, paths, lengths and object digests. Reconcile local pending records and the journal. Build a replacement index locally and activate it only after successful validation. Preserve the old index on failure. Never interpret an unavailable archive or an empty replacement database as evidence of deletion.

**Retention.** Apply user-selected age, count and space rules to eligible history entries. Serialize cleanup with publication and restore. Journal each removal and retire the manifest before considering object deletion. Recheck all remaining committed references, pending work, active readers and unresolved operations in that account. Reclaim bytes only after a complete, consistent scan proves the object has no references. On missing metadata, an interrupted scan, unavailable CIFS or a suspected corrupt index, suspend pruning. A shared object may free zero bytes when one entry expires.

**User controls.** Offer a settings page and a history window with a timeline, file search, version thumbnails and side-by-side photo comparison. Show pending and unavailable content distinctly. Disabling capture preserves existing history and outstanding transfers. Keep credentials and thumbnail caches outside the archive. Allow users to configure retention, capacity and exclusions independently of sync selection. Do not silently select a destructive retention limit. Use Fluent for all user-facing strings.

| Restore command | Required effect |
| --- | --- |
| Restore as a new version | Verify the selected bytes, protect the current state and recheck the account, mapping and remote revision. On a conflict, preserve both sides. Otherwise commit the restored content as a new event and synchronize through the normal journal. |
| Restore as a separate file | Preserve the current file. Choose an unoccupied destination and a new file identity. Explain that a copy in a synchronized folder will upload. |
| Save as | Export a verified copy to a user-selected location outside private storage. Default outside sync roots. Explain synchronization before saving into a watched folder. |

Use a destination-side temporary file and verify the result before replacing user data. Cancellation and errors preserve the original. Never edit archive objects through a viewer. A missing original mapping or a new file at the old path requires a fresh decision. Offer ZIP export for folders or multiple selections. Preserve relative paths, disambiguate duplicate names and include each selected version only once.

## Integration checklist for Codex

1. Add a link to `docs/versioning.md` in the **Sources of Truth** table in `AGENTS.md`. Under the existing **Mandatory Rules** heading, require local-only SQLite, a single owner and archive, account-scoped whole-file deduplication and verified publication before pending cleanup. Preserve lazy reading.
2. Update affected requirements, database, synchronization, interface, localization, Flatpak and test documentation in English. Describe actual schema changes in `docs/database.md`. Keep proposed behavior distinct from verified implementation. Reconcile any conflicting earlier descriptions.
3. Use the specialist and review rules. Apply [selection](test-selection.md) to every frozen edit via the [scripted cycle](test-operations.md#local-validation-command). Versioning behavior requires FULL.
4. Register new automated tests in the existing case map and Rust inventory as applicable. Preserve all prior cases and assignments. If extending the case inventory, update the classifier, documentation and tests together. Never hard-code a passing total or change the meaning of either CI verdict.
5. Keep Regression Tests and Release Readiness separate. Require both for Full regression. Keep real Google login manual. Record actual CIFS and installed Flatpak checks separately from simulations.

### Minimum automated acceptance tests

Use isolated temporary directories, real test files, disposable local SQLite databases, simulated Drive and a controllable storage adapter. Inject interruption at each publication step. Assert byte content, journal state, version counts, physical object counts and attempted remote operations after restart.

| Scenario | Expected result |
| --- | --- |
| Same content, renamed file, repeated event, timestamp-only change | Stable history and no duplicate object. |
| A → B → A, identical files under different IDs, identical bytes across accounts | Match the worked example. Restoring one item leaves its sibling untouched. |
| Empty file, large file, same size but changed bytes, source modified while reading | Bounded memory. Preserve empty files, detect real changes and never publish a mixed snapshot. |
| Matching digest key with deliberately incorrect stored bytes | Stop, preserve staged bytes and report the mismatch. Use a fixture with an incorrect object at the expected path. |
| Second writer, different installation, foreign marker or wrong mount at the same path | No archive writes or pruning. Preserve the local queue. |
| Remote XDG home, network bind mount, symlink to CIFS or unknown backing store | Refuse unsafe SQLite opens before file creation. No database or sidecar reaches the share. |
| CIFS unavailable, process killed, correct share remounted | Queue survives restart. Publish each version once, then release only unneeded local bytes. |
| Disconnect after object or manifest publication, failed flush or readback, mismatched manifest | No premature local deletion or duplicate event. Reconcile the original operation ID. |
| Local disk full, archive full, permission revoked or Flatpak access lost | Preserve pending versions and last complete user files. Report the affected scope. |
| Index lost or damaged, partial scan, interrupted retention, two versions sharing an object | Rebuild locally from verified records. Suspend unsafe cleanup. Keep bytes until the last reference is gone. |
| Interval expires without further writes, restart during interval, capture disabled | Honor the per-file policy. Preserve protected content and existing history. |
| Three restore commands, changed target, cancellation, concurrent edit and account switch | Correct identity and bytes, no unintended overwrite, cross-account write or duplicate upload. |
| Exclusion, cache eviction, account disconnection and pruning | Zero Drive mutations caused by archive maintenance. Preserve pending work and the Trash-only rule. |

### Implementation references

- [Application data conventions for Flatpak](https://docs.flatpak.org/en/latest/conventions.html)
- [XDG Base Directory Specification](https://specifications.freedesktop.org/basedir/latest/)
- [SQLite WAL and network filesystems](https://www.sqlite.org/wal.html)
- [SQLite temporary storage](https://www.sqlite.org/tempfiles.html)
- [RustCrypto incremental SHA-256](https://docs.rs/sha2/0.10.9/sha2/)

## Acceptance tracking

[Regression cases](tests.md#data-protection-and-recovery) VE01–VE13 follow the table above in order. The [release checklist](requirements.md#acceptance-checklist) defines scope. See the [implementation sequence](architecture.md#release-gaps-and-proposed-sequence) for outstanding work.

A mass incident prevents the current cache eviction, staged cleanup, reviewed copy publication and synchronized replacement paths from starting. Reconnecting storage cannot authorize a new effect. Archive retention and off-site version publication still require the future versioning implementation and separate verification.
