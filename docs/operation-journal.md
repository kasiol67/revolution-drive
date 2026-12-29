# Recovery from an older SQLite backup

**Phase 3.2.3 amendment.** [Journal v2 and J7](journal-v2.md) govern new file grouping, the active boundary and archive audit timing. [Recovery points](recovery-points.md) govern coverage and safe retirement. [Creation identity](drive-upload-identity.md) requires each supported new object to have an independently persisted Drive ID before dispatch. Preserve the earlier durable publication and recovery rules.

**Approved for Revolution Drive 0.1.0, phase 3.2.** This is the contract for the independent, local, segmented binary operation journal and recovery across a snapshot gap. The [SQLite recovery procedure](sqlite-recovery.md) governs startup, backup policy, comparison and activation. The [diagnostics guide](diagnostics.md) governs what people can see and approve. Use the [acceptance scenarios](recovery-tests.md) when implementing a path. Baseline behavior is recorded in [database status](database.md#phase-3-implementation).

## What users can expect

Revolution Drive pauses synchronization, protects the old database and checks a private copy against the files on this computer and in Drive. With a matching backup it keeps the configured accounts, selections and sync folders. A background check alone should not require setting up accounts again. If a transfer may have finished, the app checks its outcome before offering another transfer.

Review the report even when all files match. Resolve every file needing a decision, then explicitly approve the current report. Closing the window keeps the pause and your valid decisions. If information is missing, use **Check again** or **Look for newer backups**. The app explains what is missing. A damaged history does not prove that a file was deleted.

## Three different records

| Record | Purpose | Recovery boundary |
| --- | --- | --- |
| SQLite database and its own WAL | Current transactional mappings, queue, decisions, retry state and stable names | Keep each original with its own sidecars. Never attach a different WAL to a snapshot. |
| Verified SQLite backup | Private, consistent starting point for the same installation and profile | Capture the exact journal position and counters represented by the snapshot. Verify the copy before publication. |
| Independent binary journal | Durable evidence of relevant changes and attempted effects beyond that point | Separate local files outside every database and its rotation. Rebuild evidence in isolation. Never send requests by playing log records back. |

Keep the existing SQLite queue and atomic mapping updates. A second table in the same database, a diagnostic log or an extra WAL cannot supply this independent evidence. Do not introduce a database server. Neither snapshots nor the journal replace backups of user files. Loss of the entire storage device can destroy all local evidence.

A Mirror binary GET has its own [installation evidence](database.md#mass-change-evidence) before transport. Its verified digest describes the staged response. It cannot confirm a replacement, consume a mutation attempt, acknowledge a mapping or grant a retry. The ordinary SQL operation and publication guards still apply after verification, including when Drive supplies no MD5.

## Ownership and counters

Use a private `journal/` under the verified installation and profile data root, separate from the live database, backups, logs, cache, version storage and all sync trees. Keep it local, including under Flatpak. Check ownership, mount identity, permissions and aliases before opening or rotating files. Use the same private directory and file policy as SQLite. Bind each stream to one installation, profile and journal epoch. Scope effects to the exact account, drive and item or parent. Never join on email, path, inode, name, size, timestamp or matching content alone.

Track three distinct values. Use checked arithmetic and refuse overflow or reuse.

| Value | Meaning | Example |
| --- | --- | --- |
| `technical_generation` | Successful commits limited to explicitly classified, rebuildable bookkeeping | A change-feed cursor update with no other authoritative change |
| `sync_generation` | Successful commits touching relationships, decisions or work that could affect a file or a later action | Enqueue, claim, outcome, remaining attempts, conflict, mapping, exclusion effect, staged edit, Stream name assignment |
| Journal sequence | Ordered position of each complete journal record in its epoch | One operation can occupy several positions. Repeated attempts keep the operation ID and use distinct attempt IDs. |

A mixed transaction always counts as sync-relevant. A cursor that acknowledges work, retires evidence or changes the scope of a future comparison is not bookkeeping alone. Define a narrow list of technical-only writers. Treat unknown transitions as sync-relevant and block unsupported formats. Preserve the existing generation and provisional commit protections through migration. No-op polls should avoid unnecessary changes.

Keep committed counters and the applied position in SQLite and an independently durable record of allocated, pending and completed positions outside the rollback boundary. Use the existing installation identity and publication guard where practical. A change to a counter alone cannot prove the kind of lost work. A separately durable, verifiable record must account for the range, including any interrupted writer. Recheck installation and account configuration on each recovery. An unrecorded scope change invalidates the affected comparison.

## Binary format

Use a maintained Rust serialization library with explicit versioning and bounded decoding. Inspect the locked dependency graph and Flatpak inputs before choosing it. Document the selected crate and features, byte order, integer bounds, length encoding, checksum coverage, maximum sizes, supported reader versions and migration policy in [database.md](database.md). Use fixed compatibility fixtures. The following field groups define required information, leaving the precise encoding to the implementation.

| Unit | Required evidence |
| --- | --- |
| Segment header | Magic, format version, installation, profile, epoch, segment identity, first sequence and predecessor or trusted anchor |
| Framed record | Bounded length, record type and version, sequence, transaction ID, operation and attempt identifiers where applicable, generation transition, time for display, typed payload and per-record checksum |
| Sealed segment | Final sequence, record count, integrity digest and link to the next range through its header |
| Snapshot manifest | Existing verified identity and digest, database and journal versions, epoch, both counters, applied position, chain anchor and unresolved dependencies represented at the cut |

Use an established checksum or digest implementation. Integrity checks must cover framing and semantic data. Treat them as corruption detection. They do not prove that an authorized local writer acted honestly. Check lengths before allocation, then validate types, identity, order, references and checksums. Bound the total memory and work of scans. Use numeric segment names independent of filenames and user data. Never deserialize arbitrary executable objects.

Record the minimum private evidence needed to rebuild a transition. Include account and drive identities, stable IDs, old and new relative paths where needed, parent, revision, digest if available, staged object reference, conflicts, choices, dependencies, attempt state, provider deadline and confirmed result. Bind supported new items to their generated provider ID, original parent and operation before sending. Preserve uncertainty when a legacy or unsupported operation has no reliable identity. Record cancellation, deferral and safe retirement explicitly. Never record contents, credentials, login material, raw responses, session URLs or translated text. Keep necessary private names and IDs out of exports.

## Durable write order

Serialize publishers across all processes for the profile. Reuse existing authority, maintenance, queue and account locks. Document one lock order. Use short critical sections and durable claims around network activity. Never hold a SQLite write transaction or block the GTK main loop while waiting for the network.

1. Check all independent holds, ownership, the expected revision and required storage. Reserve room for journal completion and evidence before accepting work. Assign a unique operation ID. Persist the intent and dependencies, including a reference to any required durable staged bytes.
2. Before an external effect, durably record its exact attempt and claim. Use a recoverable protocol for **every** transition shared by the independent journal, SQLite and the installation record. A suitable design writes and syncs a prepared record, commits the corresponding SQLite changes with the transaction ID and applied boundary, then syncs completion and publishes the committed boundary. Persist intent to publish before any window that could conceal a missing tail. Verify the order with process-death tests. Never assume a cross-file atomic commit.
3. Recheck claims, holds and source identity at dispatch. If the attempt can already have escaped, classify a missing outcome as unknown even when a SQLite row still says queued. Never dispatch when the journal cannot durably record the attempt. Keep pre-existing retry rounds and deadlines through restart and restore.
4. Save the verified result or uncertainty durably. Commit confirmation, mapping, queue, retry and decision updates together in SQLite under the same protocol. Retain the claimed attempt until its result is linked. A prepared result without a verifiable commitment needs reconciliation. Persist a final boundary before releasing staged bytes or publishing success.
5. Sync required file data and directory entries before relying on creation, rename, publication or retirement. A failed flush, missing sidecar, busy lock, interrupted marker or unknown result leaves a recoverable hold. Never release dependencies or repeat a request to repair bookkeeping.

Do not reuse a sequence after interruption. Resolve abandoned reservations with explicit evidence or report a gap. A surviving preparation alone never proves that an external operation happened. Outcomes must be idempotent by identity and attempt across repeated restarts. On a recovered installation, publish a verified continuation boundary for the activated state. Preserve its predecessor and keep existing pinned backups traceable across epochs.

## Snapshot and retention

Keep the existing fixed [automatic backup policy](sqlite-recovery.md#automatic-backup-policy). Capture a consistent commit and position under the writer barrier or an equivalent verified snapshot protocol. A live tail observed after copying cannot label an earlier SQLite image. Include references to open intents that started before the snapshot. A paired test must cover an attempt that straddles the cut.

Publish verified manifests last. Rotate automatically by bounded segment size, without a user schedule or retention editor. Pin the entire evidence range required by every retained backup, including legacy manual copies, technical points, pre-migration copies, open incidents, pending work, interrupted publication, rollback and active readers. Maintain the predecessor anchor for the oldest required position. Rotate only sealed, fully verified, unreferenced segments after rechecking references under the writer barrier. Crash during retirement must preserve the last valid route to each protected state.

Previously created manual copies can pin archived history. Keep older routes separate from active verification. Show space usage and the reason in Diagnostics. Never silently expire them, shorten required history or let cache cleanup remove segments. Follow [storage management](storage-management.md) on pressure. If safe persistence becomes impossible, stop affected effects and report the shortage. Do not add a cleanup control that destroys recovery evidence.

## Reconcile a snapshot gap

1. **Isolate.** Block dispatch for every affected process before notification. Preserve the original database, matching sidecars, markers, old journal, independent holds, pending bytes and candidate. Inspect only private working copies. Keep accounts, existing sync folders, selections and exclusions intact.
2. **Select.** Validate compatible backups by identity, schema, integrity, captured state and position. Prefer the newest verified compatible snapshot. Allow another read-only search even after selection, after restart and when the current snapshot is older. Recheck all classes. A better candidate invalidates the old report and requires a fresh comparison. Preserve the old working set until the replacement verifies. An incomplete search or a gap never establishes total loss.
3. **Account for the interval.** Validate the anchor and sequence through the last independently attested durable boundary, including open operations before the cut and any provisional tail. Detect duplicates, gaps, reordered or foreign segments, damaged checksums and inconsistent counters. A torn final frame may be ignored only when provably unpublished and unrelated to any possible effect. Preserve its bytes. Otherwise hold the affected work. Record exactly what is unknown.
4. **Build private state.** Apply verified state transitions once to the isolated candidate. A proven technical-only difference permits discarding the old cursor and rebuilding the current inventory. A sync difference requires accounting for each operation and mapping. Preserve original IDs, decisions, staging, names, conflict evidence, retry counts and safety holds. Treat an unconfirmed dispatch as potentially successful. No upload, download into a sync tree, rename, restore, Trash, archive publication or cleanup is authorized by analysis.
5. **Compare again.** Reconcile each account and drive with the complete current local and remote state. Use stable IDs, versions, parents, capabilities, content evidence and the actual selection scope. Inspect original pending work and staged data. A verified change feed may assist. Fall back to a complete read-only inventory when its continuity or coverage is uncertain. Distinguish shared drives, duplicate names, native documents without binary digests, unavailable roots, permission loss and incomplete pages. Do not hydrate Stream placeholders to inspect them.
6. **Review and activate.** Use the [single shared review](diagnostics.md#review-before-resuming). Repeat the comparison under the activation barrier. Invalidate stale decisions and approval. Activate a verified copy crash-safely, reopen it, validate its publication and generate a new plan. Check preconditions and other holds again immediately before every effect.

| Evidence | Required result |
| --- | --- |
| Complete technical-only history, matching files | Keep the profile. Present a current zero-decision report. Wait for explicit approval. |
| Confirmed outcome matches the same account, drive, stable ID and revision | Restore the association after validation. Count the result once. No repeated transfer. |
| Intent is provably unsent | Preserve pending bytes and the original budget. Replan only after review. An exact [queued Mirror edit](sqlite-recovery.md#phase-32-implementation-status) shares its file decision. All unverified work remains blocked. |
| Missing outcome or competing versions | Obtain positive evidence or show a specific unresolved decision. Never infer a successful create from name or bytes alone. |
| Missing or incompatible evidence | Preserve the verified prefix for diagnosis. Offer renewed analysis, another backup search and safe inspection. Explain outstanding dependencies. No forced resume, deletion, replay or automatic setup. |
| Confirmed loss of the authoritative state and all usable matching backups after complete inspection | Follow [new account setup](sqlite-recovery.md#when-no-backup-is-usable). A journal alone cannot authorize reconstruction. Preserve old roots and pending data. |

If a gap cannot be closed by reliable independent evidence, keep the incident open. Show which operation or interval prevents verification, which inputs can be checked again and the latest check result. Never present an unexplained interval as a file the user can dismiss. Do not make a working backup useless solely because it is older.

## Replacement source evidence

For [an unsent Mirror replacement](atomic-save-recovery.md#keep-the-queue-verifiable), the source identity observed at enqueue can differ from the mapped revision. Retain both roles across the verified journal interval. Cover any new evidence with the same validation, durability, size and crash rules as its intent. Document actual format changes and prove old segments remain readable. Preserve old semantics if new fields are absent. A replay cannot obtain missing historical facts from today's filesystem. Refuse stale or unproven updates and keep the original operation and counters.

## Upgrade and interruption

Before upgrading a healthy legacy profile, make and verify a pre-migration backup, rehearse on a copy, then establish a new journal epoch and a fresh verified snapshot with a known boundary. Preserve historical copies and independent pause state. Detect interrupted upgrades on both sides of publication. Refuse unknown newer formats without modifying originals. Enforce compatible writer access across GUI, CLI and background services. An older client must never silently write unjournaled changes.

For pre-journal snapshots use existing reliable evidence and full read-only comparison. Never assign invented positions or assume an unexplained historical gap contained only cursor changes. An intact legacy snapshot with no gap can still be reviewed. If an earlier gap is unprovable, allow a new search and keep the original safe. Do not promise to reconstruct evidence lost before this feature existed.

## Stored Mirror update revision

New regular Mirror updates store the following envelope in the existing TEXT cell `operations.revision`. The final field consumes the entire remainder, including any slashes.

```text
mirror-source/1/<device>/<inode>/<length>/<original mapped revision>
```

Device, inode and byte length are canonical unsigned decimal values. The inode must be nonzero. The [SQLite adapter](../crates/adapter-sqlite/src/journal.rs) decodes them into `Intent.source` and returns the exact mapped revision separately. The existing digest cell describes the queued bytes. The coordinate fields, budget, operation ID and provider version retain their meanings. Unsupported versions, truncated or nested envelopes and malformed numbers fail closed. No old rows are rewritten.

State v4 and binary format 1 already preserve the entire cell in transaction images, including its preimage. Restore uses the same backup boundary and verified replay. A legacy plain update has no independent source field. Reuse requires the exact recorded in-place identity, digest and mapped revision. Never fill in missing evidence during replay. A different inode on a legacy update requires a hold. Stream revisions and create intents have separate formats.

### Replies after an installation stop

An already published incident permits only an evidence update under the installation authority. Another waiting detector still vetoes dispatch. The recorder compares the queued identity, attempt, immutable intent, reserved ID and patch proof, then reuses the read-only mapping checks for moves, creates and the complete Trash manifest. A local stat cannot confirm a provider write. Stream moves, replacements and restores bind the returned content kind and version. Missing or contradictory proof leaves the outcome unresolved. Only the matching late result can advance the revision, without consuming a retry, changing a mapping or clearing the original stop.

Mirror update receipts after a pause require the queued source inode and size, a regular file and the original selection. A matching destination digest alone cannot identify the uploaded source. Legacy updates without source evidence stay unresolved. Creation also requires a matching local creation receipt and selection route.
