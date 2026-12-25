# Journal format 2 and the J7 integrity checks

**Revolution Drive 0.1.0 · Phase 3.2.3 · Approved behavior.** The [operation journal](operation-journal.md) still governs the evidence and order of each transaction. This revision changes the file layout and the detection time for verified archive data only. See [recovery points](recovery-points.md) for promotion, retention and storage. Use the [test matrix](phase-3.2.3-tests.md) and document the actual implementation in [database.md](database.md). Requirements here do not claim that a build passed.

## What must remain true

A lost reply can represent an accepted upload. An older database can omit it. The independent journal must preserve each attempt and outcome, the original account and drive, dependencies and retry budget across rollback. Keep the durable queue in SQLite and the journal in private local storage outside every sync tree, database and backup rotation. Keep WAL and FULL synchronization. Use the existing Rust adapters, typed serialization with `postcard`, SHA-256, locks and publication helpers. No new database, compressor, daemon, filesystem, exposed tuning controls or group commits. Keep contents, secrets, session URLs and raw provider payloads out of records and exports.

## One append-only file per group of transactions

| State | Writer policy | Verification policy |
| --- | --- | --- |
| Open | One authorized writer at a time across processes. At most one open file for the active profile lineage. Append at a checked boundary. | Full active check before protected effects. |
| Sealed and active | Immutable. Start the next file only after a durable rotation. | Same protection as open data until the coverage test passes. |
| Archived | Immutable. Keep every byte needed by retained copies and open incidents. | Full startup and periodic verification, plus the required checks below. |

1. Keep a versioned segment header bound to installation, profile, epoch, segment identity, first sequence and predecessor. Keep the existing per-transaction PREPARE and completion evidence. Each pair binds a transaction ID, typed changes, monotonic positions, generations, action identity, attempt and integrity data. Preserve the two sequence positions per changed transaction. No part of a pair crosses a file boundary. A completed local pair alone cannot attest remote success.
2. Start rotation at **256 committed transactions or 16 MiB**, whichever comes first. If the next complete pair and final seal would exceed the file threshold, rotate before reserving that pair. Bound both decoding and allocation. Keep the existing 8 MiB payload ceiling and overflow checks. Preflight size, disk and outstanding reservations. If a valid transition cannot fit an empty segment, preserve evidence and block it before any effect. Never split the transaction or make a partial write appear complete.
3. Seal the file with its final sequence, byte extent, committed transaction count and integrity digest over the defined range. Bind the next header to that seal. Reject omitted, duplicate, reordered, foreign, truncated, substituted and trailing data. Give a snapshot taken inside a segment an exact, verifiable committed prefix and anchor. Later appends and sealing cannot change that identity. Preserve earlier bytes without rewriting them. Numeric names must not reveal user information.
4. Journal rotation, snapshot creation and retirement are separate operations. Closing a file alone changes neither recovery eligibility nor J7 scope. Use logical classification where possible. If a lookup index is needed, make it rebuildable from verified data. Do not equate directory contents or cached results with integrity.
5. Specify exact version dispatch, byte layout, endianness, limits, digest coverage, prefix validation, reader and writer compatibility, lock order and interrupted transitions in the database guide. Include deterministic v1/v2 fixtures. Test non-native word sizes through explicit encoding. Report architecture-specific evidence honestly.

## Per-transaction publication

Preserve the current durable ordering. Serialize writers using existing authority and maintenance barriers. Prepare a bounded transition in the SQLite transaction, reserve the exact identity and position independently and persist that reservation. Append PREPARE and sync. Commit the matching SQLite changes and cut. Append and sync the completion record. Verify bytes and predecessor before durably publishing the independent committed end. Synchronize directory changes including creation, sealing, rename and retirement. Only then can that attempt authorize a checked effect. Recheck source, holds and ownership immediately before it. Commit the verified outcome and mapping together using the same protocol. Never keep a SQLite write transaction across Drive calls.

A partial append must not damage the earlier committed prefix. After interruption verify both the protected prefix and all evidence beyond the published end. Include later epochs, reservations and interrupted activation branches. Never trust a rolled-back marker, ignore unexplained bytes, trim the tail by guesswork, reuse an ambiguous position or auto-replay the last request. Complete a pending pair only when its exact preparation, durable reservation, generation and committed SQLite cut agree. Preserve interrupted bytes. Prove an abandoned reservation could have had no effect and continue under a fresh epoch. Otherwise hold and diagnose. Recover interrupted sealing to exactly one authorized continuation. Test loss of the newest file as well as a torn final record.

