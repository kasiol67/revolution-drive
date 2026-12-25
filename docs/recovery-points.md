# Automatic recovery points, space and diagnostics

**Revolution Drive 0.1.0 · Phase 3.2.3.** This is the approved policy for SQLite protection. Keep [SQLite recovery](sqlite-recovery.md), [journal v2](journal-v2.md) and [disk space](storage-management.md) consistent. A point protects associations and sync state. The separate [file version archive](versioning.md) remains optional and user configurable.

## When to capture

Use the existing scheduler, SQLite Online Backup through `rusqlite` and private, verified local storage. A technical point is a complete, validated SQLite image plus its published manifest. Copying in page batches is a way of producing a full image. SQLite checkpoints and a saved cursor cannot replace that image. No hand-built incremental page store, new database, migration to a network share or additional schedule editor.

Evaluate during startup, wake, normal maintenance and **inside long first sync work** at safe boundaries. Prevent concurrent duplicate captures. Keep the GTK main loop responsive. Use the existing coordination barrier or an equally proven consistent snapshot. Measure writer wait. An external writer can restart a stepwise backup, so guarantee progress and bound retries. Do not rely on the outer loop returning from a long sync first.

| Trigger since the last verified capture of the relevant state | Action |
| --- | --- |
| 8 sealed segments, 2,048 committed transactions or 16 MiB of active history | At the first threshold, request a technical point. Include the open file in byte and transaction accounting. These are capture triggers, independent of the file rotation thresholds. |
| Changed state after 15 minutes | Capture on the first safe opportunity. Use persistent due state. This timer and the archive audit serve different purposes. An unchanged state still requires the archive audit. |
| Successful end of a large sync | Capture remaining changes once. Reuse an existing large-run signal. If none exists, use a run that met a volume trigger as the initial implementation definition, document it and measure it. |
| Same state already covered or missed periodic ticks | Coalesce redundant technical requests. Do not produce a burst of old copies after sleep. Preserve the existing daily and mandatory migration or recovery requirements. |

A pending failure must not advance the capture clock or hide due work. If a valid point was just taken but old dependencies still keep the active set large, prevent an immediate recapture loop. Track progress by verified generation and dependency changes. Reserve enough space for publication, pending outcomes, interrupted rotation and recovery activation. Before exhaustion, defer only unsafe new work. Maintain a route to finish already claimed work, reconcile uncertainty and create the next point. Never delete or weaken checks to escape pressure.

## Coverage test

1. Under a consistent writer view, associate each candidate with a specific owner, profile, database kind, schema, generation and journal lineage. Reserve space and use a unique local destination. Verify completion of backup steps and close the destination. Reopen in isolation. Validate structure, foreign keys, schema, identity, logical invariants, length and digest. Preserve earlier good copies on any error.
2. Read the actual committed cut and both counters from the closed image. Bind the exact segment and in-file position, anchor, snapshot identity, time and digest of open dependencies in the manifest. Retain the rows and original attempt evidence, budgets and source or stage references. Do not assign a later live position to an older image. A point can land inside a segment.
3. Prove continuity to the independent durable tip and account for work spanning the cut. Pin prior and current dependencies, including pending Drive IDs. Publish the verified image and durable manifest before moving the independently persisted active boundary. Revalidate under the writer barrier and invalidate stale client views. No lost outcome, duplicate authority or unsupported transition may be hidden.
4. Only previously sealed, fully verified, covered and reconciled ranges can leave active verification. A required live dependency stays active even if it is older than the snapshot. A historical backup alone retains archive history for future restoration. Do not make a full copy for each seal. A failed point preserves the prior boundary, active verification and retry opportunity.
5. For retirement, re-evaluate all retained recovery routes under coordination. Persist the safe retention boundary before unlinking unreferenced whole files. Keep the anchor and preserve evidence for every retained class, active reader, uncertain send, deferred decision, interrupted publication, activation, rollback and unresolved incident. Unknown dependencies prohibit disposal. Never require old backup-only history to be consumed as slots in the active write window.

## Retention and protected state

| Class | Retention |
| --- | --- |
| Technical | Two newest valid points, plus protected exceptions. Validate and durably publish the next point first. |
| Hourly | Six verified copies when state changes, one per eligible hour. |
| Daily | Seven verified daily copies under the existing policy. |
| Pre-migration | Up to three valid copies, normally no older than 30 days after the respective **successful** migration. Expire on count or age only with verified successors and no required dependencies. Unfinished migrations, uncertain completion times or missing successors retain protection. |
| Before repair or recovery | Keep through verified completion and release of any outstanding dependencies. Preserve the separate damaged-original incident policy. |
| Legacy manual | Keep readable and protected. Never expire or reclassify these copies implicitly. No new public manual captures. |

