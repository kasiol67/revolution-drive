# Revolution Drive · SQLite backup and recovery

**Implementation specification for Codex · Release 0.1.0**

This guide describes the approved behavior and acceptance tests. For the current implementation, see [database status](database.md#phase-3-implementation).

> **Restore automatically. Resume only after review.** For confirmed loss or damage, restore the newest verified, compatible copy in isolation if one exists. Compare it with current data, show the results and wait for an explicit user decision, even at zero differences. If a complete search confirms that no usable backup exists, follow [account reconfiguration](#when-no-backup-is-usable).

## Automatic backup policy

**For users.** These backups protect your sync records and file associations. They do not contain your documents. Optional [file version history](versioning.md) has its own schedule and storage. There is no schedule to configure.

| When a copy is made | How many are kept |
| --- | --- |
| [Technical point](recovery-points.md#when-to-capture) on volume or changed-state triggers | Two newest verified points |
| Once per hour if the saved state has changed | Six most recent verified hourly copies |
| Once per day while the app runs | Seven most recent verified daily copies |
| Before a database upgrade | Up to three verified copies for up to 30 days after successful migration, except protected evidence |
| Before a restore or repair | Until the outcome is confirmed |
| Legacy manual copies | Keep readable and protected. No new manual captures |

If the computer was off, the app checks what is due when it starts or wakes. It makes only the currently due copies, even if several intervals have passed. Each new copy must pass verification before an older one can be retired. A failed copy leaves earlier good copies intact. A damaged database is preserved separately.

Find the copies under `backups/` in the [local app data folder](#backup-policy). **Advanced → Diagnostics → Databases** shows health, last successful backup, verified count and space used. It offers integrity checks, read-only inspection and verified recovery. [Safety dependencies](recovery-points.md#retention-and-protected-state) take priority over expiry. If a copy fails, open **Problems** for the reason and the safe next step. A backup can be restored automatically. Synchronization stays paused until you review the report and approve. [If every usable copy is lost](#when-no-backup-is-usable), keep your old files and set up the accounts in new empty folders.

Read [Recovery rules](#recovery-rules) first. Then use the relevant section for [backups](#backup-policy), [diagnosis](#diagnosis), [recovery](#recovery-procedure), [user approval](#review-and-resume), [index rebuilds](#index-rebuilds) or [tests](#acceptance-tests).

## Recover without starting over

A verified older copy keeps your existing accounts and folders. The app checks its [independent local journal](operation-journal.md) and compares current data. It can identify a routine background check separately from a queued transfer. If a newer copy becomes available, choose **Look for newer backups**. The app checks again, even if it already selected a copy. A change to the selected copy requires a new comparison and approval.

Open **Review differences** and inspect every file that needs a decision. A deferred item keeps sync paused, even if you filter it out. Review the final report and approve it separately. Zero differences still require your approval. If evidence is missing, keep the pause and use the next step shown in [Diagnostics](diagnostics.md). A missing interval alone never requires a new profile.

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

Only verified first setup may initialize a first profile. The separate [reconfiguration flow](#when-no-backup-is-usable) can create a fresh, isolated profile after confirmed loss. Open existing databases without a create flag. Treat a missing, zero-length or unexpectedly empty state database on a known installation as possible state loss. If identity is uncertain, enter recovery and keep writes disabled.

## Startup decision

Resolve the following states before using any normal database creation path. Persist an installation identity, completed setup state and prior root identities outside SQLite and its backup rotation in protected local storage. Record root changes safely and retain the history needed to reject previous destinations. Do not store credentials there.

| Evidence | Required outcome |
| --- | --- |
| First setup on a verified accessible empty profile with no previous-use evidence | Show normal onboarding. Require a deliberate initialization. No loss warning. |
| Healthy existing profile and **Add account** | Use ordinary account setup without a recovery prompt or reset. |
| Access denied, unavailable mount, locked storage, out of space, unreadable backup location or uncertain initialization | Explain the actual condition. Retry diagnosis and keep dependent writes paused. Never declare all copies lost from incomplete evidence. |
| Newer or unknown schema or foreign installation | Require compatible software or the correct profile. No downgrade or silent reset. |
| Only a rebuildable index is damaged | Follow [index rebuilds](#index-rebuilds). Keep the authoritative state, durable names, pins and pending writes intact. |
| Confirmed loss of authoritative state with a valid bound copy | Pause every account and automatically restore in isolation. Present one report. |
| Older verified copy or unresolved journal interval | Follow [interval reconciliation](operation-journal.md#reconcile-a-snapshot-gap). Preserve account settings and roots. Keep unsafe actions blocked and enable another search even with a selected copy. |
| Confirmed loss with a complete search and no usable copy | Require [new account setup](#when-no-backup-is-usable) for all affected accounts. Never guess old associations. |

A completely erased installation may be indistinguishable from a new one. Do not claim detection without evidence. Avoid adopting pre-existing files on first setup. In ambiguous situations keep the old data isolated and ask for review.

## Backup policy

Use the existing application data directory returned by the [configuration adapter](../crates/adapter-config/src/lib.rs). The usual native location is `~/.local/share/revolution-drive/`. Flatpak normally uses `~/.var/app/io.github.kasiol67.RevolutionDrive/data/revolution-drive/`. Check the actual filesystem and keep the directory outside all sync and archive roots.

Implement the [automatic backup policy](#automatic-backup-policy) as a fixed application policy. Check at startup, on wake and regularly while running, even if a healthy profile has a manual sync pause. Compute due time from verified generations and durable capture times. Handle clock jumps and restarts. Coalesce missed work, prevent overlapping runs and never loop to replay missed hours. A single verified capture may satisfy coincident schedules if both independent retention rules remain correct. Never rotate in a suspect source or unapproved candidate. A failed capture remains due and retries with bounded delay when safe. Report a persistent problem without opening a dialog.

Use separate local subdirectories under `backups/` for each class. Keep damaged originals under `recovery/damaged/<incident-id>/` for **30 days** by default. Never age out an unresolved incident, the only usable recovery source or evidence still needed to recover outstanding work. Show space usage and failed backup attempts. A failed backup must never displace a verified copy.

Capture [a consistent position and both counters](operation-journal.md#snapshot-and-retention) for each new authoritative backup. Verify outstanding dependencies across the cut. Pin required journal segments for every retained snapshot and open incident before rotation. Keep incomplete legacy history explicit.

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

Follow [the snapshot gap procedure](operation-journal.md#reconcile-a-snapshot-gap). Use independently verified evidence to recover internal state without executing the recorded operations. Allow read-only redetection at any safe review point. Revalidate all candidates and the original evidence. Never overwrite an existing working candidate in place. Selecting another verified copy expires the previous approval.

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

Apply [the shared decision gate](diagnostics.md#shared-decision-gate). A foreground user reviews the current report and the exact affected rows before deciding. Merely fetching or rendering details does not count. All outstanding files require explicit valid decisions before a separate final approval. Filters never alter the count. Require durable saves, complete comparison and fresh verification across every client.

Show the recovery report automatically when analysis finishes. If no GUI is available, expose the paused state through the CLI and present the report when the GUI opens. The application must remain usable for review even if the normal sync database cannot open.

> **Database restored. Synchronization is paused.**
>
> Revolution Drive restored a verified backup and compared it with your current files and Google Drive. Review the changes below. Synchronization will remain paused until you approve the current report.

Show the incident and report revision, affected accounts, selected backup time and age, reason for recovery, rejected copies, last confirmed state and comparison time. Show totals and expandable details for verified matches, new files, renames, missing items, pending uploads, conflicts, uncertain requests and proposed actions in each direction. Explain what will remain blocked and whether any operation was already in flight.

| Action | Behavior |
| --- | --- |
| **Review details** | Show the evidence and proposed changes. Resolve ambiguous mappings individually without modifying user files or Drive. |
| **Run analysis again** | Refresh the comparison and invalidate the preceding review. |
| **Look for newer backups** | Search every class again even after selection or restart. Preserve the current candidate if the search is incomplete. |
| **Keep paused** | Save the incident and allow later review. This is the safe default. |
| **Approve and resume synchronization** | Available only after the user has viewed the current complete report and resolved all blocking decisions. Require a deliberate action tied to that report. |

Closing the window, inactivity, pressing Escape, ordinary Resume, Sync now, reconnecting, restarting and automatic retries never count as approval. A background service cannot approve recovery. A user who selects a manual backup still reviews the results separately.

### One report for every account

Keep one review window per recovery incident. Group differences by account, folder and file. Show both versions, timestamps, sizes, paths, availability, pending transfers, direction, proposed effect and unresolved count. Offer search, filters, sorting, previews where supported and selection of multiple compatible rows. Use a single summary even for thousands of differences. Never open a dialog per file.

Use [the conflict choices](interface.md#3-problems-and-conflicts). For two verified regular versions offer local, Drive, both and later. For one-sided differences offer only applicable download or upload actions after proving identity and intent. Treat a disappearance or an ambiguous create separately. Missing evidence alone cannot authorize a deletion, new upload or overwrite. Show the planned destination, required permissions and shared-folder consequences. Preserve a recoverable copy of displaced content even with optional versioning disabled. Disable unsafe choices with a reason.

Record decisions durably in private incident state against the viewed account, item, local identity, revisions and report. Decisions made during analysis must have zero external effects. On reopen, preserve still-valid choices and flag stale ones. Never preselect an overwrite. Offer a batch preview with counts and consequences. Skip incompatible rows and explain why. Keep ambiguous identities out of bulk decisions. **Later** keeps recovery paused. Ordinary conflicts outside recovery may allow unrelated work.

Require zero **unresolved blocking decisions**, even if the historical count of differences is nonzero. A decision needs evidence, a validated effect and current preconditions. Never hide a discrepancy by resetting a counter. Recheck all inputs before activation, invalidate stale choices and require a new review after changes. Replan from verified evidence after approval. Revalidate each intended effect again before dispatch.

### Approval and activation

1. Bind approval to the current incident, candidate, report revision, affected accounts and reviewed inputs. Recheck for local changes, account changes, newer remote revisions and changes to pending operations. If the comparison is stale, invalidate approval and present updated results.
2. While all writers remain stopped, activate the validated candidate using a crash-safe local replacement procedure. Persist each phase so startup can distinguish the old, candidate and active generations. Keep the preserved original. Reopen and verify the active database before lifting the recovery pause.
3. Clear only the recovery pause after durable approval and a successful activation. Keep manual and mass-change pauses intact. A recovery approval cannot approve a mass-change alert, and the mass-change acknowledgement cannot approve recovery. If paused state is uncertain, keep synchronization stopped.
4. Replan from current evidence. Apply the normal conflict, exclusion, safety delay and Trash rules to every operation. Do not execute a cached list of proposed writes. On interruption before completion, return to review if the approved state cannot be proven current.

## When no backup is usable

Only after complete inspection confirms loss of the shared authoritative database with no usable matching backup, stop all normal dispatch. Explain which accounts require setup. Distinguish absent copies from rejected copies. Show the actual reason when a damaged database is still present. A missing database on a known profile with no backups can use this wording.

> **Set up your accounts again**
>
> Revolution Drive could not find the sync database or a matching backup. Choose a new, empty sync folder for each affected account. Your previous files will stay where they are. Unsynced changes may exist only in those folders or in pending transfers.

Offer **Set up again**, **Retry detection** and **Close application**. Preserve the incident on close, cancel, interruption and restart. A retry searches again without altering data. Disable automatic and manual reconstruction of old mappings in GTK, CLI, services and legacy entry points. Never infer ownership from a name, path, digest or timestamp. Do not remove prior evidence, local trees, staged bytes, conflicts, pins, unsent versions or the bound archive.

1. Require explicit setup of each affected account. Identify the original account before offering any preserved work. Keep access secrets in the existing protected store. Do not revoke a grant or sign in automatically as a side effect of loss.
2. Require new, distinct, empty synchronization locations. Reject all known former roots, even empty ones, and aliases, descendants, ancestors and overlap with other accounts, private state, staging, caches, archives or mounts used for sync. Revalidate actual directory identities and emptiness immediately before committing. For unknown old roots create a fresh private child in an approved location and report the uncertainty. Never treat a missing mount as an empty folder.
3. Build a separate local profile generation. Never open an empty replacement as the old installation. Make restarts idempotent and preserve the original profile. Do not automatically replay its queue, adopt paths, prune history or bind an unverified archive. Offer protected pending data for inspection or safe export after ownership is verified.
4. Show the new bindings, expected initial downloads, untouched old locations and remaining pending work together. Require explicit confirmation before starting the new sync. Recheck the account and all independent pauses. Initial absence in an empty root can never propagate a deletion. No writes to Drive, old synchronized trees or archives during diagnosis or reconfiguration.

## Index rebuilds

- **Stream.** Move durable decisions from `index_local_names` into authoritative local state before treating the whole index as disposable. Until then, preserve those records and block ambiguous mappings. Rebuild in a new local database from complete Drive metadata. Keep pinned content, local edits, pending uploads and staging untouched. Do not fetch the complete contents of cloud files merely to rebuild the index.
- **Version history.** Verify the installation and archive binding. Read only committed manifests and verified content from the correct archive. Reconcile local pending records. If the archive is unavailable, incomplete or inconsistent, keep pruning disabled. Never create SQLite files on a CIFS share or treat a missing mount as an empty archive.
- Verify each replacement before switching readers. Keep the previous generation on failure. Rebuilding an index cannot clear another pause or authorize synchronization. Apply [versioning](versioning.md), [mass change protection](mass-change-protection.md) and [capacity reservations](storage-management.md#measure-and-reserve) throughout maintenance. Only private recovery work may proceed during recovery. No review releases another pause.

## Diagnostics and configuration

Use the [diagnostics center](diagnostics.md) even when the main database cannot open. Support inspection of protected pending data where ownership is verified. Reports use the [local sanitized export](diagnostics.md#safe-diagnostic-export).

Add **Settings → Advanced → Diagnostics → Databases**. For each database, display purpose, status, size, last successful check, last verified backup if applicable and any unresolved recovery. Distinguish a restored database awaiting approval from a healthy, actively syncing profile.

Offer **Check integrity**, **View backups**, **Restore selected backup**, **Rebuild Drive index**, **Rebuild version history**, **View recovery report** and read-only backup status. Do not expose manual database backup creation, deletion, scheduling or retention controls through any public entry point. File history preferences remain separate. Show progress and a safe cancellation point. Cancellation preserves the previous generation and never resumes sync implicitly. Keep reports free of credentials, tokens, upload session URLs and file contents. Keep account-specific paths inside the authorized review view.

Follow the [interface guide](interface.md) and [localization rules](localization.md). Use Fluent message IDs and parameters. Update all shipped catalogs. Keep application decisions independent of translated labels.

## Acceptance tests

Use disposable local databases initialized by the application, real temporary files, a simulated Drive, a controllable clock and injected faults. Capture attempted requests as well as successes. From the recovery pause until valid approval, assert **zero new Drive mutations, zero synchronized file mutations and zero archive pruning operations**. Permit only diagnostic reads and private recovery writes.

| Test | Required result |
| --- | --- |
| New profile, legacy profile, missing database, empty database and missing marker | Verify fresh setup, addition of an account and confirmed loss separately. Only explicit setup creates fresh isolated state. No accidental initial sync. |
| Live WAL and interrupted backup | A completed copy includes committed changes. Partial copies never enter rotation. A previous valid backup survives a failed run. |
| Clock, retention and storage | Exercise hourly changes, unchanged hours, daily rotation, pre-migration retention, missed periods, absence of schedule editors, local-only storage and unresolved cases older than 30 days. |
| Resource failures | Busy, locked, disk full, denied access, read-only media and I/O errors do not silently restore an older snapshot. |
| Physical and logical corruption | Detect malformed databases, incorrect account mappings, broken references and invalid staging. A clean SQLite check alone is insufficient. |
| Migration failure | Verify legacy version-zero recognition, transactional rollback, unchanged original records and rejection of newer layouts. |
| Latest backup invalid | Skip corrupt, incomplete, foreign and incompatible candidates. Restore the newest usable copy automatically. Report the selection. |
| Snapshot predates later changes | Exercise the 100-upload and 30-rename example, duplicate names on two accounts, deleted files, exclusions and pending work. No blind replay. |
| Lost response and restart | Reconcile an already accepted upload, rename, Trash or restore by identity. No duplicate or repeated destructive action. |
| No valid backup | Preserve every old file and pending byte. Require reconfiguration in new empty roots. Reject reconstruction, old roots and aliases. Verify cancellation, restart and zero remote writes. |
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

## When an editor replaced a file

Follow [the phase 3.2.2 comparison rules](atomic-save-recovery.md) and [acceptance matrix](phase-3.2.2-tests.md). A stable verified replacement can be reviewed using the same account and folder. If contents differ, present the two versions together once. If they agree and identity is proven, update only the candidate association. Require explicit review and approval even with no choices. If a replacement happened after enqueue or review, revalidate from fresh evidence. Preserve any uncertain operation. An ambiguous file cannot trigger total-loss setup.

## Phase 3.2 implementation status

[State v4](database.md#state-v4-and-binary-format-1) narrows the old blanket generation hold. An attested cursor interval can be discarded after replay into isolation. An exact unchanged, unsent Mirror update with no claimed round can retire as preserved upon approval. An unverified create, uncertain send, unsupported dependency or staged write stays paused for further evidence. Recovery never sends a request to resolve it. A returning verified copy can supersede an earlier choice and expires the old incident's review. Existing Trash-only restrictions continue. See [executable coverage and limitations](recovery-tests.md#automated-coverage).

A changed Mirror file can also have a queued update. When [the operation and both versions match](database.md#state-v4-and-binary-format-1), review that file once. The operation has not been sent. Check the preview before saving your choice.

| Choice | After separate approval and any other pauses |
| --- | --- |
| Use local | Save a private copy of the Drive version. Send the original queued edit to the same Drive item. Collaborators will see the replacement. |
| Use Drive | Cancel the queued update. Save the edit in a private recovery copy before replacing the local file with Drive's version. |
| Keep both | Cancel the original update. Keep the Drive version at the original path and save the edit privately and under the displayed new name. The next sync can upload that separate file to the same folder, where collaborators may see it. |
| Later | Keep the edit and queue intact. Recovery stays paused. |

If the operation cannot be verified, preserve the files and run the comparison again after checking access or searching for a newer backup. A saved file choice cannot clear an independent operation hold.

The old external queued example used an opaque synthetic revision. Its journal interval is now accounted for, while the mismatched intent itself requires further verification. The executable R4 pair distinguishes this case from an update bound to the exact mapped revision. The latter is eligible for preservation after deliberate approval. A persisted choice with a failed replacement cannot authorize the earlier action in that review. Approval with another independent hold is reported as successful recovery with sync still paused.

### Space during activation

After copying the reviewed image, acquire the device lock before the
first private transaction. Bound page growth using SQLite and reserve
space for its rollback journal. Pass the same lock to journal publication
and recheck the combined outstanding bytes before commit. Preserve both
the existing claims and competing profiles' reservations. A failed
allocation leaves the damaged original, incident and reviewed image in
place. Verify capacity and the current comparison again before approval.