## Two different boundaries

Maintain a verified **active boundary** for fast checks and a **retention boundary** for safe deletion. Persist the active boundary independently of SQLite rollback using the existing installation evidence where feasible. Bind it to owner, epoch, segment, transaction position, trusted anchor, counters, verified snapshot and unresolved dependencies. Publish it only after the [coverage test](recovery-points.md#coverage-test). Do not use a WAL checkpoint, a file timestamp or the end of a read as the boundary.

The active set includes the open file, every later or uncovered sealed file and all earlier ranges necessary for current safety, including outstanding attempts, provisional publication and their dependencies. An old backup used only for possible future recovery retains archive bytes without automatically keeping the whole archive active. Keep an entire segment active when the boundary cuts through it unless exact subrange safety is proven. A closing snapshot must not hide a claim whose result arrives later. Invalidate stale observations across clients on rotation, repair, restore, ownership change or uncertainty. Give each check a stable view and revalidate before acting. A reader must never see an unexplained mixed lineage.

Keep the existing protections against a rolled-back tip or a hidden later attempt even when bulk archive bytes move out of the hot path. Verify that rollback affecting live authority is caught before the next effect without enumerating every archive entry for every file. Document the independent publication evidence and test rollback with both old and current installation records. If authority cannot be proven, take a safe full check or hold. A performance goal never licenses guessing.

## J7 detection and response

| Event | Required behavior |
| --- | --- |
| Exclusive startup after all clients stopped | Revalidate all retained segments and the active boundary before enabling writes. A new shared client must join a verified live generation with current holds and audit coverage. |
| Before each protected effect, including upload, local replacement, move, Trash, retry and a guarded transfer step | Fully verify active history and dependencies. Keep existing dispatch gates, lease checks, source rechecks, pressure checks and independent holds. A missing active interior record stops both clients before another attempt. |
| Seal, change of coverage, unexpected modification, lost observation or uncertain identity | Verify the transition and its required history before publication. Suspicion or loss of trust requires a full relevant audit including the archive before further affected effects. File events can accelerate detection only. |
| While running | Complete one full archived-data verification cycle every **15 minutes** in bounded background work, even during long sync. Persist coverage and time for the protected generation. Prevent skipped ranges, starvation by ongoing rotation and deadline resets by a new worker. Account for sleep and clock jumps. On expiry without complete verified coverage, hold affected work until trustworthy verification. |
| Recovery | Validate the entire selected interval through the independently witnessed end, including dependencies preceding the cut and provisional ends. A newer verified image may cover old damage. Never bridge a missing required interval. |

**Accepted tradeoff.** Previously verified archived bytes can be damaged between checks. A silent fault can remain undetected until the next audit and may affect an older recovery route. No such delay applies to active data, known damage or loss of current authority. Once detected, durably pause all affected profile writers before notification. Preserve the incident, snapshots, dependencies and suspect originals. Stop affected retries, retirement and cleanup. Existing wider holds keep their scope. Loss of authoritative state pauses all accounts as before. A failed maintenance audit retains its exclusive verified restart requirement. Returning a missing file or restarting a worker never grants recovery approval.

## Upgrade without losing the previous history

Read format 1 without modifying it. Verify a healthy pre-migration image and rehearse the upgrade. Bind the first v2 range to the exact verified v1 predecessor. Retain the reader and old manifests for all retained routes. Block incompatible writers before v2 publication, including a running older client. Interrupt before and after each durable transition. On restart select a single provable lineage. Preserve the last safe state and stop if a downgrade would omit newer effects. No bulk rewriting of legacy content to make tests pass. Reuse the current snapshot and recovery machinery.

## Engineering references

- [SQLite WAL and checkpointing](https://www.sqlite.org/wal.html)
- [Existing segment adapter](../crates/adapter-sqlite/src/segments.rs) and [profile checks](../crates/adapter-sqlite/src/profile.rs)
- [Existing publication and recovery cases](recovery-tests.md)
