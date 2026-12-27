# Test performance and isolation

Optimize whole-run time without changing what a passing check proves. Keep [FULL](tests.md) available as a reference. Never use an existing test outcome, an execution log, a persistent database or a shared user profile as a speed optimization. Use the same candidate and frozen dependencies to compare implementations.

## Clocks and forecasts

Capture all groups, even below one second. Record wall time, execution status, isolation, engine and version, cache class, toolchain, job counts, test threads, feature set, environment class, inputs, resource peaks and command intervals. Keep identifiable data out of logs. Build time reported inside Cargo test is part of that command. Derive critical elapsed time from interval unions and the actual schedule. Never add nested or concurrent times as independent work.

Keep up to ten verified comparable samples per signature on private persistent storage. Split CI vs local, cold vs warm, materially different workloads, runner or policy versions, resource classes and profiles. A fresh warmup, interruption, unsafe run or unexplained failure cannot contribute. Verified regression with unchanged coverage-only gaps can contribute. A valid sample is timing data only.

For a safe TARGETED plan compare the median recent matching elapsed time, or a calibrated non-overlapping group model including fixed cost, to the matching FULL median. Require three comparable observations for each estimate. If the estimate is missing or unreliable, keep the correct minimum. Missing impact information always forces FULL.

- Elevate to FULL when predicted TARGETED is at least 80% of FULL **or** the saving is less than 20 seconds. At 150 s FULL, 120 s promotes and 119 s stays TARGETED. At 80 s FULL, 61 s promotes and 60 s stays TARGETED.
- Use this economic promotion only when a spare FULL fits without consuming protected capacity. Record the estimate, sample count, decision and reason if declined. A mandatory FULL without capacity blocks new work. Never start TARGETED and immediately repeat it for cost alone.
- Warn when three consecutive comparable runs each exceed a fixed preceding median by at least 25% and at least five seconds. Exclude the suspect streak from that baseline. Do not generate extra runs or change verdicts for a timing warning.

## Local resource profile

Use the approved offline runner. Fetch locked dependencies only during the separate authorized preparation step. Prefer a persistent, private `CARGO_HOME` such as `$HOME/.cache/revolution-drive-dev/cargo` with only approved dependency material exposed to the sandbox. Never expose a developer home or credential/config files. Keep the toolchain pinned to the tested project version.

For repeated compatible local builds prefer a private non-symlink `RD_TARGET` under `/tmp`, for example `/tmp/rd-setup/isolated-target`, with `RD_LOCAL_INCREMENTAL=1`. Validate every parent, ownership, permissions, cache identity, available space and exclusive use. Recreate safely if volatile storage vanished. A fresh isolated target under the runner's trusted root is the fallback. Keep `RD_REPORT` and task evidence outside the checkout and volatile storage. Never delete unrelated caches or mount a new filesystem. No project outputs or reports in the cache.

Use the effective minimum of cgroup, host and filesystem headroom with live usage and reserve. Read CPU quota and cpuset, memory current/max/peak/events, swap and tmpfs capacity where available. Treat a tmpfs capacity above the container limit as virtual capacity. Do not add it to RAM. Observe before launch and between expensive groups. Compare host usage against MemTotal and cgroup usage against its own finite limit. Apply the higher pressure and the smaller available byte count. Missing readings require conservative concurrency even when the remaining signal is healthy. An explicit unbounded cgroup limit is distinguishable from a missing reading.

| Pressure against effective memory ceiling | Admission behavior |
| --- | --- |
| Below 70% with safe predicted headroom | Use a validated local profile. |
| At least 70% | Reduce concurrency for new work. Avoid additional warm targets. |
| At least 85% | Admit no new parallel heavy groups. Use conservative settings and a proven safe fallback for subsequent starts. |
| At least 90%, growing OOM counters or unsafe space | Block additional heavy starts, preserve evidence and diagnose. Never classify an OOM or truncated report as a pass. |

No changes to LXD, swap, tmpfs mounts, kernel or production storage thresholds. Missing telemetry defaults to conservative admission. A valid unlimited CPU quota still has a positive period. Missing quota, affinity, cpuset or OOM counters limit local concurrency to one heavy group. Preserve known resource stops and the last complete OOM counters on incomplete readings. Use synthetic resource traces for boundaries. Do not fill a disk or force an OOM. Pass a bounded allowlist of integers to Bubblewrap, never arbitrary host variables. Keep hosted CI independent.

## Execution

