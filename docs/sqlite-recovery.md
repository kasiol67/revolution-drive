# Revolution Drive · SQLite backup and recovery

**Implementation specification for Codex · Release 0.1.0**

It defines the expected behavior and acceptance tests. It does not certify that recovery has been implemented.

> **Restore automatically. Resume only after review.** On confirmed damage or loss of the sync database, restore the newest verified, compatible backup into an isolated local location without asking for permission. Compare it with current data, show the results and wait for an explicit user decision. Even a clean comparison with zero differences requires approval. There is no automatic resume.

Read [Recovery rules](#recovery-rules) first. Then use the relevant section for [backups](#backup-policy), [diagnosis](#diagnosis), [recovery](#recovery-procedure), [user approval](#review-and-resume), [index rebuilds](#index-rebuilds) or [tests](#acceptance-tests).

## Recovery rules

| Database | Responsibility | Response to confirmed damage |
| --- | --- | --- |
| `state.sqlite3` | Authoritative file mappings, cursors and durable operation records for all accounts | Pause synchronization for every account. Preserve evidence, restore a verified candidate, reconcile and obtain approval. |
| `drive-index.sqlite3` | Stream browsing data derived from Google Drive | Rebuild locally from a complete, verified remote inventory. Preserve durable naming and pending edits first. |
| `versions.sqlite3` | Local lookup index planned for 0.1.0 for file version history | Rebuild locally from the bound archive's manifests and verified content. Suspend pruning while the index is untrusted. |

A rebuild may finish automatically. If recovery paused synchronization, only a user who has reviewed the results may release that pause. Unaffected work may continue during an isolated index rebuild only when its independence is proven.

- Keep every database, backup, journal, WAL, SHM file, recovery candidate and diagnostic copy in verified **local** private application storage. Keep any SQLite temporary data in memory or within that storage. Reject remote or unverified storage, including a network-backed home or a redirected XDG path.
- Preserve unsent bytes, staging metadata, original identities, exclusions, conflict decisions, archive ownership and pending version transfers. Never clean these up to make room for a backup or repair.
- Recovery may write its private working data. It must not change synchronized files, Drive content, account configuration or version archives during analysis. Never infer a deletion from lost state, a missing path, inaccessible storage or an incomplete listing.
- Keep the [Trash-only policy](../AGENTS.md) and [sync rules](synchronization.md) in force. Recovery must never permanently delete a Drive item, empty Trash or submit a Trash request based solely on a restored mapping.

### Installation identity and startup

The phase 2 [state adapter](../crates/adapter-sqlite/src/lib.rs) and [Stream adapter](../crates/adapter-sqlite/src/drive_index.rs) could create missing files and tables when opened. Check installation identity and recovery status **before** [opening normal services](../crates/composition/src/lib.rs), creating a database, changing journal mode or migrating a schema.

Persist an installation ID and initialization record outside the databases. Recognize an existing installation through its profile, account configuration, backup inventory, staging and other durable evidence. Support the first upgrade of installations that predate the record. A missing marker alone never proves a new installation.

Only explicit first-time initialization may create an empty authoritative database. Open existing databases without a create flag. Treat a missing, zero-length or unexpectedly empty state database on a known installation as possible state loss. If identity is uncertain, enter recovery and keep writes disabled.

## Backup policy

Use the existing application data directory returned by the [configuration adapter](../crates/adapter-config/src/lib.rs). The usual native location is `~/.local/share/revolution-drive/`. Flatpak normally uses `~/.var/app/io.github.kasiol67.RevolutionDrive/data/revolution-drive/`. Check the actual filesystem and keep the directory outside all sync and archive roots.

| Backup of authoritative state | Trigger | Default retention |
| --- | --- | --- |
| Hourly | Every hour if committed state changed since the last hourly capture | Last 6 verified copies |
| Daily | Once per day | Last 7 verified copies |
| Before migration | Before each schema upgrade of a database containing durable state | Last 3 verified pre-migration copies |
| Before recovery | Before every restore or repair, including a manual restore | Keep until the recovery outcome is confirmed |
| Manual | User selects **Create backup** | List separately. Never silently rotate it as a scheduled backup. |

Allow users to configure the schedule and retention in **Settings → Advanced → Databases**. Mandatory pre-migration and pre-recovery safeguards remain in force. Run a due backup after startup when the database is healthy. Never back up a suspect or unreviewed candidate into the normal rotation.

Use separate local subdirectories under `backups/` for each class. Keep damaged originals under `recovery/damaged/<incident-id>/` for **30 days** by default. Never age out an unresolved incident, the only usable recovery source or evidence still needed to recover outstanding work. Show space usage and failed backup attempts. A failed backup must never displace a verified copy.

### Creating and validating a backup

1. Enable the `backup` feature alongside the existing `bundled` feature in the [SQLite adapter manifest](../crates/adapter-sqlite/Cargo.toml). Use the SQLite Online Backup API through `rusqlite` with a separate destination connection and a fresh private destination. Never copy a live main database file alone.
2. Copy in bounded steps off the GTK thread. Handle short lock contention with bounded retries. Require completion and successful finalization. On interruption, low space or I/O errors, keep the previous verified generations and report the failure.
3. Produce a self-contained snapshot. Close it and reopen it in isolation. Require the full checks below. Record the database kind, profile identity, schema version, snapshot ID, UTC time, byte length, digest and a committed generation read from the snapshot. Never select by filesystem modification time alone.
4. Publish the verified snapshot and its metadata durably under a unique name. Readers must ignore incomplete publications. Rotate older copies only after publication succeeds. Revalidate each candidate at restore time.
5. For a healthy source, require a verified snapshot before migration or manual replacement. A corrupt source may not support Online Backup. Preserve the quiescent original and its sidecars as an incident copy instead. Label it unverified and keep it out of the verified rotation. If the original is already missing, record that fact and preserve every remaining related file.

Regular backups of an index may stop only after all durable information has a tested independent source. Back up or migrate any irreplaceable index records before enabling automatic rebuilds.

## Diagnosis

| When | Checks |
| --- | --- |
| Every startup | Verify installation and recovery markers. Run `PRAGMA quick_check` on critical state before normal sync. |
| Daily in the background | Run full structural and application checks on each available database. Prevent overlapping maintenance runs. |
| Unclean shutdown | Let SQLite perform normal journal recovery on a coherent database set. Complete full validation before dispatching writes. Preserve suspect originals before investigating them. |
| Before and after migration | Check the source, verified backup and upgraded candidate. Roll back failed migration steps. |
| Backup, restore, rebuild or suspected damage | Run full checks on the isolated candidate before accepting it. |

For a full check, require `PRAGMA integrity_check` to return only `ok` and `PRAGMA foreign_key_check` to return no violations. Validate the expected schema, columns, indexes and `PRAGMA user_version` separately. Check account ownership, stable item IDs, duplicate-name assignments, parent relationships, cursors, journal states and staged file references in application code. The current schema has relationships that SQLite cannot check through foreign keys.

| Finding | Required action |
| --- | --- |
| Busy or locked database | Wait and retry within a bounded policy. Report continued contention. |
| Disk full, permission denied, read-only media, lost device or I/O failure | Pause unsafe writes and explain the storage problem. Recheck after the cause is resolved. |
| Unknown or newer schema, wrong database type or foreign installation | Refuse writes. Preserve the file and request a compatible application or verified profile. Never downgrade automatically. |
| Corruption signal, failed integrity check or inconsistent application records | Isolate the source and verify the diagnosis. Distinguish broken storage from ambiguous file mappings. |
| Confirmed corruption or missing critical state on an existing installation | Begin automatic recovery. |

A failed open alone must never trigger rollback to an older snapshot. Check known legacy version-zero layouts against actual columns and indexes. Apply supported migrations in order, updating each schema version in the same transaction. Verify migration on a disposable copy before replacing any working state.

## Recovery procedure

### 1. Pause and preserve

Close the shared synchronization path before displaying a notification. Cover GUI, CLI, D-Bus, background workers, Stream, retries, queued restores and cleanup. Stop new operations and request safe cancellation where possible. Record in-flight operations with unknown outcomes for reconciliation.

Persist an incident ID, affected databases, phase, candidate identity and review revision in a small durable local record **outside the databases and their backup rotation**. Track recovery, manual pause and mass-change protection independently. Every entry point must check these records before dispatch. If recording fails, keep writes blocked. Missing or inconsistent safety state on an existing installation requires review.

Obtain exclusive maintenance access across processes. Quiesce all users of the affected files and close database handles before filesystem replacement. Preserve the original database and any matching `-wal`, `-shm` and `-journal` files together in the incident directory. A WAL can contain committed changes. Never mix sidecars between generations. Keep the preserved set untouched and diagnose on a separate working copy. If preservation cannot complete, do not overwrite the source.

### 2. Restore the most recent usable snapshot automatically

Search verified copies from newest to oldest, regardless of rotation class. Check profile identity, database kind, completeness, digest, schema compatibility and logical integrity. Record the reason for each rejected candidate. Skip a bad newest copy and try the next valid one.

Restore the winning snapshot into a fresh `recovery/<incident-id>/candidate/` directory. Migrate the candidate if required, validate it again and record its generation. Never edit the original backup. A successful restore requires no user action and grants no synchronization permission.

### 3. Compare current data without changing it

Read the restored mappings, current account settings, actual local trees, current Drive metadata, pending files and available operation evidence. Reconcile every configured account and drive using stable IDs. Include shared drives, duplicate filenames, renamed folders, excluded subtrees, linked exports and pending Stream writes. Keep the restored cursor separate until a complete scan or verified change history covers the recovery gap.

| Observation | Recovery decision |
| --- | --- |
| A later upload is already present under its original ID | Record the existing outcome in the candidate. Do not upload a second copy. |
| A file was created after the snapshot or has an uncertain identity | Preserve it. Establish a unique mapping or ask the user. Equal names, timestamps or bytes alone cannot identify a Drive item. |
| A previously mapped item is absent on one side | Hold the discrepancy. Never generate a deletion or a restore from the old snapshot alone. |
| Both sides changed, permissions changed or a request outcome is unknown | Preserve both versions and pending bytes. Reconcile by original ID and revision. Show unresolved cases for review. |
| Offline, missing mount, authentication required or incomplete pagination | Show incomplete analysis and its cause. Allow read-only retry. Keep resumption unavailable. |

Never replay an old operation journal blindly. A snapshot can omit operations completed after it was taken. Keep a safe copy of newer evidence and never discard a pending upload because its row is missing from the snapshot.

**Example.** A 10:00 snapshot predates 100 uploads and 30 renames. At 10:45 recovery restores that snapshot. The comparison must identify the already completed uploads and renames where evidence permits, report ambiguities and send zero changes to Drive. The application remains paused even if all 130 operations are fully reconciled.

## Review and resume

### Required user interaction

Show the recovery report automatically when analysis finishes. If no GUI is available, expose the paused state through the CLI and present the report when the GUI opens. The application must remain usable for review even if the normal sync database cannot open.

> **Database restored. Synchronization is paused.**
>
> Revolution Drive restored a verified backup and compared it with your current files and Google Drive. Review the changes below. Synchronization will remain paused until you approve the current report.

Show the incident and report revision, affected accounts, selected backup time and age, reason for recovery, rejected copies, last confirmed state and comparison time. Show totals and expandable details for verified matches, new files, renames, missing items, pending uploads, conflicts, uncertain requests and proposed actions in each direction. Explain what will remain blocked and whether any operation was already in flight.

| Action | Behavior |
| --- | --- |
| **Review details** | Show the evidence and proposed changes. Resolve ambiguous mappings individually without modifying user files or Drive. |
| **Run analysis again** | Refresh the comparison and invalidate the preceding review. |
| **Keep paused** | Save the incident and allow later review. This is the safe default. |
| **Approve and resume synchronization** | Available only after the user has viewed the current complete report and resolved all blocking decisions. Require a deliberate action tied to that report. |

Closing the window, inactivity, pressing Escape, ordinary Resume, Sync now, reconnecting, restarting and automatic retries never count as approval. A background service cannot approve recovery. A user who selects a manual backup still reviews the results separately.

### Approval and activation

1. Bind approval to the current incident, candidate, report revision, affected accounts and reviewed inputs. Recheck for local changes, account changes, newer remote revisions and changes to pending operations. If the comparison is stale, invalidate approval and present updated results.
2. While all writers remain stopped, activate the validated candidate using a crash-safe local replacement procedure. Persist each phase so startup can distinguish the old, candidate and active generations. Keep the preserved original. Reopen and verify the active database before lifting the recovery pause.
3. Clear only the recovery pause after durable approval and a successful activation. Keep manual and mass-change pauses intact. A recovery approval cannot approve a mass-change alert, and the mass-change acknowledgement cannot approve recovery. If paused state is uncertain, keep synchronization stopped.
4. Replan from current evidence. Apply the normal conflict, exclusion, safety delay and Trash rules to every operation. Do not execute a cached list of proposed writes. On interruption before completion, return to review if the approved state cannot be proven current.

## When no backup is usable

Keep synchronization blocked and show **Start reconstruction**, **Show details** and **Close application**. Explain that reconstruction compares local and remote data and may leave unidentified files. Start it only on an explicit request. Build an isolated candidate from verified information. Never initialize an empty live database and launch a first sync.

SQLite recovery tools may be used on a disposable copy as a last resort. Salvaged rows are untrusted hints. They can contain obsolete or previously deleted records. Never use them alone to authorize an upload, overwrite, deletion or restoration. Preserve unresolved data and offer a retry. A reconstructed candidate follows the same full analysis and explicit approval procedure.

## Index rebuilds

- **Stream.** Move durable decisions from `index_local_names` into authoritative local state before treating the whole index as disposable. Until then, preserve those records and block ambiguous mappings. Rebuild in a new local database from complete Drive metadata. Keep pinned content, local edits, pending uploads and staging untouched. Do not fetch the complete contents of cloud files merely to rebuild the index.
- **Version history.** Verify the installation and archive binding. Read only committed manifests and verified content from the correct archive. Reconcile local pending records. If the archive is unavailable, incomplete or inconsistent, keep pruning disabled. Never create SQLite files on a CIFS share or treat a missing mount as an empty archive.
- Verify each replacement before switching readers. Keep the previous generation on failure. Rebuilding an index cannot clear another pause or authorize synchronization. Apply [versioning](versioning.md), [mass change protection](mass-change-protection.md) and [capacity reservations](storage-management.md#measure-and-reserve) throughout maintenance. Only private recovery work may proceed during recovery. No review releases another pause.

## Diagnostics and configuration

Add **Settings → Advanced → Databases**. For each database, display purpose, status, size, last successful check, last verified backup if applicable and any unresolved recovery. Distinguish a restored database awaiting approval from a healthy, actively syncing profile.

Offer **Check integrity**, **Create backup**, **View backups**, **Restore selected backup**, **Rebuild Drive index**, **Rebuild version history**, **View recovery report** and schedule and retention controls. Show progress and a safe cancellation point. Cancellation preserves the previous generation and never resumes sync implicitly. Keep reports free of credentials, tokens, upload session URLs and file contents. Keep account-specific paths inside the authorized review view.

Follow the [interface guide](interface.md) and [localization rules](localization.md). Use Fluent message IDs and parameters. Update all shipped catalogs. Keep application decisions independent of translated labels.

## Acceptance tests

Use disposable local databases initialized by the application, real temporary files, a simulated Drive, a controllable clock and injected faults. Capture attempted requests as well as successes. From the recovery pause until valid approval, assert **zero new Drive mutations, zero synchronized file mutations and zero archive pruning operations**. Permit only diagnostic reads and private recovery writes.

| Test | Required result |
| --- | --- |
| New profile, legacy profile, missing database, empty database and missing marker | Only a verified first-time setup creates empty authoritative state. Existing profiles cannot start an accidental initial sync. |
| Live WAL and interrupted backup | A completed copy includes committed changes. Partial copies never enter rotation. A previous valid backup survives a failed run. |
| Clock, retention and storage | Exercise hourly changes, unchanged hours, daily rotation, pre-migration retention, configuration, local-only storage and unresolved cases older than 30 days. |
| Resource failures | Busy, locked, disk full, denied access, read-only media and I/O errors do not silently restore an older snapshot. |
| Physical and logical corruption | Detect malformed databases, incorrect account mappings, broken references and invalid staging. A clean SQLite check alone is insufficient. |
| Migration failure | Verify legacy version-zero recognition, transactional rollback, unchanged original records and rejection of newer layouts. |
| Latest backup invalid | Skip corrupt, incomplete, foreign and incompatible candidates. Restore the newest usable copy automatically. Report the selection. |
| Snapshot predates later changes | Exercise the 100-upload and 30-rename example, duplicate names on two accounts, deleted files, exclusions and pending work. No blind replay. |
| Lost response and restart | Reconcile an already accepted upload, rename, Trash or restore by identity. No duplicate or repeated destructive action. |
| No valid backup | Keep all data. Require explicit reconstruction, then an independent review and approval. |
| Drive and version indexes | Test incomplete pagination, lost mount, corrupt manifest, duplicate-name assignments and pending uploads. Keep the original index until validation. |
| Zero differences | Restore and finish analysis with no differences. Assert that no worker resumes until the user views and approves the report. |
| Dismissal, stale approval and headless startup | Close the window, restart the service, try ordinary Resume and change a target during review. Reject stale or implicit approval. |
| Independent pauses | Restore a backup predating a mass-change alert. Approve recovery first and then repeat in reverse order. Each remaining pause still blocks sync. |
| Crash during recovery | Terminate at each durable phase, including candidate activation and the gap before clearing the pause. Restart into a consistent, recoverable state. |
| UI and privacy | Verify progress, report details, keyboard defaults, all shipped locales and redaction. No real credentials or user files. |

## Integration checklist for Codex

1. Link `docs/sqlite-recovery.md` from **Sources of Truth** in [AGENTS.md](../AGENTS.md). Under the existing **Mandatory Rules** heading, require automatic isolated restoration, read-only comparison and explicit approval of the current report before resuming synchronization.
2. Update [database.md](database.md) with the actual schema, backup layout and recovery markers. Align requirements, architecture, sync, interface, testing, versioning and mass-change documentation. Keep implementation status accurate. Never claim a planned journal or index exists before verification.
3. Retain the mandatory specialist workflow, independent security and contract reviews and a single active writer. After **every edit**, including documentation, tests, configuration and fixes, freeze the exact working tree and run `bash scripts/test-regression.sh` through the [full test procedure](tests.md) before the next edit.
4. Extend coverage for RC01–RC03, TR05, FS05–FS07 and related cases. Register new tests in the case map and Rust inventory as applicable. Preserve existing assignments and the separate Regression Tests and Release Readiness checks. Both must pass for Full regression.
5. Report tested revisions, simulated outcomes, remaining gaps and manual checks separately. Automated tests must never use a real Google account, production data or a real NAS.

## SQLite references

- [Online Backup API](https://www.sqlite.org/backup.html) and [completion and error handling](https://www.sqlite.org/c3ref/backup_finish.html)
- [Write-ahead logging and the WAL file](https://www.sqlite.org/wal.html)
- [Quick checks](https://www.sqlite.org/pragma.html#pragma_quick_check), [integrity checks](https://www.sqlite.org/pragma.html#pragma_integrity_check) and [foreign key checks](https://www.sqlite.org/pragma.html#pragma_foreign_key_check)
- [Result codes](https://www.sqlite.org/rescode.html) and [risks when copying database files](https://www.sqlite.org/howtocorrupt.html)
- [Recovery API and limits of salvage](https://www.sqlite.org/recovery.html)

## Acceptance tracking

[Regression cases](tests.md#data-protection-and-recovery) DB01–DB16 follow the table above in order. The [release checklist](requirements.md#acceptance-checklist) defines scope. See the [implementation sequence](architecture.md#release-gaps-and-proposed-sequence) for outstanding work.
