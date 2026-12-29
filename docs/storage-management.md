# Revolution Drive · Disk space and temporary data

**Implementation specification for Codex · Release 0.1.0**

It defines required behavior and acceptance tests. Check the current implementation before reporting support.

The [temporary file switch](temporary-files.md) affects sync eligibility only. It never grants cleanup permission. Preserve excluded dirty stages, unresolved edits and required recovery copies. A user filename pattern cannot make client staging, history or private state eligible for synchronization.

> **Preserve the last complete copy and every unsent change.** If the application cannot prove that data is disposable, keep it and explain why the operation is waiting. Storage maintenance must never cause a Google Drive mutation.

Start with [Safety rules](#safety-rules). Read the sections relevant to the change.

- [Defaults](#defaults) and [space checks](#space-checks) govern all accounts and workers.
- [Storage states](#storage-states) and [pending versions](#pending-versions) govern pausing and resuming work.
- [Cleanup](#cleanup) and [cache relocation](#cache-relocation) define what may move or disappear.
- [Settings and notifications](#settings-and-notifications), [acceptance tests](#acceptance-tests) and [repository integration](#repository-integration) define the deliverables.

## Safety rules

1. Preserve the existing Mirror and Stream designs. Mirror stores synchronized local files. Stream fetches requested ranges on demand through FUSE. Clean, unpinned blocks can be fetched again. A fully downloaded offline pin must remain usable without a connection.
2. Keep storage maintenance separate from synchronization. Only the owning workflow can release data after [verified publication](versioning.md#publishing-and-recovering-a-version) or [successful recovery](sqlite-recovery.md#approval-and-activation). Cleaning, moving a cache, losing a mount, running out of space or seeing an incomplete listing must never enqueue an upload, rename, overwrite, Trash request or permanent deletion. Keep private paths outside sync roots and suppress internal temporary events by verified operation identity.
3. Preserve the [synchronization rules](synchronization.md) and the [mandatory Trash policy](../AGENTS.md). Only the normal sync path may propagate a confirmed user deletion by moving the matching item to Google Drive Trash. Never bypass or empty Trash.
4. Identify data by installation, account, object, version and operation as applicable. A name, suffix, directory, age or current GUI account alone cannot establish ownership. Treat missing records, incomplete scans and uncertain writes as protected.
5. Apply the same rules to automatic and manual cleanup, the GUI, CLI, background services, FUSE workers and restart recovery. A button or settings change must never bypass a pause or authorize data loss.

| Data | Allowed action |
| --- | --- |
| Clean, reproducible Stream blocks outside all offline selections | Evict least recently used blocks after checking pins, active use and pending work. |
| Regenerable thumbnails and previews | Evict inactive entries under their own limit. |
| Rotated application logs and proven disposable temporary files | Apply the cleanup rules below. Protect active files and incident evidence. |
| Committed file history and verified SQLite backups | Leave retention to [versioning](versioning.md) and [SQLite recovery](sqlite-recovery.md). Never accelerate retention to free space. |
| Independent binary journal, anchors and open operation evidence | Pin all ranges required by retained snapshots, rollback, readers and pending effects. Follow [safe rotation](operation-journal.md#snapshot-and-retention). |
| Mirror files, completed or pending offline pins, dirty blocks, staged writes, resumable transfers and conflict copies | Exclude from cleanup. Keep bytes, identity and recovery metadata together. |
| Pending versions, unpublished archive objects and unfinished restores | Only the owning workflow may release data after checking all dependencies. |
| SQLite databases, journals, WAL, SHM, temporary database files, migrations, recovery evidence, configuration and credentials | Exclude from generic cleanup and cache relocation. Keep protected state local and private. |

Use the separate [automatic protection thresholds](recovery-points.md#space-accounting) for journal and backup diagnosis. Keep those internal. The general storage preferences below retain their existing scope.

## Defaults

Store limits in bytes using checked integer arithmetic. Use binary units in the UI. The settings below apply to the installation. Show usage per account and measure available capacity separately on each filesystem.

| Setting | Default | Behavior |
| --- | ---: | --- |
| Stream cache | 5 GiB | Shared across accounts. Keep the existing 256 MiB minimum. Exclude pinned and staged bytes from this limit. |
| Thumbnail and preview cache | 500 MiB | Separate shared limit. Evict the least recently used eligible items first. |
| Application logs | 100 MiB | Combined budget for application logs. Rotate the active log safely before removing closed generations. |
| Log retention | 14 days | Remove expired eligible logs. If still over budget, remove the oldest eligible generations first. |
| Disposable temporary file age | 24 hours | Minimum elapsed time since last verified activity. Require independent proof of disposability. |
| Low space warning | 5 GiB | Warn when effective free space is at or below this value. |
| Minimum free reserve | 2 GiB | Reject any proposed allocation that would leave less than this amount. |
| Automatic resume | 3 GiB | After a critical low-space pause, recheck each job once effective free space reaches this threshold. |
| Pending version warning | 5 GiB | Warn when the durable local queue reaches this size. |
| Pending version limit | 20 GiB | Configurable shared ceiling. Allow the user to disable this ceiling independently of the warning and free reserve. |

Expose every value in settings. Preserve existing explicit choices, including `cache_limit_bytes`, during upgrades. Validate positive values and enforce **reserve < resume < warning**. When the queue ceiling is enabled, require **queue warning ≤ queue ceiling**. Reject invalid combinations with an actionable explanation. Persist changes atomically. Lowering a limit never discards protected data.

## Space checks

Use one coordinated allocation decision across all accounts and processes that can write to the same storage. Keep disk scans and mount probes off the GTK main thread.

### Measure and reserve

1. Resolve the actual backing storage for the destination, temporary output, local application data, cache and archive. Validate mount identity and access. Group paths that share free capacity, including aliases and bind mounts. Respect any narrower quota that applies to the destination. Never count the same free space twice.
2. Measure bytes available to the running user. Track pending allocations that other workers have reserved but have not yet written. Keep the free reserve once per filesystem. Account for each operation's peak **additional** space, including temporary copies, conversions, version capture, database writes, backups and metadata.
3. Under coordinated locks, obtain all required reservations as one decision. On failure release partial reservations, attempt eligible cleanup if permitted, remeasure and defer only work that still cannot fit. Never spend an estimate of future cleanup, compression, deletion or deduplication savings.
4. As writes consume reservations, reconcile the unwritten balance with fresh capacity measurements. Avoid charging already allocated bytes twice. Recheck before extending a transfer and before committing. For unknown lengths, reserve bounded chunks before writing them. Keep the previous complete file until the replacement is verified.
5. Release unused reservations on completion or cancellation. After a crash reconcile operation records, live worker ownership and actual files before admitting new work. An abandoned reservation never proves that the underlying file can be deleted.

For each affected filesystem, evaluate the following in bytes. Use saturating subtraction for available capacity and reject arithmetic overflow in requirements.

```text
effective_free = available_to_user - outstanding_unwritten_reservations
required       = additional_peak_bytes + minimum_free_reserve
admit          = effective_free >= required
shortfall      = max(0, required - effective_free)
```

**Example.** Replacing an 8 GiB local file with an 8 GiB download on a filesystem with 9 GiB available requires at least 10 GiB including the 2 GiB reserve. With no other costs the shortfall is 1 GiB. Keep the original in place. If local version capture also needs 8 GiB on that filesystem at the same time, the minimum rises to 18 GiB. Check a separate archive filesystem independently.

### Commit and failure handling

- Stage Mirror replacements in the verified destination filesystem. Flush and verify the new content, confirm the expected original and current mapping, complete any required version capture, then commit safely. Preserve concurrent local edits as conflicts. Never truncate an original to make space.
- Check Stream writes before acknowledging accepted bytes. On a short write or a failed flush, surface the actual error, preserve existing staged bytes and record the uncertain result. Never report a complete upload based on a partial file.
- Handle space exhaustion, quota errors, exhausted file entries, access loss, read-only media, lost mounts and I/O failures even after a successful reservation. Other applications can consume space at any time. If capacity or mount identity is unknown, defer dependent writes and expose the cause.
- A storage failure alone must never trigger SQLite restoration, reset a mapping, clear a queue or imply a user deletion. Preserve the last verified backup if a new backup fails. If the application cannot durably record an operation, stop before making any dependent external change.

## Storage states

| State | Default condition | Required behavior |
| --- | --- | --- |
| Normal | More than 5 GiB effective free | Run ordinary scheduling and cleanup. Check every allocation. |
| Warning | From 2 GiB through 5 GiB effective free | Notify once on entry, attempt safe cleanup, limit prefetch and preview generation, and continue work that fits. |
| Critical | Less than 2 GiB effective free or a real allocation failure | Pause unsafe writes, new downloads and offline pin requests on the affected storage. Preserve pending work and report the shortage. |
| Operation waiting for space | A single operation would breach the reserve even though the filesystem is otherwise healthy | Hold that operation. Show the shortfall. Continue independent work. |

A critical pause remains in effect until at least 3 GiB is available and the actual failure has cleared. Recheck on startup, after cleanup, when storage changes, on a bounded retry schedule and on **Retry**. Resume eligible work automatically only after fresh checks for space, ownership, permissions, source revisions and other pauses. A large waiting operation must still fit. Avoid repeated notifications and tight retry loops.

An already staged upload may proceed during low space only if the normal sync rules allow it and sufficient capacity remains to record its outcome safely. Keep the staged copy until the remote outcome is reconciled and durably recorded. Continue independent work on other filesystems only if all shared dependencies are available.

**Pause precedence.** Track storage, manual pause, authentication, conflicts, [mass change protection](mass-change-protection.md) and [SQLite recovery](sqlite-recovery.md) independently. Restoring space clears only the applicable storage reason. During a mass change incident, block cleanup, publication, retries and synchronization across all accounts. During database recovery, honor the recovery scope and allow only authorized diagnosis and private recovery work. Preserve these restrictions across restart. The user must review and approve the recovery analysis even when it reports zero differences.

## Pending versions

Follow the [version publication procedure](versioning.md#publishing-and-recovering-a-version). Versioning remains optional. When enabled, preserve the selected capture schedule and required history before a destructive replacement.

- Store queued content and metadata in the private `versioning/pending/` area under the user's hidden local home data directory. Keep it independent of the selected cache, sync folder and archive. Leave all SQLite files, backups and authentication data in their protected local locations.
- Apply the queue ceiling across accounts. Count the bytes of locally held pending objects and metadata, plus reserved growth for incoming captures. Count an actually shared object once within its account. Never assume a duplicate before verification or deduplicate across accounts. Show per-account contributions.
- At the warning threshold, show the queue size, affected accounts, archive availability and next retry. At the ceiling, refuse additional growth. If even one required capture would exceed the ceiling, keep the current file, hold the dependent operation and show the extra capacity required. Offer to retry, raise the ceiling or explicitly disable it. Never skip a required capture.
- Disabling the ceiling leaves the warning and minimum disk reserve in effect. Lowering it below current usage stops further growth while preserving all existing entries. Allow verified publication of queued data whenever safe. A full queue must not block its own drain.
- Accept one bound local archive or a CIFS share mounted by the user. Verify the mount, archive marker and installation ownership before writing. Never write into a bare mount directory, mount a share, manage the NAS or request network credentials. A missing, full or replaced archive leaves the queue intact.
- When the correct archive returns and all relevant pauses clear, resume publication automatically. Verify the final content and manifest by reading them back, record success durably, then release only local bytes with no remaining user or operation reference. Recover interrupted publication without creating duplicate versions. Never age out pending records.

## Cleanup

Run a guarded pass at startup after recovery checks, every 24 hours, when a budget is exceeded, on entry into low space and on user request. Coalesce overlapping triggers. Defer cleanup while a safety pause prohibits it. Recheck permissions before each removal.

### Stream cache and previews

Use the existing shared `blocks-v2` cache. Keep account, Drive ID, remote version and block number in the key. A repeat read of an unchanged cached range should reuse it. A changed revision must never receive stale bytes. Directory listing and space analysis must not fetch file contents.

1. Obtain a complete, consistent selection and pin snapshot for **all** accounts. Include pending pins and active readers. If discovery is incomplete or selection changes, defer affected eviction and rebuild the snapshot. An unknown pin set is protected, including after a restart.
2. On ordinary cache overflow, evict eligible blocks in least recently used order until usage is at or below **90%** of the configured limit, about 4.5 GiB at the default. Use a stable tie breaker. Recheck pin state, active references and identity under the appropriate lock before removal.
3. Pressure cleanup may reclaim more eligible blocks as needed. **Clear cache** removes only eligible entries in the selected cache categories. Apply the same protection checks to previews. Leave legacy unscoped `blocks` data untouched pending explicit reconciliation.
4. If protected data prevents the target from being reached, show the remaining usage and reason. Never unpin automatically or turn Mirror files into online-only items.

### Temporary files and logs

Allow removal only when the application can prove ownership, elapsed inactivity, completed or safely abandoned work, no active writer or reader, no resume or recovery dependency, and a complete copy elsewhere if the file could contain user data. Use recorded identities and anchored directory operations. Reject symlinks, replaced entries, unexpected mounts and paths outside the allowed root. Revalidate immediately before removal.

A `.revolution-drive-part` suffix is insufficient. A hidden `.cleanup-*.revolution-drive-part/entry` may hold the only complete copy after an interrupted Mirror operation. Preserve it for reconciliation regardless of age. Protect Stream `staging/` data and paired metadata, unpaired records, uncertain uploads and archive temporary objects. Never recursively purge an arbitrary directory.

Rotate logs under their configured age and size rules. If protected logs prevent rotation, limit new optional logging and report the condition without a retry loop. Exclude credentials, file contents and sensitive paths from logs, notifications and diagnostic exports.

### Journal and diagnostic files

The internal operation journal is critical state. Reserve peak space for publication, seal, pending outcomes, anchors and recovery alongside SQLite. Never count protected ranges as disposable logs. History filters, clearing visible history and cache moves cannot release journal evidence. Under pressure report the reason and preserve unresolved work.

When replaying a snapshot, including a retention check, take the volume lock for each write to the temporary ordering file and hold it throughout the SQLite replay transaction. Deduct outstanding reservations for every profile, including the current one. Recheck space as the ordering file grows. For a private recovery database, reserve space for the rollback journal and use [SQLite’s page limit](https://sqlite.org/pragma.html#pragma_max_page_count) to bound database growth by the remaining capacity. Recheck the unwritten balance before commit. If space runs out, keep the source and defer recovery. A space failure alone does not establish a gap in history.

Use separate private scratch storage for the allowlisted [diagnostic export](diagnostics.md#safe-diagnostic-export). Reserve the required peak on each actual volume. On cancel or failure remove only owned partial output after verifying identity. Never rotate or collect a user-saved ZIP as a temporary log.

## Cache relocation

Provide a folder chooser and **Restore default location**. The default uses the application's existing XDG cache location. Support a different writable local disk through the permissions available to the installed application, including Flatpak. Do not broaden sandbox permissions silently.

1. Validate the selected directory and its actual backing storage. Use a private application-owned child directory. Reject overlap with synchronized trees, FUSE mounts, staging, the version archive, private state and the previous cache, including aliases. A path resolving to the current cache is a no-op.
2. Estimate peak space on both filesystems and reserve it. Coordinate the worker, FUSE and GUI processes. Wait for active users of the old location to finish or defer the change. Never drop an open write or revoke a pin to migrate the cache.
3. Keep the old location authoritative while copying required blocks, pin associations and metadata. Clean, unpinned entries may be rebuilt. Verify the new contents, access and offline availability before committing the setting. Keep staged writes, pending versions, SQLite and credentials at their original local locations.
4. Record migration progress in durable local state. Commit the new location atomically, reopen it and confirm every worker uses the same generation. Only then reclaim verified redundant cache entries from the old location. Leave unrelated user files untouched.
5. On cancellation, failure, lost access or restart, reconcile the recorded phase and preserve the last verified location. Never silently initialize an empty cache over missing offline data. Explain how to reconnect the disk or choose a valid location.

## Settings and notifications

Add **Settings → Disk space** in GTK. Show one usage bar per filesystem, expandable by account. Distinguish total capacity, actual free space, unwritten reservations, minimum reserve, protected data and estimated reclaimable bytes. Show Google Drive quota separately. Label stale or unavailable measurements explicitly.

Show separate rows for Mirror files, offline pins, evictable Stream cache, previews, pending uploads, pending versions, incomplete transfers, databases, backups, logs and disposable temporary files. Avoid duplicate totals when one object has several roles. Prefer measured allocated bytes for disk use. Label estimates and logical file sizes where relevant.

| Action | User-visible result |
| --- | --- |
| Analyze disk usage | Refresh measurements without deleting, downloading or changing synchronization state. |
| Free up space safely | Preview eligible categories, estimated savings and protected exclusions. Require confirmation and allow cancellation. |
| Clear cache | Preview eligible Stream blocks and previews. Explain that later access may require downloading them again. |
| Manage offline files | Open the existing pin controls. Show the effect on offline access before the user changes a pin. |
| Manage versioning | Open history and queue settings, including the warning, ceiling and explicit option to disable the ceiling. |
| Change cache location | Show the current and proposed locations, required space, progress and recovery status. |
| Open application data folder | Open the validated private data directory using the desktop integration available to the application. |

After manual cleanup, show actual reclaimed space, skipped items and reasons. Revalidate the preview at execution time. Skip entries that became protected. Require a new preview before expanding the confirmed scope.

Show a persistent warning with the affected volume, accounts, available space, required capacity, missing amount, paused work and available actions. Keep a single incident visible until it clears. A dismissed notification cannot override a storage check.

> **Download paused.** This replacement needs 10 GiB including the safety reserve. The disk has 9 GiB available. Free at least 1 GiB to continue. Your current file is unchanged.

Use [Fluent localization](localization.md) for all visible text, accessible labels, numbers, dates and plurals. Provide complete English and Polish catalogs and preserve existing languages. Keep English examples in documentation and translated strings in resources.

## Acceptance tests

Use disposable private directories, fake Drive and authorization services, a controllable clock, injected capacity and mount information, and deterministic failures. Use real small files for commit, crash and restart tests. Simulate large sizes. Never fill the host disk, use real credentials, require a Google account or touch a real NAS in automation.

Capture **attempted** requests as well as successful calls. For every maintenance-only scenario assert zero Drive mutations and zero queued sync events from cleanup. Check protected contents and stable identities after restart. The labels below identify scenarios in this document. Register them using the repository's existing test conventions.

| Scenario | Required result |
| --- | --- |
| 01 · Defaults and upgrades | Preserve explicit old settings, apply missing defaults, reject invalid thresholds and persist changes across restart. |
| 02 · Shared cache and offline use | Two accounts share 5 GiB. Repeat reads reuse valid ranges. Overflow trims eligible least recently used blocks toward 90%. Offline pins remain readable without a connection. |
| 03 · Eviction races | Simulate incomplete pin discovery, a pin added during cleanup, active reads, conflicting account IDs and a restart without the full snapshot. Preserve every uncertain entry. |
| 04 · Warning and recovery boundaries | Exercise one byte below, exactly at and one byte above 2, 3 and 5 GiB. Verify notification suppression, critical pause and automatic resume only when eligible. |
| 05 · Large replacement | With 9 GiB free, an 8 GiB replacement and a 2 GiB reserve, show at least 1 GiB missing. Recheck with extra capture costs. Preserve the original and concurrent edits. |
| 06 · Concurrency and isolation | Compete for space across accounts, processes and paths sharing a filesystem. Prevent double allocation. Continue independent work on another volume. Reconcile reservations after a crash. |
| 07 · Interrupted I/O | Inject another writer consuming space, short writes, failed flushes, quota errors and lost permissions during download, staging, upload acknowledgement and conversion. Preserve unsent bytes and reconcile uncertain remote outcomes before retry. |
| 08 · Queue pressure | Exercise 5 GiB warning, 20 GiB limit, a single oversized capture, lowering and disabling the limit, duplicate references and a full local disk. Preserve pending content and the reserve. |
| 09 · Archive reconnect | Simulate unavailable, full, wrong and returning CIFS mounts. Interrupt each publication step. Verify one committed version and no premature local removal. |
| 10 · Cleanup eligibility | Exercise startup, daily and manual passes, expiration, log rotation, fake suffixes, abandoned downloads, resumable work, hidden cleanup entries and links to sentinel files. Only proven disposable data disappears. |
| 11 · Crash during cleanup | Terminate between selection and removal, restart and repeat. Recheck changed identities and new pins. No protected bytes disappear and no deletion propagates. |
| 12 · SQLite pressure | Fail backup, migration and recovery writes. Preserve the last verified backup, original database, sidecars and recovery evidence. Disk exhaustion alone never starts a restore. |
| 13 · Independent pauses | Restore capacity during a global mass change pause, a manual pause and SQLite recovery. Restart. No blocked operation resumes until its own conditions and required approvals are satisfied. |
| 14 · Cache move | Test insufficient capacity, overlapping paths, revoked Flatpak access, interrupted migration, an unplugged disk and rollback. Verify offline content, pending writes, authoritative location and unrelated files. |
| 15 · UI and localization | Verify per-volume and per-account totals, shared data accounting, preview cancellation, changing eligibility, reported savings, recovery actions and English and Polish messages. |

## Repository integration

1. Link this document from **Sources of Truth** in [AGENTS.md](../AGENTS.md). Under the existing **Mandatory Rules** heading, require protected-data preservation, checks before allocating space, zero Drive mutations from cleanup and independent pause reasons. Preserve lazy reading.
2. Trace the existing [settings](../crates/domain/src/settings.rs), [configuration](../crates/adapter-config/src/settings.rs), [block cache](../crates/adapter-cache/src/lib.rs), [Stream startup](../crates/composition/src/stream.rs), [staging](../crates/adapter-localfs/src/staging.rs) and [Mirror handling](architecture.md) as needed. Integrate with the current Rust, GTK and FUSE design.
3. Update affected requirements, architecture, interface, synchronization, database, localization, Flatpak and test documentation in English. Record the implemented paths, units, migration rules and observed behavior. Keep the existing Stream smoke checks.
4. Extend coverage for FS05–FS08, ST01–ST02, EX05, TR05, RC01–RC03 and localization cases where applicable. Register new automated tests in the case map and Rust inventory. Preserve existing assignments and update the classifier and its tests if the inventory changes.
5. Verify [every edit](test-selection.md) with the [scripted cycle](test-operations.md#local-validation-command). Storage behavior requires FULL. Keep one writer and independent reviews.
6. Retain independent CI on every PR revision and push to `dev`. Report **Regression Tests** and **Release Readiness** separately. Both must pass for **Full regression**. Report the tested revision, counts, failures, unverified paths and remaining limitations. Keep real Google login manual and report installed Flatpak, real FUSE and CIFS checks separately from simulations.

## Acceptance tracking

[Regression cases](tests.md#data-protection-and-recovery) DS01–DS15 follow the table above in order. The [release checklist](requirements.md#acceptance-checklist) defines scope. See the [implementation sequence](architecture.md#release-gaps-and-proposed-sequence) for outstanding work.

### Admission of Mirror scratch writes

A capacity check never grants a later filesystem operation. Acquire installation admission before opening a scratch file and before taking a device reservation for allocation. Each local chunk is written without a deferred application buffer under a fresh grant after the provider or local read returns. Preparation of private preservation metadata also needs admission. The final descriptor checks and destination replacement use a separate grant. Only an unpublished temporary inode owned by this writer may be cleaned up on abort.

Once either a new file or a replacement has been renamed successfully the scratch writer immediately loses cleanup ownership. A directory sync error or reuse of the old temporary name, even by the same inode, cannot reauthorize deletion.