- Local reference uses the pinned classic Cargo path. Measure before increasing build jobs from three or test concurrency. A first comparison may use six build jobs and eight test threads on eight effective CPUs. Check oversubscription including nested workers. Never overlap unrelated Cargo writers on the same target.
- Keep case homes, SQLite files, WAL, SHM, locks and volume ledgers independent. Within a shared-volume case preserve common `XDG_DATA_HOME` and `RD_TEST_CAPACITY_HOME` across profiles, aliases, workers, child processes and restarts. Measure process startup separately. Remove a redundant child only with proven equivalent isolation. No global mutable environment in competing tests. Never shorten durability, migration, crash or recovery checks.
- Share immutable fixture ingredients only when equivalence is proven. Clone independent writable fixtures per test. Keep initial creation, migration, contention, backup and recovery paths real. Never copy a live SQLite database to simulate a clean seed.
- Profile LC05. Keep its temporary target across the mutations of one isolated fixture. Retain all rebuild and expected failure assertions. Overlap only a disjoint private phase with independent work. Serialize shared workspace builds and collect child status. A failed overlap remains a failure.
- Preserve the GTK display, D-Bus service, simulated Drive and OAuth, locale checks, packaging inspection, Clippy, formatting and both builds. A fast run missing one of these cannot be equivalent.

## Rust test execution (T3.2)

Classic Cargo is the only supported Rust test runner locally and in CI. FULL runs the locked offline workspace including doctests, then runs the ignored D-Bus client check once on its private bus. Verify the retained Rust identities, assignments, outcomes and exact command set. Reject unexpected ignores, duplicates, filters, missing tests and incomplete commands. Only the two documented hardware or manual omissions may remain. Preserve failures and interruptions without an automatic retry.

The owner retired the optional runner after the completed local experiment. N01 and N06 and the runner-specific parts of N02, N04 and N05 are withdrawn. N02 retains complete workspace coverage, N03 retains the D-Bus and ignore rules, N04 retains failure and inventory checks, and N05 retains isolation, nested worker and resource safeguards. Keep the original criteria and historical results in the private audit record.

The local runner uses a locked persistent target and quarantines unverified or incompatible artifacts. It records the actual compiler and the resource limits in the timing signature. A missing compiler is never proof of compatibility. Historical memory counters remain separate from new events.

### Cache ownership

A nonblocking exclusive lock on the private target directory covers admission, compatibility checks and the entire sandbox lifetime. Only a marked test cache with matching private metadata is warm. If that evidence is absent or incompatible, preserve the old contents under a separate private sibling directory named .rd-incompatible-* before rebuilding. Unmarked nonempty directories remain ineligible. A second writer must wait outside the runner. The hosted profile still requires disposable storage.

### Comparable runs

The producer and planner share the t3.2 signature. It includes the policy, engine, workload, actual toolchain, incremental setting, profile, effective CPU and memory ceiling, feature scope and concurrency limits. A forecast requires readable compatible cache evidence. Missing or unmatched history disables economic promotion. Keep FULL and the bounded GUI TARGETED workload in separate buckets. Partial timing records never establish readiness.

RD_SANDBOX_JSON records concurrency observed in the isolated process. RD_RESOURCES_JSON records the sandbox duration, largest child RSS in KiB and the maximum cgroup memory.current sample in bytes at approximately 250 ms intervals. The cgroup includes other activity and caches. This sampled maximum may miss short peaks. Keep measured command intervals and the complete elapsed time separate.

### SQLite observations

In timed local suites the private volume helper records nanoseconds for home allocation, wall time to the child's fixture entry and complete child process duration. RD_VOLUME_JSON contains only those timings and the disposable RP05 comparison. A nested worker that switches its temporary root keeps the new root private and emits no sample into the parent. Concurrent durations overlap and cannot be added to wall time. The comparison lives in the SQLite adapter because the composition tests import the volume helper directly. It initializes a real SQLite state schema, validates two copies of a closed image, writes and rolls back a transaction, reopens it and checks both the untouched copy and the original. Compare the cost of the template plus copies with two fresh initializations. Never share a mutable profile or replace migration, interruption or shared-volume coverage with the copy fixture.

### Bounded LC05 scheduling

One worker remains the default. The opt-in local two-worker experiment can overlap the disposable LC05 build with unrelated desktop checks at normal pressure. Only the main worker uses the primary target. LC05 retains its own temporary home, target, private mutation and probe order. Join it and propagate any error before checking the main target. RD_LC05_JSON reports the cold build, changed catalog, removed catalog, both expected build failures and final main build. The independent worker failure fixture checks error propagation, isolation and cleanup. No overlap is enabled on hosted runs.

### Admission between groups

Before each local Cargo group, including partial runs and LC02 and LC05 builds, wait for a fresh observation. The parent samples even with timing disabled. Only a monotonic timestamp and capped integer limits enter a separate read-only mount. At elevated pressure, serialize new heavy work and cap jobs and threads. Wait for running work to finish before admitting another group. A lost feed, a new OOM, unsafe space or critical pressure blocks further starts and preserves completed observations. Hosted settings stay independent.