One verified image may satisfy coincident schedules if each class keeps an independent, durable reference and rotation cannot delete another class's copy. Avoid duplicate accounting. Never age out the only recovery source. If a failed or incomplete scan hides dependencies, preserve uncertain material and give a specific reason. Do not turn a storage error into a recovery or a profile reset.

Remove public manual creation of SQLite backups from GTK, menus, actions, command line, D-Bus and any equivalent exposed path. Remove public manual deletion and scheduling or retention controls. Internal automated, pre-migration, repair and isolated test capture must remain available. Preserve existing safe integrity checks, read-only backup inspection, search, selection of a verified source for isolated recovery, review and sanitized report export. No new user maintenance duties. Keep the six existing Diagnostics sections and compatible read-only routes.

## Space accounting

The old 65,536 transaction and 1 GiB checks covered one retained range. Separate active admission and bounded verification from archive storage. Keep protective bounds and reserved headroom on active work until equally safe replacements are proven. Iterate older history in verified bounded batches across historical limits, including startup and recovery. Avoid whole-archive allocations and unbounded directory scans on each dispatch. Document actual bounds, progress guarantees and reader protection. Prove a safe route past the old total transaction limit while an old copy remains pinned. Do not merely raise or remove a guard.

Measure combined private backup and journal usage, counting each stored object once across accounts and roles. Include headers, manifests, active and retained ranges and protected intermediate files. Show live database, WAL, file history, logs and cache separately. Distinguish logical bytes, allocated bytes and outstanding reservations. Label unavailable or approximate values. Use the existing per-filesystem reservation and storage coordinator, including all process and temporary peak requirements.

| Condition | Behavior |
| --- | --- |
| Combined usage above 512 MiB | Run an extra analysis on threshold crossing, then on bounded maintenance passes. Investigate obsolete references, failed rotation, interrupted copies, open dependencies and justified growth. Reclaim only independently proven disposable data through its owner. |
| Still above 1 GiB | Record the cause. Continue silently when justified and healthy. For abnormal or unexplained growth, group one actionable notification per incident, with links to the cause. Neither diagnostic threshold is a hard cap or permission to delete. |
| Effective free space at or below 5 GiB | Apply the existing low-space warning and eligible cleanup. |
| Allocation would leave less than 2 GiB, or a real allocation fails | Defer unsafe work and preserve originals. Recheck all dependencies. Keep existing quota, alias and peak-space checks. |
| Critical storage pause and at least 3 GiB available again | Re-evaluate the specific allocation and underlying fault. Lift only the storage hold when safe. Preserve the existing general storage preferences and other pauses. |

The free-space values are existing defaults. Keep the two new diagnostic thresholds internal. Never treat a pressure event as a reason to accelerate retention. Never touch a user file, create a sync event or mutate Drive during maintenance. Apply the mass-change hold before cleanup, publication and retries.

## User experience and approval

Use GTK4, libadwaita and Fluent. Keep English source strings and all four catalogs (`en-US`, `pl`, `es`, `pt-BR`) aligned. Report protection health, last successful check, last verified image, space by category and any cause preventing release. A notification opens the exact issue in **Settings → Advanced → Diagnostics**, also reachable from Problems and the main window. Provide accessible inline status and a tray warning where supported. No popup storm or required terminal. Example notification copy is “Sync is paused while Revolution Drive checks your synchronization history.” Never claim user files are safe before verification.

On a journal incident, contain affected writers before notifying. Preserve originals and pause destructive maintenance. Show analysis progress, affected accounts after identity verification, database health, active and archived integrity separately, last good copy, unknown operations, unresolved files, other blockers and the next safe action. Unknown counts must stay unknown. Expand safe technical details on demand. Offer read-only recheck, newer-copy search, sanitized export and close. A supported repair action works only on an isolated candidate and leads to the summary. Never offer an ignore or force option.

A damaged historical range does not by itself prove current database loss. Prefer a newer verified route covering the damage. Flag older affected routes explicitly. On confirmed loss automatically restore the newest compatible verified image in isolation. Verify every required later transition, fresh local and Drive inventories and original identities. Preserve existing accounts and roots. Keep one durable review across accounts, inspect and save every required decision, and require explicit review of the current report plus separate approval even at zero differences. Recheck again before activation and before effects. New evidence invalidates stale decisions. No generic resume, timer, repair, report export or restart can grant approval. Never clear independent pauses. Apply [existing loss and first-setup rules](sqlite-recovery.md#startup-decision).

## Native mechanisms

[SQLite Online Backup](https://www.sqlite.org/backup.html) · [Stepwise backup behavior](https://www.sqlite.org/c3ref/backup_finish.html) · [Existing adapter](../crates/adapter-sqlite/src/backup.rs) · [Existing diagnostics](diagnostics.md) · [Acceptance tests](phase-3.2.3-tests.md)
