# Phase 3.2.3 acceptance and performance checks

Use [the full suite](tests.md#run-after-every-change) and the [existing recovery cases](recovery-tests.md). This matrix adds mandatory executable checks. The identifiers in the first column are local subcases. The second column gives starting points in the existing case map. Preserve every case, executable ID and assignment. Map all applicable cases in `scripts/cases.json`, keep `scripts/rust-baseline.txt` and any relevant classifier, Python and evidence tests current. Never count a specification, a mock alone or an unexecuted reproduction as coverage.

## Gate after every edit

**Apply [selection](test-selection.md) after every input change.** These protection cases belong to every FULL. Changes to their behavior require FULL via `bash scripts/test-regression.sh` from the repository root. Freeze all writers through the complete result before another edit. Run the [scripted cycle](test-operations.md#local-validation-command) with the [execution and fallback rules](agent-workflow.md#execution-and-review). Compare input digests before and after the run. For FULL capture all groups, counts, skips, failures and both verdicts. A stale input, dropped assignment, undocumented skip, missing result or failed review blocks completion. Exit 2 requires verified regression PASS and separately documented readiness gaps. A test failure takes priority. Never weaken the CI aggregate, packaging or approval gates. Focused checks are additional.

Use a private Bubblewrap home, synthetic profiles, real small files and SQLite, private D-Bus and Xvfb, fake time, simulated filesystem pressure, provider, OAuth and HTTP transport. Exercise production services across adapters. No Google account, live session, personal storage, NAS, changes to host controls or filling disks. Prove what the fake provider received, including unsuccessful and rejected requests, per account, ID and attempt. Distinguish transfer requests from actual object mutations. Assert stored bytes, durable state, holds, visible result and a subsequent idle pass after restart. Never treat a missing dialog or HTTP status as proof.

## Journal, migration and two clients

Preserve the original J1–J8 tests, including the two handles in the existing J7 test. Add a real two-process case. Use controlled barriers and abrupt process exits for durable boundaries. A process-stop test does not demonstrate physical power-loss tolerance.

| Subcase | Cases | Arrange and verify |
| --- | --- | --- |
| J7.1 | DB05 DB08 DB15 | Remove an interior active transaction under two live handles. Deny next check and dispatch, zero attempts consumed. Preserve the shared maintenance hold until verified exclusive restart. |
| J7.2 | DB05 DB08 | Damage a covered archive file just after a completed cycle. Verify detection by the 15-minute deadline and a shared pause before notification. Damage to a live dependency must block at the next guard. |
| J7.3 | DB05 DB07 | Cold start with silent same-length archive corruption. Refuse normal work. Validate newer recovery routes independently. |
| J7.4 | DB02 DB15 | Interrupt append, seal, directory sync, next header, boundary publication and retirement. Preserve original bytes, one lineage and the last usable route. |
| J7.5 | DB08 DB09 | A create crosses a cut, an uncertain send outlives two points. Its dependencies stay active. No premature archival, cleanup, duplicate write or budget reset. |
| J7.6 | DB07 DB08 | Restore an older copy with a later gap. Report the exact unverified interval and block approval, even with matching visible files. |
| J7.7 | DB07 DB12 DB13 | A returned newer image covers the missing prefix. Recheck the remainder, invalidate stale decisions and require fresh review and approval. |
| J7.8 | DB09 DB15 | Coordinate two separate processes, a reader, rotation and a writer. Race dispatch with lost interior evidence, then repeat with a healthy rotation. No stale admission, duplicate claim, spurious data loss or mixed generations. |
| J7.9 | DB05 DB15 | Roll back the installation marker after rotation, including missing live SQLite and a later recorded send. Detect the newer tail and hold. Repeat across v1 and v2. |
| J7.10 | DB03 DB14 | Interrupt or starve an audit during continuous sync. Simulate sleep, restart, clock jumps and a changed manifest. No overdue success, missed ranges or clearing unrelated holds. |
| JV01 | DB01 DB05 DB06 RC03 | Fixed v1/v2 bytes, mixed reads, missing fields, wrong version, old writer, rollback, migration rehearsal, unknown type, length overflow, reordered generation and extra suffix. No invented ID or silent rewrite. |
| JV02 | DB02 DB04 DB15 | Stop before and after the independent reservation, each append and sync, SQLite commit, verified completion and final marker. Inject partial writes and flush errors. Recover exact matching pairs only. |
| JV03 | DB02 DB08 | Exercise 255/256/257 transactions and bytes below, at and above 16 MiB including the footer. Snapshot inside a segment, append, seal and recover from that cut. Never split a pair. |
| JV04 | DB04 DB08 DS12 | Exercise the old 65,536 boundary and a larger total history with a pinned old backup, using valid generated fixtures or an equivalent reduced-window boundary test plus a real-count reader fixture. Include a controlled byte limit. Check reserve accounting, bounded replay, recovery activation and progress after pressure clears. Keep the existing J5 probes. |

## Automatic protection, space and GUI

| Subcase | Cases | Arrange and verify |
| --- | --- | --- |
| RP01 | DB02 DB03 | Trigger separately at 8 segments, 2,048 transactions, 16 MiB, 15 minutes with changes and large-run completion. Exercise overlapping triggers, unchanged technical state, first sync before the outer loop returns and a missed periodic tick. |
| RP02 | DB02 DB07 | Two valid technical points and a failed third. Fail during copy, close, digest, manifest, verification and boundary move. Earlier images remain usable. Do not advance the capture clock or discard history. |
| RP03 | DB03 DS12 | Simulate 24 hours, 7, 30, 90 and 365 days. Include inactivity, multiple upgrades, coincident classes, failed migration, one remaining usable image, old manual copies, open readers and long-lived operations. Check counts 2/6/7/3, expiry tied to successful migration, deduplicated storage, safe release after resolution and no endless growth absent protected causes. |
| RP04 | DB03 DB16 LC03 | Remove public creation, deletion and scheduling actions from every surface. In `scripts/locale_tests.py` update the startup probe that currently invokes `backup`. Assert the retired request cannot create a manual image, keep setup and locale checks, prove verified automatic capture and legacy manual recovery separately. Keep every earlier ID and assignment. |
| RP05 | DS04 DS05 DS06 DS12 DS13 | Simulate each threshold ±1 byte and equality for 512 MiB, 1 GiB and free-space defaults 2, 3 and 5 GiB. Exercise aliases, shared volumes, unwritten reservations and concurrent clients. No double accounting, repeated expensive checks per file, pressure deletion of protected evidence or Drive effects. |
| RP06 | DS10 DS11 DS15 UI01 UI02 | Failed rotation, justified large profile and abnormal growth. Verify exact accounting, one grouped alert only if warranted, correct navigation, safe reanalysis and a persistent reason when cleanup is prohibited. |
| RP07 | DB10 DB12 DB13 DB14 DB16 | Confirmed loss, restricted startup, newer source, zero differences, deferred or stale rows and independent pauses. Require reviewed report and separate approval. Test GUI, CLI, notifications, D-Bus, restart and headless recovery. |
| RP08 | DB16 LC01 LC02 LC04 LC07 | Four Fluent catalogs, keyboard navigation, counts, privacy, missing evidence, collapsed details, diagnostics ZIP preview and no raw identifiers. One review and no repeated popup. |

## Upload identity, response loss and throttling

| Subcase | Cases | Arrange and verify |
| --- | --- | --- |
| UP01 | FS01 RC01 | Generate, reserve and bind an ID exactly once before creating. Inspect both durable stores before POST and the exact metadata and receipt. Confirm one mapping. |
| UP02 | RC02 DB15 | Stop before binding, after binding and before sending. Drop only unused memory IDs. A bound create never receives a substitute. |
| UP03 | FS05 RC01 | Interrupt a chunk. Test 308 range, missing or invalid range, exact resumption, session 404, status 200/201 and a changed source. No duplicate data or session URL in durable evidence. |
| UP04 | DB09 RC02 | Provider accepts the create then loses the reply. Restart. Verify by the reserved ID. Exactly one mutation, one mapping and no duplicate POST after confirmation. |
| UP05 | RC01 DB09 | Force 409 after a permitted same-ID retry. Test matching, conflicting and unreadable objects. Verify before acknowledging. Never issue another ID. |
| UP06 | RC01 DB09 | Object 404 after lost access, wrong drive or missing item. Distinguish session 404. One negative lookup never authorizes a write. |
| UP07 | FS09 DB09 | Same parent, names, size and bytes under two IDs. Only the assigned identity can confirm the operation. Without durable ID or independent proof hold the create. |
| UP08 | CF01 CF02 DB09 | Change content, parent, filename, trash state, source or permission after dispatch. Preserve edits and detect conflicts. No overwrite or silent resurrection. |
| UP09 | DB08 DB09 DB12 DB15 | Restore a snapshot older than the accepted create. Replay evidence only. Confirm in isolation, report recovered confirmations and require approval. Repeat with a gap, missing ID, old v1 and a better returned point. |
| UP10 | RC02 DB09 | Two processes and a rescan race a create and manual retry. Exactly one bound identity and one successful mutation. Validate the authority at dispatch. |
| UP11 | RC01 UI01 UI02 | Exercise the initial write and three shared rounds, 5/15/30 seconds, longer provider delay, one grouped 200-file alert, a single actionable issue, tray and accessible fallback. |
| UP12 | RC01 RC02 | Restart mid-delay, go offline, pause, click Retry twice and reconnect. Keep original budget, deadline and ID. Verify before any new write. |
| UP13 | FS09 GD05 | Two accounts and shared drives with overlapping names. Never exchange pools, claims, IDs or notifications. Verify parent, access and account-specific limits. |
| UP14 | FS03 FS09 | Preassign folder IDs, lose creation reply, verify folder type and ancestry before adding children. Repeat after a rename. |
| UP15 | GD02 GD03 GD04 GD05 | Separate DOCX gets its own ID. No pregeneration for native conversion, existing update or unsupported resource. No blind resend of an ambiguous conversion. Never switch export policy. |
| UP16 | RC01 DB04 | Missing generator, malformed response, wrong count, duplicate IDs, timeout and failed persistence. No ID-less create or retry storm. Keep the original data. |
| UP17 | DB09 RC02 | Accept PATCH but lose reply, then restart and restore an older copy separately. Match only the original ID, revision and expected result. One remote mutation, competing edit held. |
| UP18 | FS01 ST01 ST02 | Repeat create, interrupted receipt and changed local source through real Mirror and Stream service paths with fake Drive. Preserve staged bytes, pins and offline content. No real mount required for the simulated paths. |
| Q01 | RC01 FS01 | Ready demand 0, 1, 5, 30, 99, 100, 101, 500 and 10,000. Assert exact sizes and call counts. Include reserved, filtered, pending, cancelled, cached and in-flight work. Verify integration on a small real queue and simulate the large queue without transferring files. |
| Q02 | RC01 UI02 | Inject quota-related 403, permission 403, 429, 5xx, delayed responses and a provider delay longer than 30 seconds. Verify bounded jitter with a seeded clock, coordination across workers, no pending-demand flood, no independent transport retries and no unrelated account blocked for an account-only failure. |
| Q03 | DB09 RC02 | Late receipt and an edit after dispatch. Never promote changed local bytes as the attempted revision. Assert targeted GET, zero duplicate creates, no list per file for confirmation and no raw provider data in logs or exports. |

## Bounded performance comparison

Integrate deterministic invariants and a small rotation/progress smoke test into the mandatory suite. Keep the separate comparative experiment focused. Never defer required verification of a changed input. Measure an unchanged historical baseline and the final candidate on matched synthetic data, settings, build mode, disk, protections and warm-up. Keep external measurement scaffolding private. If an instrument needs source edits, those edits also require full regression. No artificial bypass of holds. Compare like-for-like release builds. Never label a historical table as a new measurement.

- Compare **128, 256 and 512** transactions per physical file with **16 MiB** fixed. Preserve the independent 8-segment, 2,048-transaction and active byte/time triggers. Record the first trigger fired. Use isolated test parameters with no public setting. Measure near empty, 1, 4 and 8 segments where reachable, before and after a point, at fixed active length with growing retained archive and with a pinned dependency. Record early cuts when some states are unreachable.
- Use small synthetic 4 KiB files and valid generated journal fixtures to exercise at least two point cycles per configuration. Run a small end-to-end initial sync, subsequent idle scan, ordinary edit, atomic replacement and remote change. Compare median and p95 of `check_dispatch` over repeated calls, slowest call, file latency, critical-section wait, bytes inspected and written, directory entries, peak memory, space, point cost and count, HTTP calls, request batches and actual mutations. Distinguish method spans from exclusive times and logical reads from device I/O.
- Aim for **under 20 ms per active check** on the reference profile. Report samples, distributions, limits and misses. Do not silently relax the threshold or J7. Keep 256 as the initial setting and report the evidence for any tuning proposal. No speed claim from file counts. Report the cost and completion of an archived audit separately. Verify progress past the previous capacity boundary and no growth of hot checks with a fixed active range as archive size increases.
- Use a short pilot and bounded repeated samples. A timeout is censored data. Keep verified counts and explain limitations. Stop an unproductive measurement, then continue correctness work. Do not repeat the hours-long 10k/50k/100k campaign. Time limits for extra measurements never apply to required regression. A functional pass alone proves no performance result.
