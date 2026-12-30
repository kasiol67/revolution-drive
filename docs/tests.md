# Revolution Drive · Regression tests

**Verification is mandatory after every change.** Use [selection](test-selection.md) for all edits and [shared limits](test-operations.md) before writing. QUICK and TARGETED report only their actual scope. Require FULL for a finished candidate and all CI. [AGENTS.md](../AGENTS.md) governs execution. The developer alone checks real Google sign-in.

Apply [all phase 3.2.3 cases](phase-3.2.3-tests.md) through this same run. Register implemented coverage with real executed identifiers. Report missing behavior honestly.

## Run after every change

Apply the selected level from the repository root. The following command always runs FULL. The complete procedure, case matrix and two verdicts below describe FULL.

```bash
bash scripts/test-regression.sh
```

1. **Identify the exact input.** Record the branch, base commit and a digest of the actual test inputs, including staged, unstaged and relevant new files. Test the modified tree directly. Exporting `HEAD` alone misses uncommitted changes. Exclude generated outputs and keep reports outside the source tree.
2. **Prepare an isolated environment.** Use the [isolation rules](#isolation-and-fixtures). Abort before starting the application if containment fails.
3. **Run every automated group in FULL.** Include all workspace, synchronization, recovery, storage, OAuth simulation, UI, packaging, [localization](#localization-tests) and [workflow policy](#workflow-policy-tests) checks. A partial plan never satisfies this command.
4. **Compare results.** Check actual bytes, identities, pending operations, notifications and the request history, including rejected requests. Compare the executed case IDs with the required matrix. Investigate removed, ignored or unexpectedly filtered tests. Compare with the last passing run when available.
5. **Report and clean up.** Recheck the input digest. A changed input invalidates the run. Preserve only redacted results. Stop workers, close databases, unmount test mounts and remove only disposable resources owned by this run. Clean up after failures too.
6. **Repeat after any further edit.** Before declaring completion or merging, confirm that the latest result covers the exact current change. Never rely solely on a previous commit, a focused test, successful compilation or a future CI run.

## Local regression reporting

Apply the [risk and staffing rules](agent-workflow.md#risk-and-staffing) and [work limits](agent-workflow.md#work-limits). For every risk level follow [repair iterations](test-selection.md#repair-iterations). The coordinator invokes the [scripted cycle](test-operations.md#local-validation-command) once. Scripts select, execute and verify checks. Read the compact result first. Expand only relevant failed checks, changed coverage or evidence issues. All levels require receipts. The numbered reporting steps below apply to FULL. Follow the [execution fallback](agent-workflow.md#execution-and-review).

1. For repeated local runs, check for an existing private `RD_TARGET` under `/tmp`. Reuse it exclusively for sequential builds of the same trusted project and compatible toolchain. If absent, start with an empty private directory as described in [First setup](#first-setup). If unsure, use a fresh directory. Reuse build artifacts only. Never reuse test outcomes or persistent fixture state. Keep the default isolated test environment fresh and leave hosted CI unchanged.
2. For FULL the cycle invokes the exact command above. The supervisor captures its exit status directly and keeps the complete sanitized console log and a fresh `RD_REPORT` in a private directory outside the checkout. Use the runner's verified verdicts. A missing or invalid report blocks a pass. Never infer success from a console excerpt or exit 2.
3. For local repeated builds with a private `RD_TARGET`, set `RD_LOCAL_INCREMENTAL=1`. The runner enables Cargo incremental compilation only outside CI with a private cache and this explicit opt-in. Keep the same path for this trusted series. Unset the flag for a fresh control or when cache correctness, storage or compatibility is uncertain. Start a new private cache for a cold build. Incremental compilation uses extra disk space. Do not weaken storage checks, skip compilation commands or share caches with hosted CI.
4. With a fresh `RD_REPORT` path, local runs print timing diagnostics and a short summary for verified passing regressions. The complete JSON still carries every case and gap. Failures and incomplete runs keep their detailed diagnostics. Timings use a monotonic clock. The workspace test command includes build and execution time. When Cargo reports a recognizable test profile build duration, record it separately within that interval. Treat timing text only as diagnostics. CI uses the unchanged detailed summary.
5. Check all evidence programmatically, including revision, input digest, command status, both verdicts, counts, failures, skips, cases, assignments and gap reasons. Keep the versioned coverage checks authoritative. When available, compare with the previous verified run for changes, including new or altered gaps. The first verified run establishes the local comparison point. Never substitute previous results for current execution.
6. Return a compact summary and private evidence paths. Include changes, blockers and relevant failure details. Keep unchanged gap lists and full JSON out of routine chat. Preserve all required reports and disclose unresolved issues. Use available timings from up to three normal runs to investigate a slowdown. Identify mixed build and test intervals. Never alter source timestamps or schedule extra benchmarks solely for this summary.

Independently disposable test cases must not inherit reservation records, locks or low-space pauses from unrelated cases. Within a shared-volume case keep real coordination across profiles, aliases, workers, child processes and reopenings. Preserve capacity thresholds and checks at each write. Use equivalent simulated capacity and fixed data to distinguish isolated from deliberately shared state. Never change process-wide environment variables from concurrent test threads.

The SQLite and composition tests use [a private data home](../crates/adapter-sqlite/src/test_volume.rs) per independent capacity scenario. The normal workspace run still schedules every test. Following the existing cross-device Mirror probe, a child runs the named body and must report exactly one successful result. Its private directory (mode 0700) outlives all profiles, restarts and nested workers in that scenario. A separate profile directory alone would leave the device ledger shared across unrelated tests. DS06 checks both a retained claim across processes and the same request in a fresh group on the same filesystem. Synthetic profile roots that bypass initialization request mode 0700 at creation, including those on a second volume. DS06 also verifies that inspection rejects an empty 0755 root without adjusting its permissions. Only disposable test data is removed at teardown. No production claim is reclaimed or discounted.

## Two verdicts from one run

| Evidence on this checkout | Regression Tests | Release Readiness | Local exit |
| --- | --- | --- | --- |
| All implemented checks and all required automatic cases pass | PASS | PASS | 0 |
| A test, command or coverage comparison fails, even with other gaps | FAIL | FAIL | 1 |
| The only remaining issues are documented PARTIAL or MISSING cases | PASS | BLOCKED | 2 |
| Setup, execution or evidence is incomplete or invalid | BLOCKED | BLOCKED | 2 |

The [classifier](../scripts/evidence.py) checks exact case IDs, assignments, test results, ignored IDs and commands. PARTIAL means every listed test passed but a documented requirement remains uncovered. MISSING means an explicitly documented gap with no assigned test. An absent execution of an assigned test blocks regression. A failed assertion takes priority over gaps. Both checks must pass for **Full regression** and any package. The detailed summary and the full JSON list affected IDs and reasons. A short local summary points to the full JSON. Real Google login, hardware FUSE, desktop Secret Service and installed Flatpak checks each need separate evidence.

Use a full Git checkout. The versioned [case map](../scripts/cases.json) and [Rust inventory](../scripts/rust-baseline.txt) retain the floor from 5b14ea8. The runner compares them with that revision and every subsequent recorded inventory change in the history of the checkout, including both sides of PR merges. Record each new test and its assignments in the same reviewed change. An extra Rust test needs an inventory entry. Preserve old IDs and assignments. Promoting a case requires a newly implemented passing test assigned to it. Adding an existing test from another case cannot justify the promotion. Losing a PASS, dropping PARTIAL to MISSING or exchanging tests between cases fails even when totals match. No run rewrites the baseline.

Set `RD_REPORT` to a new file in a private directory outside the checkout to keep the JSON locally. The suite returns individual check results through a private, unlinked file passed on standard input. It duplicates that descriptor without inheritance and gives test children an empty standard input. Console streams carry diagnostics only, even when a launcher combines them. After successful cleanup the outer runner verifies stable inputs and rebuilds the verdicts before publishing the report. CI checks the actual checkout, contributor head, event, workflow, run, attempt, input digest and process code. Missing or inconsistent evidence cannot pass. See [the workflow gates](github.md#mandatory-regression-checks). The [classifier tests](../scripts/evidence_tests.py) use a separate in-memory matrix for full PASS, an assertion failure during partial coverage, missing tools, lost assignments, corrupt or missing reports and mismatched identities.

## First setup

The bootstrap procedure applies whenever the runner is incomplete. The [runner](../scripts/test-regression.sh) and [case map](../scripts/cases.json) now exist. No complete passing baseline has been established.

### Reproduce the foundation checks

On Ubuntu with Rust 1.93.1 and Python 3.11 or newer, install the following prerequisites. The workspace declares Rust 1.92 as its minimum. The initial local build used Ubuntu 26.04, GTK 4.22 and libadwaita 1.9. GTK 4.14 and libadwaita 1.5 are the feature floors.

```bash
sudo apt-get install build-essential pkg-config libgtk-4-dev libadwaita-1-dev libfuse3-dev libsecret-1-dev libssl-dev libsqlite3-dev libdbus-1-dev librsvg2-common libglib2.0-bin dbus-daemon xvfb xauth appstream desktop-file-utils bubblewrap python3-yaml
rustup toolchain install 1.93.1 --profile minimal --component rustfmt,clippy
export RUSTUP_TOOLCHAIN=1.93.1
export CARGO_HOME="$(mktemp -d)"
cargo fetch --locked
bash scripts/test-regression.sh
```

Distribution Rust, Cargo, Clippy and rustfmt packages of the same version also work. Run in an environment permitting Bubblewrap network and process namespaces. Never disable isolation to work around a kernel restriction. Use an empty, private external `RD_TARGET` under `/tmp` for repeated local builds of the same trusted project. Do not share that directory across trust boundaries. Dependency preparation needs only registry access. No Google account, desktop session, Flatpak Builder or signing material is required.

[regression.py](../scripts/regression.py) fingerprints the index and actual files, rejects symlinks, copies the nonignored tree without Git metadata and checks the original again. It starts an isolated home, private X server and bus with loopback only. [suite.py](../scripts/suite.py) runs the commands below, a workspace build, an isolated D-Bus rerun, CLI locale probes, GUI process and private D-Bus startup checks, metadata, input, documentation and policy checks. On disposable GitHub-hosted runners the action sets `RD_HOSTED_BOOTSTRAP=1`. Only Bubblewrap initializes namespaces via sudo. It uses a private target filesystem, drops capabilities and maps a nonzero UID before the shell starts. Use a synthetic passwd, group, machine ID and hosts file. The temporary source and toolchain copies on the single-use Actions host are traversable by the mapped UID and mounted read-only. Check effective capabilities, no-new-privileges and the loopback-only network before running tests. Preserve the sanitized stdout outside the repository. Exit 0 requires all cases. Exit 1 indicates failure and exit 2 indicates incomplete coverage or setup. Any nonzero exit blocks merging.

The [machine-readable map](../scripts/cases.json) uses Cargo test executable names followed by a slash and the full libtest name, or Python module and function under `scripts/`. Rust executable names map to the crate of that name with hyphens normalized to underscores. Binary `revolution_drive` is the CLI. The integration targets are [file_operations](../crates/composition/tests/file_operations.rs) and [catalogs](../crates/i18n/tests/catalogs.rs). The runner compares actual results and [the retained test inventory](../scripts/rust-baseline.txt). The old test named `a_few_deletions_need_no_confirmation` now checks that confirmed individual deletions below the bulk threshold do not require a second confirmation. Additional tests reject missing or foreign evidence. The renamed baseline tests ending in `waits_for_review` and `during_rescan` now require preserved identities and no automatic resurrection after a remote deletion or a selection change. The former automatic conflict-copy and shortcut overwrite tests now require both versions to remain untouched. Mirror reports the conflict and awaits a separate resolution flow. EX03 compares equal-size replacements with equal timestamps and checks a subsequent edit after two scans. A retained directory awaiting a new folder record cannot prevent byte-verified file adoption. EX04 reopens SQLite and repeats selection and reconciliation through the original folder and its parent, including a rename before or after exclusion, following either an in-place or atomic save. Recreating the old path with unrelated bytes must hold both files for review even if the edit has replaced a different tracked file. Check both IDs across two more scans. LC01 checks function references and named call arguments and validates the redacted locale, file and message ID or line in the failure summary. PK01 uses inert files to reject private recovery manifests, working SQLite images and sidecars, pending schedules, device reservations, displaced content, Stream stages and cache blocks even without a main database. PK01 rejects unapproved environment mappings at the manifest, module, runtime, architecture, workflow and composite action levels. Denial fixtures cover both workflow extensions and nested local actions, including tracked paths named target. CI01 checks offline branch requirements against the named job and its GitHub Actions source. CI06 checks the main-only production policy, owner identity and signing gates. CI02 includes PR and issue templates. Verify live settings separately following [repository protection](github.md#repository-protection). Codex may only read these GitHub settings. Apply the local selection policy after every change. CI05 exercises the actual aggregation script with skipped, cancelled, failed and successful job outcomes. It also checks stale reports and failure propagation through the preview and release gates. CI07 checks overlapping preview requests, unverified owners, same-run reruns and completed retries. EX03 also checks recovery from a symlink cleanup error. EX01 checks that a same-size shortcut edit with the old timestamp cannot become the cleanup baseline. TR02 covers a previously tracked child moving into a folder after local removal, a child moved out before confirmation to a new or occupied path with and without an atomic rewrite, and a shortcut without a local mapping. EX04 also tests edits moved into or out of a narrower selection. An empty scan must preserve an unresolved mapping across restart. FS03 moves a file to a free name or onto a second mapped file with the parent still present. Also move across separately selected roots and recreate the original path, including deterministic reuse of the previous inode. Introduce a new remote ID at the destination and preserve both identities with and without a replacement at the source. Repeat with an atomic save, a recreated source with the original inode and a stale deletion confirmation. FS04 preserves size and timestamp across a replacement, checks identical and changed bytes and verifies the next remote download and idle scan. A missing Drive digest must hold the local edit without publication on both scans. FS08 exercises a symlink both before a scan and during a download. A gap describes missing assertions even when all referenced tests pass. An empty list means no equivalent executable coverage. Add tests and close a gap in the same reviewed change. An inherited characterization of different behavior cannot satisfy an acceptance case.

[Review scope](agent-reviews.md#decision-table) and [test selection](test-selection.md) are distinct. Verify actual files and index. Follow [new revision checks](test-publication.md). Never relabel a report.

DC01 exercises the review policy and the local helper with disposable Git repositories inside the existing isolated inputs.docs check. Cover full and incremental verdicts, limits, findings, drift, interrupted records, publication equivalence, handoff and private ref cleanup. Use only a temporary private state home and synthetic Git data. No access to real task records, refs or providers. A skipped fixture or failed assertion must fail the check. Keep existing inventories and gates intact.

DC01 checks the shared repair policy links and required terms and rejects the former mandatory tester assignments. It checks the role roster, matching names, model fields and references to the common policy, workflow and safeguards. Each role inherits the protected guides through both root policy sections. DC01 also validates the GitHub commit and publication authority contract across the root instructions, guides and all roles (primary Codex coordinator only among AI agents, Antigravity strictly read-only on GitHub, no subagent commit or publication authority). The check rejects missing references, weakened prohibitions and common task-specific identifiers using in-memory negative cases. Reviewers still verify the actual responsibilities, risk classification and limits.

The workflow fixtures in scripts/t3_tests.py use isolated synthetic data and simulated time. G06 and B08 now require a fourth attempt and preserved counts on resolution. The explicit cap fixture still rejects exhaustion. The former post-pause launch now rejects new starts and retains settlement of an already launched test. The overlap cases debit before STOP and keep measured intervals. The assignment test checks unchanged charges and protected resources separately from the changed unit balances. No fixture grants acceptance or proves chat delivery.

DC01 checks the test guide against the setup action, executable commands in the runner, test map and repository links. It rejects invalid command fixtures without running arbitrary documentation text. The default command reports three ignored integrations. Run `cargo test --locked --offline -p revolution-drive-adapter-dbus -- --ignored client_controls_the_served_host` inside the private session. The hardware FUSE test and desktop Secret Service probe remain separate. The isolated portal test exercises the D-Bus request and descriptor, including a denied response. It cannot establish behavior of a particular installed desktop or Flatpak runtime. [Locale probes](../scripts/locale_tests.py) compile the catalog example in isolated copies and test changes to discovery. They never use documentation samples. [Workflow simulations](../scripts/workflow_tests.py) use disposable Git and artifact fixtures. The publication script runs only in an isolated fixture with synthetic command doubles for Git, GitHub and signing. No real approval, signature, tag or release is created.

### Bootstrap steps

1. Inspect `Cargo.toml`, `Cargo.lock`, workspace members, active features, tests, CI definitions, database migrations, FUSE adapter and packaging scripts. Identify all paths that can reach a real account, desktop session or home directory. Isolate those paths before executing application tests.
2. Create `scripts/test-regression.sh` or make it delegate to the existing test system. Use one command locally and in CI. Fail on command errors, failed assertions, unsafe network or filesystem access, missing required cases and unexpected skips. Never turn a failing command into success through a log pipeline.
3. Reuse existing tests that meet the assertions below. Add the missing tests. Record each case ID against its actual test name, target and location in this document or a checked-in manifest linked here. Parameterized tests must identify each variant. Keep the mapping current. Have the runner compare it to tests that actually ran.
4. Before the runner is ready, run all available checks safely after each edit, record missing checks as **BLOCKED** and finish the runner. Do not claim a green baseline by suppressing failures. Run the complete suite as soon as the runner exists. Keep the first passing result as the comparison point for later changes.

### Commands the runner must cover

Prepare the repository's Rust toolchain, GTK4, libadwaita, FUSE development libraries and disposable display and session services. Resolve locked dependencies in a preparation stage without any Google credentials. Cache dependencies separately from user data. Then deny external network access for the test process and its children.

```bash
cargo fmt --all -- --check
cargo clippy --workspace --all-targets --locked --offline -- -D warnings
cargo test --workspace --locked --offline --no-fail-fast
```

Run these commands within the isolated environment. Cargo offline mode controls dependency resolution only. Enforce test network isolation separately. Include feature-specific targets, integration tests, UI checks, metadata validation and any cases not discovered by the default workspace command. Record exact extra invocations when inspecting the repository. Do not run every ignored test blindly. Classify them first and keep live login out of all automated paths.

## Isolation and fixtures

- Use a fresh temporary home, XDG data, config, cache and runtime directories, private session bus, fake secret store, test database and isolated display. Provide only a prepared toolchain and dependency cache. Do not inherit host OAuth configuration, browser cookies, unlocked keyrings, cloud mounts, personal directories, publication keys or production environment variables.
- Use real files and the real synchronization engine inside a unique temporary directory for each case. Place separate roots for accounts A and B inside it. Use a disposable database initialized by actual project migrations. Reject unsafe paths, symlink escapes and attempts to open a non-test profile.
- Simulate Drive with state in memory or a local test service restricted to loopback. Track accounts, stable file IDs, parents, names, contents, checksums, versions, permissions, change events and Trash. Simulate duplicate names, pagination, missing checksums, timeouts before and after a write, permission errors, throttling and outages. Simulate browser callbacks, account selection and token refresh. Generate inert values at runtime. Never contact Google, even with a test account.
- Run a request recorder at the transport boundary. Capture the method, operation, synthetic account, item ID, parent, revision, safe metadata and result. Exclude credentials and authorization headers. Fail immediately on external network access, permanent deletion, emptying Trash, a wrong-account write or any forbidden operation, even if the fake service would reject it.
- Use deterministic timestamps, controlled events, bounded waits and a reproducible seed. Advance a test clock for retries. Wait for a known state, then run another scan. Never use an arbitrary delay as proof that synchronization finished. On restart cases, dispose of the worker and reopen the same temporary database and filesystem.
- For each case, start from a known fixture. Assert preconditions, apply exactly the listed actions, wait for the worker and compare both sides. Repeat the final scan. Unchanged data must produce no additional writes. Preserve the seed and a sanitized operation trace for failures.

## Automated file operation tests

Run every row in FULL. Test each listed direction or failure separately. The [sync rules](synchronization.md) define the expected behavior and the [interface guide](interface.md) defines user-visible consequences.

| ID | Arrange and act | Required assertions |
| --- | --- | --- |
| FS01 | Create a local file, sync, edit it and sync again. Include empty, binary and Unicode files. | Exactly one new Drive ID. The next write updates that ID. Verify complete bytes and stable mapping. |
| FS02 | Create and edit a file on fake Drive. Deliver duplicate notifications. | The local copy tracks each revision with no echo upload or duplicate. |
| FS03 | Rename a file and move a nested folder, first locally and then remotely. | Preserve identity, descendants and contents. No spurious deletion, recreation or duplicate. |
| FS04 | Apply an atomic save, repeat a content-identical save and change only timestamps. | Publish only genuine edits. No transient empty file, deletion or transfer loop. |
| FS05 | Pause, edit locally, go offline, restart and reconnect. | Pending work survives and is applied once. A changed remote revision triggers conflict handling. |
| FS06 | Interrupt a download, deny a write or simulate disk full. Retry after recovery. | Preserve the last complete copy and any user edit. Show the failure and replace safely after success. |
| FS07 | Simulate a burst of changes across multiple remote listing pages. Repeat a page and interrupt enumeration. | No lost items, duplicate mappings or deletions inferred from an incomplete listing. |
| FS08 | Apply filename and extension filters. Add a link pointing outside the test root to a sentinel in the disposable parent directory. | Filtered items do not propagate. The sentinel stays unchanged. No read, upload or deletion through the link. |
| FS09 | Create the same filename under two IDs and a matching path on account B. Remove the first sibling, add another and restart. | Preserve stable names for surviving IDs. No update reaches the wrong file or account. Repeat with duplicate folder names. |

### FS03 simultaneous moves and interrupted confirmation

Move an ordinary HTML file into a local subfolder and rename its original Drive item before the next scan. Repeat with a binary file and an extension change. Check one local move, matching bytes, identity, counts and a single confirmed destination in SQLite. Reopen for a quiet scan without transfers, deletion or conflicts. Swap two folders and verify the intermediate step, both children and the parent ID of a new upload.

Also change local bytes in place while preserving size and time, keep a physically missing destination mapped to a different ID and swap the same folders on both sides. Check that the worker preserves ambiguous data and makes no dependent write. Move a regular file into another selected folder on the same drive and immediately rename it locally. Require a single verified provider move without a stale selection or pending operation.

Try both ID orders for a move chain and reuse a freed name for a new folder. Repeat a denied move with a new file or a folder on the previous path. Protect children of an occupied folder even without a planned move. Substitute a regular file for an outgoing folder between scan and dispatch and check for zero requests.

For RC02 and DB09 interrupt a dispatched local move after the rename. Reject the obsolete mapping before and after reopening. Reconcile one attempt from current evidence and repeat the scan. For both Mirror move directions, reject missing, mismatched and unrelated mapping records atomically. Check that a repeated acknowledgement cannot restore an obsolete path.

Swap two parents while a child changes its Drive name to an occupied name. Check both a local folder and private contents inside a nested folder. Observe the first attempt as well as recorded provider requests. Repeat with an unambiguous writable shared parent and verify the actual parent of each new object.

Interrupt a file swap at the temporary step. Reopen SQLite and exclude the original selection with cleanup. Check that the selected copy and the edited sibling survive. Move a directory tree between selected roots on the same drive, from either side. Reopen after dispatch and before confirmation, reject a mixed selection and verify the complete subtree and a quiet scan. With both local files absent, a remote name swap must not leave the worker silently waiting.

Retain an earlier inconsistent temporary mapping under a still selected root without migrating it. Replace the selected grandparent during creation while keeping the parent directory and file inodes unchanged. Confirm that no provider write is sent.

Check both directions with a newly discovered destination parent. Relocate a destination after scanning and require zero Drive mutations. Edit a child after scanning and require its bytes to reach Drive on the next pass. Verify the restart refusal with an extra provider parent, followed by recovery once the evidence agrees. Exercise the missing-file cycle through a new directory, and check progress outside a retained historical conflict.

Move a folder under a parent whose own move comes first or last by ID, and under a new folder that needs a file to release its name. Verify both directions with a substituted directory, including restart. Check a rename in place without child creation permission and with changed ancestry. Verify both durable conflicts in a missing pair that blocks two new directories.

Nest two outgoing folder moves in both ID orders. Check both live routes, a removed child during incoming and outgoing moves (including an edit preserving size and time), a file and directory trading names, two missing subtrees trading names and the equivalent chain with a free destination. Check the original IDs after reopening.

Move an empty mapped folder onto a newly listed writable share and check that neither adoption nor a child write occurs. Move a parent locally and a child into that parent on Drive with both ID orders. Check both receipts and the exact movement count without any deletion, including a subtree of 50 files.

Exercise the reverse parent dependency and an outgoing departure from a renamed ancestor, in both ID orders. Check actual identities and movement counts with up to 50 descendants. Extract a file before moving its folder into a writable share and check that neither permission setting allows temporary exposure. Recreate the old name of a mapped directory and check that creation cannot assign a second ID before or after a scan.

Check the prior subtree when its parent leaves a renamed ancestor. Restore a missing file only after verified release of a folder name and preserve an unexpected occupant. Replace the local source parent before and after the scan and distinguish an atomic file save. For CF01 verify both versions, durable file identity, no folder dispatch, restart and independent progress when a disputed file already belongs or just moved into a folder on Drive.

Exchange the source files after the scan, including a full swap. Rename an edited file locally while its Drive parent moves, with changed and identical timestamps and sizes. Exercise ambiguous parent edges and a late provider edit under a nested folder. Check the actual owner of each conflict and both versions after restart.

Move an edited child both on its own and through a parent, then exchange its source after scanning. Check a provider edit through successive moves in opposite directions. Before sharing a folder, exercise new provider IDs with absent, identical, differing and wrong-type local copies. Include a displaced incoming member with the same size, time and inode but different bytes. Check the positive cases and restart after each conflict.

Exercise a member with an occupied destination, including a late arrival and a type clash in each direction. Replace the source parent while retaining the original leaf, both before and after the scan. Verify the child's durable conflict, independent progress on restart and a positive swap between two legitimate owners. At 199 and 200 files, include newly listed matching copies in a moving folder. Check both categories against the distinct total, mappings below the limit and absence of dispatch at the limit.

Follow a release chain outside the moving provider folder, both to a free end and to a file or directory collision. Reopen SQLite and verify the owner and path of the unresolved conflict. Check the original and new owners of a reused name in each direction. Mix adoption and a local create at 199 and 200 files. Check the durable observation keys after a verified create and a subsequent scan.

Try to claim a directory before its final cleanup, both by moving a file and by restoring missing bytes. Check the original ID of a renamed conflict after taking its local copy outside the scan. Occupy an intermediate swap name after scanning. Displace a third owner in a release chain and test both a clear and a blocked end. Touch a native shortcut that would need to be removed before its name can be reused.

Delete a renamed child on Drive while moving the parent in either direction and take the conflicting file out of the scan. Verify the decision by ID across restart. Restore a chain of missing files with a free end and introduce an unexpected local file after scanning. Rename a file and its parent after a local timestamp change or an atomic save. Distinguish verified adoption from a single upload.

### Worked example for FS09

1. Seed fake account A with two files named `TMP/Scan.pdf`, with distinct IDs `a1` and `a2` and different bytes. Give account B a third file at the same path with ID `b1`. Record the expected bytes and versions.
2. Run the initial download. Record the local names assigned to `a1` and `a2` from persisted mappings. Confirm the paths are distinct and the contents match the correct IDs. Avoid assuming a particular suffix.
3. Clear the operation recorder. Remove only the local file mapped to `a1`. Switch the visible account to B before the worker consumes the event. Run the worker to completion.
4. Assert exactly one cloud mutation, a trash update for account A and `a1`. Check the original names, bytes and versions of `a2` and `b1`. Any permanent deletion attempt fails the case immediately.
5. Introduce `a3` with the same remote name and new bytes. Restart the worker and replay the last notification twice. Verify that `a2` keeps its path, `a3` has a distinct mapping, `b1` remains unchanged and no file is re-uploaded. Compare both database state and disk contents.

### Trash, exclusions and recovery

| ID | Arrange and act | Required assertions |
| --- | --- | --- |
| TR01 | Remove a synchronized file locally, including a permanent local removal. | Exactly one `files.update` setting `trashed=true` on the mapped account and ID. Verify recovery through restore. No permanent deletion. |
| TR02 | Remove a mapped folder containing files. Separately delete a Drive shortcut. | Trash the folder only, without child deletion calls. A shortcut never deletes its target. |
| TR03 | Test a shared drive with permission granted and then denied. Simulate an ambiguous ID and an already trashed file. | Use shared-drive support where required. No fallback delete. Report denials or ambiguity. No second mutation for an already trashed ID. |
| TR04 | Drop the response after the service accepts a trash request. Restart and retry. Repeat with a restore or a conflicting change before retry. | Reconcile by ID before writing. No duplicate trash operation or loss of the restored version. |
| TR05 | Disconnect storage, lose access, interrupt a scan, lose the mapping database or trigger the mass-removal guard. | No remote removal requests. Pause unsafe work and expose an actionable problem. |
| EX01 | Exclude a nested folder containing synchronized files, an edited export, an untracked file and a pending upload. | Remove only verified synchronized copies locally. Protect unsent work. Leave siblings intact. Zero Drive mutations from cleanup. |
| EX02 | Cancel an exclusion. Then apply it and interrupt cleanup. Restart with delayed filesystem events. | Cancel leaves everything intact. Applied exclusion survives restart. Replayed events cannot trash remote files. |
| EX03 | Reselect with missing, identical and divergent files, unknown checksums and a file versus folder collision. | Download missing remote items, reuse verified matches and preserve uncertain copies. Respect nested exclusions and report conflicts. |
| EX04 | Preserve a local edit during exclusion. Remove its remote copy while excluded. Reselect twice. | Raise a deletion conflict. Do not silently upload a replacement under a new ID. |
| EX05 | Pause, unpin, evict cache, unmount or disconnect an account. | Each operation has its own effect. None may enqueue a remote deletion. |

### Conflicts, documents and resilience

Compare the [file conflict contract](conflict-resolution.md) with the cases below and the observed effects.

| ID | Arrange and act | Required assertions |
| --- | --- | --- |
| CF01 | Edit the same file on both sides. Defer the decision and restart. | Preserve both versions, show the consequences and retain the notification. Other files continue synchronizing. |
| CF02 | Choose to keep both versions. Retry after a simulated timeout. | Preserve the remote version under its name. Create the local revision under one distinct name on both sides. No extra copies. |
| CF03 | Delete locally while the remote copy changes. Repeat with a new remote revision during conflict review. | Avoid automatic trashing or overwrite. Refresh stale choices. Only the affected item waits. |
| GD01 | Open and edit a browser shortcut. Refresh a generated export without a user edit. | Capture the browser request without launching it. Never write the shortcut contents back to a native document. No upload caused by regeneration. |
| GD02 | Choose separate upload during setup, edit a tracked DOCX export and lose the upload response. Restart and retry. | Exactly one independent DOCX appears in the right folder. The original Google document retains its ID, revision and content. |
| GD03 | Select replacement in account settings. Edit a linked export. Repeat for supported spreadsheet and presentation formats. | Update the native document at its existing ID exactly once. No delete-and-recreate. Show conversion consequences before the preference is saved. |
| GD04 | Change the source remotely, revoke write access, simulate unsupported conversion or remove the source. | Preserve the edit. Surface a conflict or error. No silent policy change, new file or overwrite. |
| GD05 | Use opposite policies for A and B. Switch accounts during an upload. Edit an ordinary DOCX, then change the policy without editing. | Keep every operation bound to its original account. Ordinary files remain independent. Changing a setting alone causes zero transfers. |
| RC01 | Simulate a timeout before a write, a timeout after a write, HTTP 429 and a transient 5xx. | Observe bounded backoff and recovery. Reconcile uncertain outcomes before a retry. No duplicate data or tight retry loop. |
| RC02 | Terminate the worker between a successful mutation and local acknowledgement. Reopen the database. | Pending changes reconcile against stable IDs. No dropped work or repeated destructive action. |
| RC03 | Start on an empty database, reopen it and migrate representative older test schemas when available. Inject a migration failure. | Preserve mappings, queue and account isolation. Report migration failure without treating missing state as user deletion. |

### Automated authentication and storage tests

Use a fake authorization service, a fake browser launcher and an isolated keyring or mock portal. No credentials supplied by the developer are needed. Never attempt real sign-in from automation.

| ID | Arrange and act | Required assertions |
| --- | --- | --- |
| AU01 | Start with an empty profile. Try runtime JSON import, invalid input and manual entry using generated synthetic values. | No shipped client or existing session. Clear validation errors. The application never asks for a Google password or creates a plaintext copy of the input. |
| AU02 | Simulate callback success, cancellation, state mismatch, invalid exchange and replay. | Verify state and PKCE handling. Reject invalid or repeated callbacks. No tokens on failure and no change to other accounts. |
| AU03 | Simulate expiration, refresh, revocation and connection loss. | Recover when possible. Otherwise pause that account and request authorization without retry loops or lost edits. |
| AU04 | Save synthetic account data and reopen the same test profile. Then lock or disable the secret store. | Only encrypted persistent credentials under the private home directory. Owner-only modes. No plaintext fallback. No key stored next to the data. A locked store yields an actionable error. |
| AU05 | Add A and B, switch while a request is queued, then disconnect A. | Revoke or clear A's simulated session as applicable, remove only A's stored login data and keep B working. No cloud file deletion. |
| AU06 | Generate distinctive inert markers in memory. Trigger an error and inspect application-controlled storage, logs, reports, traces and diagnostics. | No marker in plaintext outside the controlled input or fake service. Exclude credential storage from sync, even if a parent is selected. Never print matched values. |

### Interface, Stream and build checks

| ID | Arrange and act | Required assertions |
| --- | --- | --- |
| UI01 | With an isolated display, drive the account switcher, add and cancel, pause and resume. Simulate progress and errors. | Correct account, direction, counts, queued work and retry state. Closing a notification does not discard an unresolved conflict. |
| UI02 | Simulate tray availability and absence. Reopen the main window and settings. | Main functions remain accessible. Account selection and stored preferences stay isolated. |
| ST01 | Simulate listing a large directory, opening one file twice, pinning and offline access through the Stream adapter. | No bulk content download during listing. Fetch requested data on demand. Pinned data remains available offline. |
| ST02 | Apply cache pressure, interrupt a pending upload and restart. Simulate unmount and remount. | Keep dirty and pinned data. Retry once safe. No remote deletion due to cache eviction or mount loss. |
| PK01 | Check manifest, application identity, desktop metadata, translation files, workflows and package inputs. Run the credential checks on source and generated configuration. | Reject obsolete identity, embedded Google login data, credential injection or exporting a local profile. No product credentials in any build variant. |
| DC01 | Validate repository documentation, local links, test mappings and referenced commands. | All current paths resolve, the required cases are discovered and no test instruction relies on a real login. |

## Localization tests

**Run LC01 through LC08 in every FULL.** Apply locale-specific floors to earlier edits. Use [the localization rules](localization.md), isolated processes, a private display and simulated services. Exercise the real production loader and catalogs. Create invalid resources and extra languages only in disposable copies. The examples under `docs/` cannot satisfy production coverage. No Google account or local Flatpak build is needed.

| ID | Arrange and act | Required assertions |
| --- | --- | --- |
| LC01 | Parse every production catalog with Fluent. Compare IDs, attributes, references and named arguments against `en-US`. Inject syntax errors, duplicate, extra and missing IDs, broken references and a renamed variable in separate fixtures. | Require complete `en-US` and `pl` plus the retained `es` and `pt-BR`. Reject each bad fixture with file, locale and ID or line. Permit different plural branches and word order. Verify all shipped languages and retain the existing parity test. |
| LC02 | Start fresh processes under `pl_PL.UTF-8`, `pl-PL`, `en-GB`, `es-MX`, `pt-PT`, `C`, an invalid tag and an unsupported test locale. Add an exact regional match. Simulate a missing message, a formatting error and a missing warning in both catalogs. | Match the [selection table](localization.md#selection-and-fallback). Exact tags win. Fall back per message to English while keeping unrelated messages localized. If a necessary warning still fails, show a safe error, disable the action and record zero writes. Fallback never makes LC01 pass for a broken catalog. |
| LC03 | Before sign-in, choose Polish on an English desktop. Apply, restart, add two fake accounts and switch between them. Cancel an edit, restore system selection and change the system locale. Remove a previously selected fixture language. | System default works on first launch. A saved override survives restart across accounts and applies to GUI, CLI and notifications. Cancel preserves it. Automatic mode follows the system again. A missing selected catalog restores automatic mode. No account data changes. |
| LC04 | Format `gui-files-left` for 0, 1, 2, 5, 12, 21, 22 and 112. Render a synthetic name with quotes, non-ASCII characters, ampersands and markup. Substitute DOCX, XLSX and PPTX. Check a fixed date and byte count. | English uses singular only for 1. Polish uses `one` for 1, `few` for 2 and 22, and `many` for all other listed integers. Verify complete rendered strings, not just branch names. Display values literally, without markup execution or unresolved variables. Use expected locale formats. |
| LC05 | Copy the production catalog tree to an isolated build fixture, add a complete new test language, edit a message, then remove the catalog. Rebuild incrementally after each step without editing Rust. Also try duplicate normalized tags and invalid directory names. | Compare the production directory set with the loader and selector. The new language appears once, the changed value is visible and removal leaves no stale entry. Reject invalid or duplicate tags. Never discover documentation samples. |
| LC06 | Exercise first-run OAuth setup, keyring failure, tray and main window, progress, conflict dialogs, folder exclusion, document conversion and CLI output in English and Polish. Use a private GTK display with long strings, keyboard navigation and accessibility inspection. | Verify translated labels, tooltips, names, errors and notifications. Keep warning text and actions readable. Check complete consequences, no obsolete keep-copy prompt and no built-in credentials. Human-readable CLI help follows the locale while flags, codes and structured output stay stable. |
| LC07 | Snapshot two synthetic accounts with duplicate filenames, an unresolved conflict, a pending write and different export policies. Switch languages while sync is paused, restart and compare state. Then replay identical choices under both languages. | Only the language preference may change on selection. Preserve original names, mappings, account IDs, queue, conflict state and policies. No file or Drive operation due to language alone. Replayed actions produce identical outcomes and request traces, including zero remote changes for exclusion and Trash-only deletion. |
| LC08 | Exercise catalog and metadata checks with a hardcoded UI label, a missing localized launcher value and a stale AppStream description. Simulate a production catalog addition, edit, rename and removal, plus a documentation sample edit, on both PR and trusted `dev` events. | Detect broken bindings and generated metadata. Every event requires full regression. Only changes affecting packaging inputs trigger automatic previews after a passing trusted `dev` push. A documentation sample alone cannot trigger a build. No preview on a PR or after failure. |

Use independent expected values for rendered text and effects. Deriving expected output from the formatter under test can hide a regression. Record each parameter and language exercised. Validate the negative fixtures by asserting that the check rejected them. Keep language review of English code, documentation and translation quality in the PR review alongside these executable checks.

## Workflow policy tests

Run every case below in FULL. Changes to workflow rules require FULL. Exercise the actual workflow definitions and packaging selection logic with local fixtures. Stub the GitHub event, job results, version record and signing or publishing actions. Never contact an external service or launch a real release. These checks require no local Flatpak Builder. Follow [workflow selection](github.md#workflow-selection) and [versioning](flatpak.md#versioning).

| ID | Simulated input | Required result |
| --- | --- | --- |
| CI01 | A docs-only edit, a test fix and a PR update, including an untrusted PR that changes the manifest. | Full regression is mandatory in each case. PR jobs run without secrets, privileged packaging or publication. |
| CI02 | Several ordinary pushes to `dev` containing application code or prose. | The full suite runs on each exact commit. No automatic bundle and no preview number consumed. |
| CI03 | A multi-commit push to `dev` changes, removes or renames a manifest, lockfile, FUSE helper or packaging script. Also simulate an unknown diff. | Detect the complete range. Require a passing run for this SHA before one automatic `dev` preview. An uncertain diff triggers a preview after tests. |
| CI04 | A completed feature or manual request. Try channels `dev`, `beta` and `rc` on the correct SHA, then a different ref, mismatched SHA or invalid channel. | Use the matching verified preview where applicable. A fresh dispatch requires full tests and two verified artifacts. Bad inputs are rejected. No public release. |
| CI05 | Missing, stale, failed, cancelled or skipped required check for an otherwise eligible build. Exercise the independent regression and release verdicts. | No delivery, signing or publication. Report the exact failed gate. A missing test run cannot count as success. |
| CI06 | An ordinary merge to `main`, an RC relabeled as stable, an unauthorized request, and the owner's approved `main` SHA and stable version. | Only the last case can proceed in simulation. Require fresh tests, a stable build, both verified outputs, protected signing, signature verification and approval before simulated publication. |
| CI07 | One preview with two architectures, a retry, a second preview and a separate RC. | Both architectures and retries share the build label. The next new preview advances its counter once. RC numbering is independent. Local diagnostics never advance either counter. |
| CI08 | A missing architecture, stale commit, wrong branch, invalid checksum, credential marker or failed clean startup. | Reject the affected output and block delivery of the set. Redact findings. A passing regression run cannot override failed bundle verification. |

## Data protection and recovery

Each numbered group follows the complete source table in order. Apply its fixtures and fault points to every row. Use disposable files and SQLite profiles, injected clocks, capacities, mounts and failures, fake authorization and Drive. Inspect attempted requests, final bytes, identities and journal state after interruption and restart. Never fill the host disk or access a real NAS. For maintenance require zero Drive mutations and queued sync events. During recovery require zero new Drive, synchronized-file or archive mutations. Separate installed Flatpak, real FUSE and CIFS checks.

Keep FS05–FS08, ST01–ST02, EX05, TR05, RC01–RC03 and LC01–LC08 active. Exercise the new requirements alongside these original cases. Preserve the exact historical 58-case inventory for 5b14ea8 and 7560721. Require both the original and new groups on subsequent inventory revisions. See the [map](../scripts/cases.json) for remaining assertions and the verified report for results. Catalog tests alone cannot certify interaction, keyboard defaults or safety behavior.

### VE · [Versioning](versioning.md#minimum-automated-acceptance-tests)

| ID | Arrange and act | Required assertions |
| --- | --- | --- |
| VE01 | Same content, renamed file, repeated event, timestamp-only change | Stable history and no duplicate object. |
| VE02 | A → B → A, identical files under different IDs, identical bytes across accounts | Match the worked example. Restoring one item leaves its sibling untouched. |
| VE03 | Empty file, large file, same size but changed bytes, source modified while reading | Bounded memory. Preserve empty files, detect real changes and never publish a mixed snapshot. |
| VE04 | Matching digest key with deliberately incorrect stored bytes | Stop, preserve staged bytes and report the mismatch. Use a fixture with an incorrect object at the expected path. |
| VE05 | Second writer, different installation, foreign marker or wrong mount at the same path | No archive writes or pruning. Preserve the local queue. |
| VE06 | Remote XDG home, network bind mount, symlink to CIFS or unknown backing store | Refuse unsafe SQLite opens before file creation. No database or sidecar reaches the share. |
| VE07 | CIFS unavailable, process killed, correct share remounted | Queue survives restart. Publish each version once, then release only unneeded local bytes. |
| VE08 | Disconnect after object or manifest publication, failed flush or readback, mismatched manifest | No premature local deletion or duplicate event. Reconcile the original operation ID. |
| VE09 | Local disk full, archive full, permission revoked or Flatpak access lost | Preserve pending versions and last complete user files. Report the affected scope. |
| VE10 | Index lost or damaged, partial scan, interrupted retention, two versions sharing an object | Rebuild locally from verified records. Suspend unsafe cleanup. Keep bytes until the last reference is gone. |
| VE11 | Interval expires without further writes, restart during interval, capture disabled | Honor the per-file policy. Preserve protected content and existing history. |
| VE12 | Three restore commands, changed target, cancellation, concurrent edit and account switch | Correct identity and bytes, no unintended overwrite, cross-account write or duplicate upload. |
| VE13 | Exclusion, cache eviction, account disconnection and pruning | Zero Drive mutations caused by archive maintenance. Preserve pending work and the Trash-only rule. |

### MC · [Mass change protection](mass-change-protection.md#required-verification)

| ID | Arrange and act | Required assertions |
| --- | --- | --- |
| MC01 | All five rule boundaries | Check one below, exactly at and above each limit, at the exact time boundary and just outside it. Crossing any one rule pauses all accounts. |
| MC02 | Settings | Verify defaults, custom counts, windows and delay, invalid input, cancel, reset, persistence and updates during an active pause. |
| MC03 | Delay | A single eligible overwrite remains held before 30 seconds. At expiry revalidate. At zero delay a qualifying batch is still blocked before dispatch. |
| MC04 | Burst and timer race | Simulate the 50-file example. Also deliver the triggering event exactly as a timer expires. The blocked batch causes no new writes. |
| MC05 | Combined rule | Spread 200 distinct additions and moves across folders and accounts within 60 seconds. Confirm a single incident and an accurate unique total. |
| MC06 | Event identity | Repeated saves, duplicate notifications, echoes, changed extensions, atomic replacements and duplicate names across accounts produce correct counts. |
| MC07 | Existing protections | Exercise folder deletion, missing roots, incomplete scans, lost mappings and exclusion. Approval never substitutes for item-level deletion evidence. |
| MC08 | Both directions and all clients | Trigger with incoming changes while outgoing writes are queued. Verify that Mirror, Stream, CLI, D-Bus, the tray and background retries all honor the same pause. |
| MC09 | Unattended operation | No GUI, failed notification, dismissal, restart, clock change and a failed state write cannot silently release work. |
| MC10 | Close application | No worker continues to synchronize. Restart displays the incident before writes. Preserve queued data and reconcile uncertain requests. |
| MC11 | Review and resume | Reject stale or repeated approval. Accept the unchanged batch once. Detect a new burst immediately and preserve independent manual pauses. |
| MC12 | Expected activity | Initial population and an explicit restore do not create false alarms for their verified scope. Concurrent unrelated changes remain protected. |
| MC13 | Versioning and recovery | Exercise disabled versioning, a pending local archive queue and a returning share. No pruning, suspect publication or NAS administration occurs during the pause. |
| MC14 | User interface | Check all shipped locales, pluralization, the exact Polish labels, keyboard behavior, notification privacy and access without a tray. |

#### Mirror clock checks in stage 4.3

FS03 reopens a cross-root folder move in both directions. Check the original uncertain attempt and the absence of derivative conflicts while a descendant has ambiguous parents. After the listing becomes unambiguous verify that the same attempt is confirmed and the matching conflict is closed.

Hide an observed local edit across repeated filtered scans. Verify no wake, a fresh 30-second delay on return and one update without recounting unchanged bytes. With 99 other changes, release a peer only if the hidden edit is unchanged. Check new bytes and a return to the original bytes at 100, preserving size and modification time. Move the file outside the root for one visible survey and restore the same inode and bytes. Check that the observed absence retired the old age.

Start with a saved mapping that has never appeared in the provider title history. Keep its ID absent from the initial listings and its local name unchanged. Check both continued absence and the same item reappearing on Drive. Change and restore the bytes in place. Check the persisted deviation on reopen and the peer write at 99 versus a durable stop at 100. With both coordinates hidden, check retention for the matching drive only and reject an ambiguous item history.

The Mirror peer cases reopen the profile between surveys. They exercise a lost creation receipt, absence and return under a different extension at 29 and 30, four combinations of folder and child mappings at 199 and 200, and a change of ancestor ID at an unchanged projected path. Below the threshold the peer updates the expected Drive ID, saves its mapping and stays idle on the next scan. At the threshold the tests inspect the incident, require no attempted writes and verify that the profile refuses normal startup. They reopen SQLite read-only to compare both accounts’ mappings. An unapplied child extension change must expire independently of a later folder move. Neither a confirmed folder move nor a lost response may mask a subsequent return. After confirmation check for no pending operations on that account, an idle scan, the delayed independent return and the final child mapping. MC05 includes overlapping selection roots in both ID orders. After a weak mapping, check the first verified checksum, a different checksum at the same size and time and a subsequent return. Verify the direction of local changes and the hold on a missing neighbour even when the remaining copies agree. Check 99 and 100 content changes when a bound file returns to its confirmed bytes on either side. Repeat for an unexecuted Google document target change and a local HTML edit. Check title-only changes, confirmation and a later independent return separately. For an uncertain download, change a sibling after the first local survey. Require a durable unresolved conflict and count the second survey before admitting a peer, including a return with the same size and timestamp. Reselection exercises 99 and 100 content changes, a missing checksum and a return to the saved bytes without a size or timestamp change. The two accounts share a simulated provider. These checks identify the peer by its operation, target bytes and SQLite mapping, without testing token isolation.

A filtered source cannot authorize adoption of another file with identical bytes. Repeated scans must preserve the separate identities, the queued attempt and the available copies while still allowing an unrelated download. A reservation alone cannot merge the counts. After reselection a visible Drive rename still counts when a retained local edit has no confirmed inode.

With 49 recent deletions, return a positive Trash observation for the updating file before session creation, after the first chunk and while verifying a lost response. In each case the fiftieth deletion must preempt the second update. Keep the distinction between an unsent request and an uncertain result. Test exact identity, an unrelated ID and missing Trash evidence in the adapter.

Repeat the boundary with a tracked file replaced by a directory, both with and without a simultaneous provider deletion. Check displaced originals, the reverse type conflict and a new scan below the limit. A type conflict preserves the hold. A local shortcut rename can also complete an extension burst after its Drive document has disappeared. Use the confirmed original title including a slash and test a rename without an extension change.

Check a batch with 197 recent additions and two new files in separate parents. A permission read on the second parent reveals a rename affecting its existing child. The combined alarm must prevent even the first ID request. A changed parent ID or a positive Trash response for the planned parent also invalidates the batch and leaves the permission retry budget intact. The transport fixture distinguishes a trashed parent or ancestor from an unrelated ID, an unscoped read and a permission denial.

A new local occupant of an incoming name must contribute independently of the mapped original. Check 198 other additions with an ordinary rename, a regenerated Google shortcut and a nested rename through a moving folder. The total reaches 200 before the first download and both local files retain their bytes.

Check both changes of destination presence at allocation. Neither an exact returning inode nor a late disappearance can change the download mode. A verified timestamp change must allow an independent addition beside a read-only file and retain an outgoing rename deadline. A newly observed name on the Drive parent must invalidate the child plan without charging an upload retry.

A restored file deleted again with 49 others after 31 seconds must complete a fresh burst without an intervening clean scan. A displaced original plus a new occupant at the mapped path must still count as two files. Check the last Drive read before local publication, both pre-session reads before claiming an update, and the return of a touched regular file with an outstanding deletion prompt. Keep the existing late-edit and native shortcut release checks.

The raw suffix check also removes the IDs from the selection for one scan before their return. A separate local exchange keeps bytes identical at each path but edits both originals. Those edits must complete a set of 100 before an independent creation. A local timestamp change alone must allow a verified incoming replacement or removal at its original deadline. An independent provider rename first seen during update preflight must stop that dispatch and allow a fresh plan for both changes.

MC01 and MC06 include 15 occupied pairs exchanged locally and 30 ordinary Drive suffix changes that local slash substitution hides. MC03, MC07, MC08 and FS03 also check a changed destination or new member after an outgoing move claim, a timestamp-only change and an independent Drive edit during the wait. Neither a stale move nor a permanent conflict on unchanged local bytes is an acceptable outcome.

MC01 and MC06 reclassify 99 updates at the inclusive boundary and just outside it, and expand a previously grouped deletion into separate conflicts. MC03, MC04, MC07 and MC08 cover a short download, a nested file disappearing during a folder check, a failed verification listing and a late Trash refusal. A continuing listing outage aborts the batch. A successful new survey after a transient failure preserves the individual failure report. The loopback Google transport checks permitted folder names that change before the request or after a partial response. A changed parent or selected ancestor must prevent the next send.

Moving a parent after 31 seconds cannot renew 29 extension observations on its children. The final Mirror move test edits an ordinary source or nested leaf with the original size and timestamp after SQLite records the claim. The 100th replacement must stop both renames. A short or oversized transfer with changed provider evidence must trigger reassessment before a sibling download. An invalid response with unchanged evidence still fails that file and permits independent work.

MC03 and MC09 reopen a disposable profile for delays of 0, 10, 30, 60 and 90 seconds, with a first observation one nanosecond before a whole second. MC01, MC04 and MC06 check repeated observations, a return to a previous version, changed clock epochs and a fiftieth deletion exactly at and one nanosecond beyond the window across accounts. These checks cover observation and scheduling evidence only.

MC03 and MC08 inspect actual Mirror upload and download attempts and bytes, including independent files and a second edit at 25 seconds. MC04 and MC07 exercise 49 confirmed local deletions followed by the fiftieth at 12 or 30 seconds among 200 files. Check the same incident after reopening, the absence of Trash calls, a restored folder, a single confirmed folder request and a child of a pending move. MC05 and MC12 evaluate 100 new local files per account in both account orders at zero delay. The fixture shares a synthetic provider listing across two independent account roots. These checks do not cover Stream dispatch or approval.

MC01, MC04, MC07 and MC08 also exercise 25 confirmed deletions per account in both account orders after a listing outage. A single-account request still evaluates both selections. A busy peer prevents dispatch. One deleted folder contributes 75 tracked children. MC03, MC06 and MC09 cover a temporary folder swap, a late child, a conflicting edit, stable checksums across a provider timestamp change, a quiet background pass at 90 seconds, and monotonic incident evidence across a one-hour wall clock jump. MC08 checks both a refused HTTP dispatch and an untouched peer verification budget. MC12 exercises Restore for 21 missing copies and a subsequent ordinary pass.

MC05 executes a replacement at 30 seconds, then discovers 199 additions at the inclusive 60-second boundary. The combined alarm must retain the successful receipt and prevent every create. MC09 and MC14 check that all four tray translations preserve both the pending count and warning category without exposing an account or provider detail.

MC03 and MC04 also check an upgrade with 49 pending deletions aged 59 seconds, a new deletion, and an unavailable account across a reboot. A verification listing can supply the fiftieth deletion at the deadline. All 50 local copies must remain. MC06 and MC09 replace a local parent, change bytes while preserving metadata, and add an empty folder or an unrepresentable filename to a moving tree. CF03 checks 21 unchanged missing files and a separate missing child edited in Drive. Restore only the 21 and preserve the child conflict.

MC03 and MC04 cover a partial clock rollback and a clean scan between a legacy observation and the return of the same version. MC04 and MC08 check 30 extension changes at a verification read and 50 missing files on a direct restore. MC12 checks that a deletion question for 21 files never authorizes restoring a 22nd. MC06 and MC07 move a Drive parent outside the selection before a download or a confirmed Trash.

MC07 and MC12 include a missing folder with 75 tracked files and a new Drive child. MC03 and MC09 retain the deadline of an update across a failed lookup and a timestamp change on either side. MC04 and MC08 cover 30 known IDs returning with changed extensions in the final inventory.

MC01, MC04, MC06 and MC08 count held edits including 100 atomic replacements, check the last provider read before an update session and verify an extension alarm during a local move. MC07 retains the direction of local absence and a concurrent Drive edit, then reverses the endpoints. MC03 and MC09 cross a deadline during a two-account pass and check the next wake and the resulting bytes.

MC01, MC04 and MC05 include 199 new files held alongside an edit and an incoming download. MC06 compares simultaneous local and remote renames to the saved extension. MC07 checks thirty children moved out of a missing directory. CF03 checks independent content conflicts in a missing tree and during observation of an account with no prior file mapping.

Boundary controls include a fiftieth disappearance on both sides and a move to a newly discovered parent. Additional checks cover changes to an ancestor while listing Trash members, a changed title during reconciliation, two simultaneous shortcut renames, additions under a pending folder rename and byte edits with restored timestamps under incoming moves.

MC06 and MC07 also check 100 byte edits under outgoing file moves and both directions of folder movement. CF03 checks a local edit with unchanged metadata during a provider edit or deletion, followed by a restart and a return to the original Drive version. MC01 and MC05 check 198 additions plus a reserved creation whose response is lost. A separate two-hundredth file must trigger the combined alarm after reconciliation.

MC03 and MC08 verify an in-place edit with unchanged metadata during a rename and without movement. MC04 includes edits after an uncertain upload and at the final rename guard. FS03 and CF03 follow a conflict through the waiting period and a verified parent move on each side.

MC04 covers a late local refusal on removal, download or rename, and a new edit after a move with a lost response. FS03 also checks a pre-existing conflict, an ordinary in-place edit and an edit made after the last scan in both directions. A missing folder must not cause an unrelated creation receipt to count twice.

MC04 and MC08 include late disappearance and atomic replacement during folder checks before the operation loop. MC06 checks an extension change while a previous update awaits confirmation. FS03 checks both positions of a child conflict in a swap. Neither directory may be left under an intermediate name.

MC04 and MC07 keep the healthy selections of a peer with a missing root in the 25 plus 25 deletion test. A temporary file that blocks a parent move must leave 100 changed siblings visible. MC04 and MC06 include an in-place edit after a timestamp-only change, two late edits under a moving folder and independent new bytes after an uncertain Trash or download. The latter uses a simulated journal interruption.

MC03 and MC07 retain the original age of 49 deletions across a partial scan, while an edit withdrawn in the healthy selection loses its timer. MC04 also checks that a failed second provider listing prevents an early request on the first account. MC03, MC06 and FS03 exercise an edit before upload or parent rename, creation of two prerequisite directories, and a renamed missing folder with 100 children and an interrupted download. Check the original mappings before expiry and the final bytes after reopening.

MC03 and MC08 replan a revised provider rename, a late local edit before a provider move and a timestamp-only refresh. A failed verification listing blocks the next effect. MC04 and MC05 check a late ancestor rename at the combined threshold. MC06 and MC07 keep the original age of 49 missing items when a new name or a changed occupied file forces a conflict. MC09 checks the waiting count when a temporary file prevents a folder move.

#### Durable incident checks in stage 4.2

- ST01 checks both listing paths with the same folder invalidated, a full rebuild and an unrelated folder change. Verify the old bytes, then read the current version. MC04, MC08 and MC09 also exercise the fiftieth deletion during replacement and change the name filter on an open native document. TR04 covers an ambiguous Trash lookup after success, including withdrawal of write access and preservation of the readable handle. ST02 checks the clean stage after the same ID returns.

- MC04, MC08, MC09 and ST01 exercise a running Stream view before the first index build. Change only a native document URL. Order a second process on another account before and after foreground listing and background refresh. Compare generated bytes, node attributes, siblings, persistent aliases and request counts. Probe both locks during assignment and verify the response wait is outside the grant. After a confirmed Trash or restore request, stop before the local replacement and check the original handle, local entries and exact provider mutations. Refuse a staged replacement during the pause and compare both stages, their bytes and the directory. These checks use the mount logic without a kernel mount.

- MC04, MC06, MC08 and MC09 interrupt an actual Mirror download from FakeDrive after one chunk. Trigger a second account in another process within the observation window and after simulated expiry. Check the original plan, one uncertain outcome, the sealed revision, unchanged bytes, inode, queue and mappings, and refusal after reopen. MC09 and MC10 also terminate a child after sealing a read with and without an alarm. Check exclusive restart twice. This simulates process exit only.

- MC04, MC08, MC09 and ST01 put another process at the Stream index publication boundary. Check the original projection and generated HTML for a URL-only change, parent, feed observations, generation and cursor after refusal and reopen. Check both observer locks during an admitted commit and the committed version after a subsequent alarm.

- MC04, MC08, MC09, DB14 and DS13 coordinate two observers with a third process after a Mirror claim. Check the attempted FakeDrive requests, retry, original local bytes, cached version, saved mappings, pending queue and reopened installation. The transport handoff itself is a separate boundary from the journal claim.

- MC05 and MC08 use a second process and controlled observation seconds. At the inclusive boundary a third account's queued work is held without contributing to the trigger. Mirror records 75 members of one stopped folder operation before enqueue and retains a prior creation receipt.
- MC06, MC09, DB14 and DS13 compare complete rows above 1,000 files and 1 MiB, corrupt the seal and data independently, interrupt a disposable worker at six publication boundaries and inject storage failure without filling a device. Process termination does not simulate power loss. These checks do not certify every client or a reviewed restart.

- MC08, MC09, MC10 and DB14 cover a delayed or lost Stream reply, an interrupted dispatch and duplicate delivery. Compare claim identity, attempts and result version with the unchanged queue and alarm. MC08 also exercises a stalled HTTP body on loopback and blocked Stream edits without mounting FUSE.
- MC08, MC09, MC14, DB14 and DS13 combine historical partial evidence, recovery approval, manual pause and a successor installation. A private D-Bus session exercises a live peer while idle. The notification check discards a delivery in the fixture. This does not certify a desktop notification service or a real archive reconnect.

- MC05, MC06, MC08 and MC09 cover a Stream replacement between personal and shared drives before enqueue, on success and after an interrupted Trash request. Inspect both drive roots and the single attempt after restart. A second folder test changes only a native document link and checks two plans, one receipt and one distinct child for that ID.
- MC05, MC06 and FS03 compare both endpoints and revisions of a file downloaded after its parents move or swap. Check removal and regeneration of each native shortcut as one movement. Verify that a newly created Mirror directory is counted once after its Drive receipt and a later Stream rename, and that reuse of its path cannot merge distinct folders.

#### Counting checks in stage 4.1

- FS03, MC01 and MC06 move a shortcut into Sub while its Drive title changes at the same URL and revision. Check the actual HTML, mapping, inode, digest, one move receipt and exact title history after reopening SQLite. Follow a.txt → b.txt → b.enc and d.txt → d.txt (2) → z.txt with 29 other distinct extension changes in the second scan. Age the first literal observation beyond both windows in the private fixture. Require 30 extension identities and only the extension alarm before any effect. With a generated collision number, exactly 29 extensions must proceed. Check a lossy title, a separate revision change and an idle scan.
- FS03 and CF01 preserve local edits with the same size and timestamp before and after the move. RC02 and DB09 interrupt the worker at the provider recheck after rename, reject the prior fingerprint under the new path and reject two saves. Reopen twice with the same uncertain intent, one attempt, unchanged baseline and preserved bytes. Dropping this worker does not simulate loss of power.

- MC01, MC05 and MC06 use a controlled observation instant. Test one below, exactly at and one above every default threshold, both sides of each inclusive window, simultaneous causes and 99 renames plus one extension change. Exercise repeated observations, account and drive separation, moves, duplicate names, atomic saves, Mirror batch rejection and Stream preflight with simulated Drive.
- MC06 also covers the second dot as an extension separator (30 distinct `..txt` to `..enc` renames), literal slashes in provider names, a numbered local projection, swaps, the actual source before local moves, metadata-only edits, the extension limit for 30 native documents with moved, present or missing shortcuts, ordinary HTML files at the rename limit, generated and literal numbers on shortcuts, original and lookalike slashes across present and missing copies, truncated titles with and without download evidence, simultaneous version and extension changes at 30 unchanged local paths (15 present and 15 missing), plain document refresh without movement, unchanged and changed contents when recreating missing files, empty-folder cleanup and confirmed identity changes for new files and retained copies.
- MC07 retains the independent deletion ratio checks and distinguishes account prompts from installation holds. MC09 covers invalid times, old and damaged summaries, expiry after detection and a batch exceeding 1,000 observations. MC14 checks the shared GTK and CLI explanation, private fallback and four catalogs. Use the [case map](../scripts/cases.json) for exact evidence and remaining integration gaps.
- A passing counting check cannot establish complete dispatch, durable incident recovery, installed desktop behavior or approval. Keep those acceptance cases open.

#### Temporary deactivation acceptance

These [approved stage 4.5 requirements](mass-change-protection.md#temporary-deactivation-stage-45) extend existing cases. All subcases below lack executable coverage. Use controlled clocks, process and boot identities, synthetic accounts and a simulated Drive.

| Parent cases | Required future evidence |
| --- | --- |
| MC02, MC03 | Start enabled. Exercise 15 minutes, one hour, until application restart and until computer restart. Reject permanent choices through every interface. Verify early manual reactivation for each option. Zero delay keeps detection active. Consult the owner about delay while off. |
| MC02, MC09 | For each option restart the application and reboot the computer. Check original expiry before, at and after deadlines. Sleep through expiry, wake before expiry, roll back the clock and lose or corrupt the record. Verify safe restoration before the first protected operation, including worker restart. |
| MC08, MC14 | Check consistent state across accounts, processes and clients. Closing GTK alone with active workers preserves the session. Exercise accessible confirmation, safe defaults, Escape, close, silence, interface loss, warning text, tray and trayless GNOME, CLI status and manual reactivation in every locale. |
| MC07, MC11, MC13 | Repeat with an active incident, pending changes and independent holds. Verify every [independent safeguard](mass-change-protection.md#independent-safeguards), attempted requests and unchanged held bytes. No implicit approval, release, permanent deletion or emptying Trash. |

### DB · [Sqlite recovery](sqlite-recovery.md#acceptance-tests)

| ID | Arrange and act | Required assertions |
| --- | --- | --- |
| DB01 | New profile, legacy profile, missing database, empty database and missing marker | Verify fresh setup, addition of an account and confirmed loss separately. Only explicit setup creates fresh isolated state. No accidental initial sync. |
| DB02 | Live WAL and interrupted backup | A completed copy includes committed changes. Partial copies never enter rotation. A previous valid backup survives a failed run. |
| DB03 | Clock, retention and storage | Exercise hourly changes, unchanged hours, daily rotation, pre-migration retention, missed periods, absence of schedule editors, local-only storage and unresolved cases older than 30 days. |
| DB04 | Resource failures | Busy, locked, disk full, denied access, read-only media and I/O errors do not silently restore an older snapshot. |
| DB05 | Physical and logical corruption | Detect malformed databases, incorrect account mappings, broken references and invalid staging. A clean SQLite check alone is insufficient. |
| DB06 | Migration failure | Verify legacy version-zero recognition, transactional rollback, unchanged original records and rejection of newer layouts. |
| DB07 | Latest backup invalid | Skip corrupt, incomplete, foreign and incompatible candidates. Restore the newest usable copy automatically. Report the selection. |
| DB08 | Snapshot predates later changes | Exercise the 100-upload and 30-rename example, duplicate names on two accounts, deleted files, exclusions and pending work. No blind replay. |
| DB09 | Lost response and restart | Reconcile an already accepted upload, rename, Trash or restore by identity. No duplicate or repeated destructive action. |
| DB10 | No valid backup | Preserve every old file and pending byte. Require reconfiguration in new empty roots. Reject reconstruction, old roots and aliases. Verify cancellation, restart and zero remote writes. |
| DB11 | Drive and version indexes | Test incomplete pagination, lost mount, corrupt manifest, duplicate-name assignments and pending uploads. Keep the original index until validation. |
| DB12 | Zero differences | Restore and finish analysis with no differences. Assert that no worker resumes until the user views and approves the report. |
| DB13 | Dismissal, stale approval and headless startup | Close the window, restart the service, try ordinary Resume and change a target during review. Reject stale or implicit approval. |
| DB14 | Independent pauses | Restore a backup predating a mass-change alert. Approve recovery first and then repeat in reverse order. Each remaining pause still blocks sync. |
| DB15 | Crash during recovery | Terminate at each durable phase, including candidate activation and the gap before clearing the pause. Restart into a consistent, recoverable state. |
| DB16 | UI and privacy | Verify progress, report details, keyboard defaults, all shipped locales and redaction. No real credentials or user files. |

### DS · [Storage management](storage-management.md#acceptance-tests)

| ID | Arrange and act | Required assertions |
| --- | --- | --- |
| DS01 | Defaults and upgrades | Preserve explicit old settings, apply missing defaults, reject invalid thresholds and persist changes across restart. |
| DS02 | Shared cache and offline use | Two accounts share 5 GiB. Repeat reads reuse valid ranges. Overflow trims eligible least recently used blocks toward 90%. Offline pins remain readable without a connection. |
| DS03 | Eviction races | Simulate incomplete pin discovery, a pin added during cleanup, active reads, conflicting account IDs and a restart without the full snapshot. Preserve every uncertain entry. |
| DS04 | Warning and recovery boundaries | Exercise one byte below, exactly at and one byte above 2, 3 and 5 GiB. Verify notification suppression, critical pause and automatic resume only when eligible. |
| DS05 | Large replacement | With 9 GiB free, an 8 GiB replacement and a 2 GiB reserve, show at least 1 GiB missing. Recheck with extra capture costs. Preserve the original and concurrent edits. |
| DS06 | Concurrency and isolation | Compete for space across accounts, processes and paths sharing a filesystem. Prevent double allocation. Continue independent work on another volume. Reconcile reservations after a crash. |
| DS07 | Interrupted I/O | Inject another writer consuming space, short writes, failed flushes, quota errors and lost permissions during download, staging, upload acknowledgement and conversion. Preserve unsent bytes and reconcile uncertain remote outcomes before retry. |
| DS08 | Queue pressure | Exercise 5 GiB warning, 20 GiB limit, a single oversized capture, lowering and disabling the limit, duplicate references and a full local disk. Preserve pending content and the reserve. |
| DS09 | Archive reconnect | Simulate unavailable, full, wrong and returning CIFS mounts. Interrupt each publication step. Verify one committed version and no premature local removal. |
| DS10 | Cleanup eligibility | Exercise startup, daily and manual passes, expiration, log rotation, fake suffixes, abandoned downloads, resumable work, hidden cleanup entries and links to sentinel files. Only proven disposable data disappears. |
| DS11 | Crash during cleanup | Terminate between selection and removal, restart and repeat. Recheck changed identities and new pins. No protected bytes disappear and no deletion propagates. |
| DS12 | SQLite pressure | Fail backup, migration and recovery writes. Preserve the last verified backup, original database, sidecars and recovery evidence. Disk exhaustion alone never starts a restore. |
| DS13 | Independent pauses | Restore capacity during a global mass change pause, a manual pause and SQLite recovery. Restart. No blocked operation resumes until its own conditions and required approvals are satisfied. |
| DS14 | Cache move | Test insufficient capacity, overlapping paths, revoked Flatpak access, interrupted migration, an unplugged disk and rollback. Verify offline content, pending writes, authoritative location and unrelated files. |
| DS15 | UI and localization | Verify per-volume and per-account totals, shared data accounting, preview cancellation, changing eligibility, reported savings, recovery actions and English and Polish messages. |

## Phase 3.2.2 acceptance checks

See the [named executable checks](phase-3.2.2-tests.md#executable-evidence). FS08 includes user-defined exact filenames, extensions, Unicode wildcards and an external symlink sentinel with both local and simulated cloud data. The [case map](../scripts/cases.json) keeps separate gaps for installed desktop behavior, mounted Stream, broader recovery faults, history and mass-change protection. A successful regression check on implemented behavior can coexist with blocked release readiness and a red Full regression.

Run [the replacement and filter matrix](phase-3.2.2-tests.md) in every FULL, including agent and documentation candidates. Record each atomic and in-place outcome separately. Cover unchanged content, unsafe replacements, interrupted migration, both filter states, restart, Stream and localized review. Retain R4 and FS04 and all previous negative controls. Update the versioned inventories with actual executed identifiers and unchanged historical assignments. Record open gaps explicitly until executable proof exists.

## Phase 3.2 acceptance checks

Run the [mandatory recovery scenarios](recovery-tests.md) in addition to the earlier requirements. They refine the existing matrix and do not replace any case. Integrate the checks into the regular automated suite. Preserve all assignments and Rust identifiers, including both parents of a merge. Add distinct executed tests to the [case map](../scripts/cases.json) and [Rust inventory](../scripts/rust-baseline.txt). Keep unverified behavior explicit. The historical diagnostic executable is external evidence only.

| Scope | Required observations |
| --- | --- |
| [Recovery outcomes](recovery-tests.md#recovery-outcomes) | R1 through R8. Distinguish technical changes from queued work, verify a returned backup, preserve accounts and prevent duplicate effects. |
| [Journal durability](recovery-tests.md#journal-durability) | J1 through J8. Verify binary compatibility, positions, queued dependencies, process death, low space, migration and independent restrictions. |
| [Desktop and export](recovery-tests.md#desktop-and-export) | U1 through U7. Exercise the service and real GTK actions under isolation. Verify all-item review, explicit approval, privacy, localization and limited startup. |

Check new document links and matching role instructions in DC01. Keep every automation offline. Report actual installed tests separately when authorized. Never infer a live desktop result from a synthetic test. A documented gap alone cannot justify suppressing a failed assertion.

## Phase 3.1 acceptance checks

Extend the existing cases below with executable tests. The checks are additive. Preserve every earlier case and test association, including coverage of the old reconstruction entry point. Convert the obsolete success expectation into proof that the old entry cannot bypass safe reconfiguration. Preserve its original protections and add independent tests for the replacement path. Never mark a case complete because the specification changed.

Use a disposable home, actual small files, synthetic Drive and account records, test databases, a controllable clock, fake notification and tray backends, and an isolated display and session bus. Count attempted mutations and read-only checks separately. Record expected and observed owner, item, revision, request count, held bytes, foreground requests and pause reasons.

| Existing cases | Exercise | Required result |
| --- | --- | --- |
| DB01, DB07, DB10 | Start fresh, add an account, upgrade a legacy installation, deny access, lose a mount, remove the database, reject the newest copy and then exhaust all copies. | Only confirmed total loss after complete inspection offers reconfiguration. Prefer an older verified copy. No accidental initial sync. |
| DB10, FS08, TR05 | Two accounts, nonempty destination, old but empty root, parent, child, symlink, bind alias, unavailable storage, directory replaced after validation, interrupted setup and restart. | Reject dangerous roots. Preserve old trees, conflicts, archive and staging. No remote writes. Successful setup uses distinct verified empty roots and explicit consent. |
| DB02 to DB06, DB15, RC03 | Kill a real disposable worker during publication, migration, activation and rollback. Inject storage faults and remove individual rows while other rows remain. | Keep the last verified copy and consistent generation. No inferred deletion. Explain any condition for which detection cannot be proven. |
| DB03, DS12 | Change state, wait without changes, simulate sleep and clock jumps, overlap copies, fail verification, restore and migrate. | Keep two technical, six hourly, seven daily and up to three pre-migration copies for up to 30 days after successful migration, subject to protected dependencies. Preserve legacy manual and unresolved copies. No missed-hour burst, schedule editor or premature retirement. |
| DB08, DB09, DB12 to DB16, CF01, CF02 | Review 100 uploads and 30 renames, two accounts with duplicate names, one-sided losses, competing edits, incompatible bulk choices, restart and changed inputs. | One review window. Preserve bytes, choices and blockers. Reject stale or implicit approval. Explicit approval even at zero differences. No effect during analysis. Recheck after activation. |
| DB11, ST01, ST02, RC02 | Damage only the Stream projection, interrupt rebuild and deliver a delayed create receipt after a newer remove. | Keep authoritative identity, pins and staged edits. Reject stale effects and incomplete generations. No account reset. |
| RC01, RC02, FS05, DB09 | Fail the first attempt. Exercise 5, 15 and 30 second delays, a longer provider deadline, response loss after acceptance, restarted workers, permanent errors and concurrent manual retries. | At most three automatic rounds. No early claims or duplicate writes. Verification only while uncertain. Exactly one recorded success for a confirmed transfer. A blocked claim does not consume an attempt. |
| UI01, UI02, RC01 | Fail 200 files in one burst. Repeat with a single issue, a second account, a similarly named file, no active window, a resolved item and a removed account. | One current summary per group, no focus steal. Correct click destination or safe stale state. No action on a different file. Retry only on explicit request after verification. |
| UI01, UI02, LC06 | Simulate reminders, quiet mode, dismissal, sleep, restart, viewing a group, new problems and final resolution. | Automatic reminders at elapsed minutes 5, 30, 60 and 300. Test every fixed option and first only. No backlog burst. Viewing stops reminders. A dismissed notification cannot clear the problem. |
| UI02, MC09, MC14, LC06, LC07 | Exercise every warning with sync active or paused, restart, no tray, missing notification service and language changes. | Preserve severity until resolved. No lost access to Problems or incident controls. No approval on click. Verify accessible labels, keyboard navigation, privacy, plurals and all four catalogs. |

Test real installed desktop delivery separately under [the Flatpak plan](flatpak.md#desktop-notification-checks). Report untested environments and dependent features explicitly. Simulations do not establish installed behavior.

## Additional checks for built packages

Keep `PK01`, `LC01` through `LC08` and all workflow policy cases mandatory even when no package is due. Apply this additional section whenever an actual bundle exists. For every preview, beta, RC and stable bundle, run the [Flatpak checks](flatpak.md#credential-checks-before-distribution) against the actual exported contents before publishing or sharing it. Check the commit, architecture, digest, manifest, executable, resources and build report. Verify launch from an empty disposable profile and run the [installed language checks](flatpak.md#language-checks-for-installed-bundles) on both architectures. A credential finding or an unverified package blocks distribution. Inspect any local diagnostic output in isolation and keep it private.

Run a real mount test with a fake Drive on an isolated FUSE-capable system using a test harness separate from the distributable binary. Record mounting, read on demand, pinning and clean unmount separately. If the device or session is unavailable, mark the hardware check pending and state why. Mandatory simulated Stream tests run in every FULL and on all affected paths.

## Developer-only manual Google sign-in

Only a human developer performs this check, outside CI, Codex and Antigravity. Use the actual build, a fresh OS test profile and a dedicated account. Do not select any personal sync folders.

1. Check that the application starts without an account or embedded OAuth configuration. Enter the desktop client details locally or choose the local JSON file. Do not send this file to Codex or CI.
2. Start sign-in in the system browser. Cancel once and verify that no session is created. Repeat and grant consent manually. Check the account shown in the application.
3. Restart the application and verify that the protected session is usable. Check behavior with a locked keyring. Unlock it and retry. Disconnect the account and confirm that the local session is removed.
4. Record only the build ID, platform, date, result and a sanitized description of any issue. Do not include an email address, callback URL, token, credential file or screenshot containing secrets.

Until the developer reports a result for the specified build, record **MANUAL — PENDING**. It is separate from the automated verdict. A successful simulation is never proof of live sign-in.

## Failure handling and evidence

- **PASS** requires the full automated suite on the exact current tree, every required case executed, zero failures and no forbidden calls. The runner must exit successfully only in this state.
- **FAIL** means a regression, failed assertion, forbidden operation, credential leak or other failed required check. Stop any unsafe action, preserve sanitized evidence, reproduce the smallest case, add a regression test for the defect and fix it. Use [repair iterations](test-selection.md#repair-iterations) for each correction. Require FULL to resolve a failed FULL and for acceptance. A successful retry alone does not explain an intermittent failure.
- **BLOCKED** means the suite is incomplete, a required fixture or tool is missing, a required case was skipped or the tested tree has changed. Report what is missing and resolve the blocker. Never replace a missing simulation with a real account.
- Only a current automated **PASS** permits the owner-authorized primary Codex coordinator to mark the change tested and merge a passing PR into `dev`. Never weaken a test to make the build pass. The owner alone decides promotion to `main`. Keep package, hardware and human checks visible as separate results.

Use the following fields in the PR and completion report. Keep generated output outside tracked application files so that writing a report does not change the tested source tree.

| Report field | Record |
| --- | --- |
| Input | Branch, SHA, working-tree digest, operating system, architecture and toolchain |
| Execution | Exact command, start time, duration, seed and CI run URL when available |
| Automation | Report both verdicts, the local code, reason and required aggregate result. Include actual counts for passed, failed, ignored, skipped and missing cases. Identify the first failing case and expected versus observed behavior. |
| Localization | Tested locales, coverage of `LC01` through `LC08`, failing IDs or variants, fallback behavior and installed language checks for each actual bundle. |
| Safety | Count of unexpected external requests, permanent deletion attempts, cross-account mutations and plaintext credential findings |
| Package and FUSE | If no package was due, record `NOT REQUESTED` for the package only. Otherwise record channel, label, SHA, both artifacts, checksums, verification and the FUSE result or pending reason. A required package that failed or is missing blocks delivery. |
| Manual Google login | PENDING, or the developer's sanitized result tied to this build |
| Correction | Cause, fix, added regression case and the final full-suite result |

[Cargo test reference](https://doc.rust-lang.org/cargo/commands/cargo-test.html) · [Project rules](../AGENTS.md) · [CI workflow](github.md) · [Release requirements](requirements.md)

## Authentication evidence

The [case map](../scripts/cases.json) binds the following layers to AU01–AU06. All run offline. Require the exact test names in the executed list.

- Exercise empty profiles, JSON and manual validation, unchanged input and invalid data. [CLI probes](../scripts/locale_tests.py) use English and Polish, a pseudoterminal and an unavailable bus. Check echo flags, both output streams and every generated profile file for runtime markers.
- Drive the actual loopback listener from a synthetic browser. Recompute the PKCE challenge from the exchange form on an ephemeral fake token server. Check cancellation, malformed responses, state mismatch, ambiguous fields and replay.
- Force expiry, rejection, simulated network loss, recovery, a warm-cache lock and disconnection during refresh. Lock and reopen the same grant after revocation or a network failure. Check the original pause, unchanged refresh count, another account and a new authorization. Repeat HTTP rejection with one-second and 60-second grants, including observation after the refresh deadline and a transient outage between rejections. Exercise a late rejection after another token was issued, duplicate replies from one token, late success after revocation, rotation within a session including a post-rename durability warning, isolation of a new grant and quota requests from mounts retaining an older email. Exercise an occupied account lock, a locked keyring and a failed listener with separate localized guidance in every catalog. Check identity mismatch, local metadata compensation, stale generation and rotation. Exercise the encrypted file with a mock key source and a private D-Bus Secret portal. Reject denied responses even with bytes on the socket.
- Reopen temporary state and compare both accounts' bytes, mappings, pins, queued ownership and outbound requests. Reject private roots and symlink aliases. Also test an interrupted and an unchanged prefill, a mounted Mirror tree, post-rename sync failure, competing settings changes, late Stream index rebuilds, change feeds, selection, pin, unpin and quota responses after disconnect or relink, concurrent cache handles under pressure, an unpin and repin while two accounts are being enumerated, incomplete and repeated listing pages, preserved nested pins, rejected parent traversal and non-UTF-8 pin or unpin paths for two accounts before token access, stale browser and verified sign-ins after disconnect or relink, interrupted disconnect after credential removal with an index error and a successful retry, an active-session durability warning, nested mount rejection before directory creation and a paused host on a private bus. Exercise disconnect during Mirror apply, stale mode and disconnect confirmations after same-identity relink, delayed responses after a mode switch and rejection of legacy exclusion actions in the draft. Simulated account selection covers worker identity. GTK switching, full UI accessibility and real desktop services have separate acceptance criteria.

## FUSE diagnostics

The owner separately reported a successful read-only bindfs mount, read and unmount in Ubuntu 26.04 LXD as root. The following diagnostic used the same baseline `tests::mounts_reads_and_unmounts` executable from `dcb9766` in each cell. The adapter source was unchanged. Each run used a clean environment and temporary home, isolated networking and disposable mount locations. No test mounts remained.

| Environment | FUSERMOUNT_PATH unset | Explicit /usr/bin/fusermount3 |
| --- | --- | --- |
| Codex command sandbox | Missing /dev/fuse | Descriptor rejected |
| Bubblewrap diagnostic with /dev/fuse | Native mount denied, helper fallback failed | Descriptor rejected |
| LXD with private mount and network namespaces | Mount, list, read hello.txt and unmount passed | Descriptor rejected |

The same six checks on `365d6fe` used the test executable with SHA-256 `2b469e77f5ae34d50532bf7e6ba1fe7f760412b57d0bcc4fcee76538fa66e3d7`. Results matched the baseline. The explicit helper rejected descriptor 10 and Bubblewrap fallback rejected descriptor 9. There were no residual test mounts. The direct helper test had no matching audit event available for attribution.

The normal regression sandbox has a private /dev. The additional diagnostic left that runner unchanged. The native branch uses fuser. The explicit branch calls [the helper adapter](../crates/adapter-fuse/src/fusermount.rs). A Bubblewrap trace showed a socket pair and a failed descriptor lookup after helper exec, followed by EOF instead of a returned descriptor. A separate socket-forwarding control without application code also reproduced rejection by the helper. Native mounting works in LXD. The helper failure extends beyond Bubblewrap. Its exact system policy or helper cause remains unconfirmed. Verify the actual Flatpak wrapper, both architectures, Fedora Atomic, offline pins and retry separately. Do not relax confinement to obtain a pass.

## Phase 3 adapter evidence

Use disposable private profiles to exercise the two schema versions, refused layouts, WAL snapshots, duplicate names after index loss and isolated candidate recovery. Compare the original bytes, selected snapshot and persistent pauses. The zero-difference fixture supplies synthetic inventory directly. It does not certify collection by a running GUI or daemon. Keep the remaining assertions in the [case map](../scripts/cases.json).

The file_operations lost-response fixture mutates simulated Drive, drops the response and recreates the worker. Check one request, retained mappings until positive Trash evidence, and a held ambiguous create. The SQLite journal fixture exercises backoff, stale and cross-account acknowledgements, partial transaction rollback, cursor gating and persistent conflict evidence. These tests cover parts of RC01, RC02 and DB09. A child process is killed at backup publication, migration, commit, Stream repair, activation and rollback boundaries. A separate two-account journal fixture holds 100 pending uploads and 30 moves. The Mirror fixture uses real temporary files, a simulated remote inventory, 100 new remote items and 30 renames. Full crash coverage of every persistence boundary and installed client reconfiguration remain pending.

Exercise interrupted legacy migration and live state-file replacement on private synthetic directories. Inject an unreviewed WAL between candidate comparison and approval. The candidate must remain isolated with the original evidence intact.

Bubblewrap supplies isolated tmpfs homes. First build the ordinary clients and verify that the CLI refuses volatile application data without creating SQLite. An additional mandatory debug build enables isolated-fixtures for the startup and authentication probes. The exception only admits disposable paths in a network namespace with no external interfaces. It is absent from ordinary and release binaries. Test explicit first setup once, reject repeated initialization, verify automatic capture, reject public manual backup creation and keep both existing locale and authentication checks. The D-Bus pause probe creates its own isolated profile. Child test output cannot be accepted as workspace results.

Test all five default limits and inclusive boundaries, duplicate identities and a cross-account trigger after restart. Observe the persistent denial of cursor writes. The activation interruption case must preserve damaged bytes and reject the previous review. Incident review and full timing behavior remain unverified.

Run the Mirror recovery survey with real isolated settings and filesystem, a verified SQLite snapshot and a simulated account. Alter local bytes after the report is viewed. Assert stale approval fails, reanalysis shows differences, no Drive writes occur and the profile stays blocked.

Stop on both sides of the SQLite commit marker update and both sides of the recovery installation update. Check that rollback restores the original generation floor, requires a new review and leaves other pauses independent.

For lost regular-file update and move responses require the same final ID, bytes and destination after reopening. Count exactly one mutation. Unknown creates remain unresolved. Restore ambiguity and changed remote permissions still require additional coverage.

Inject a provider edit after planning and before the final metadata check. Both update and Trash must preserve the newer provider revision. A Stream reader reporting a different fingerprint must leave one uncertain operation and its stage key. Run activation rollback before and after the installation marker changes.

Inject a changed, absent or unreadable grandchild during the final folder check. Retain every mapping and send no Trash. Change a cached Stream item's parent or content before unlink. Exercise a 100-file timestamp-only pass, reject mode changes and deselection during an uncertain operation and verify manual pause through restart and recovery. A lost database with a provisional commit cannot yield a clean report.

Simulate nine days of verified rotation, unchanged hours and a protected legacy manual copy. Detach all backup classes, lose a newer generation and request diagnosis. Distinguish unreachable backup storage from confirmed loss. Require no automatic replacement, no reconstruction and an explicit choice of fresh locations after total loss.

Survey and explicitly approve an unchanged multi-file Mirror inventory with eight identical names. Preserve each ID and assigned local name, then verify an idle pass. With two live clients, inject an unexpected index during maintenance. Require denial across clients until exclusive revalidation.

The phase 3 synthetic checks include same-device mount mismatches, maintenance lock contention, missing descendants, atomic subtree acknowledgement after restart, hidden or late Stream children, stale rename sources and detached staging. A local storage refusal does not establish settings upgrade coverage. DS01 covers legacy cache defaults, an explicit value, a negative value and restart. Additional storage thresholds remain open.

For DS07, simulate a two-byte prefix followed by an error and a failed resize flush over a pending edit. Check that close, background upload, cleanup and recovery never publish the uncertain bytes. Reopen an actual private staging directory with an interrupted edit and verify that the bytes remain available for diagnosis.

Refresh a listing during rename, replacing a destination with a same-name ID. Move a temporary save target before retargeting and before replay after an unsuccessful upload. Preserve both originals and any unsent bytes. Render recovery messages and both zero and nonzero reports with synthetic values and verify the literal CLI approval token in every catalog.

Reopen unresolved tracked and untracked conflicts after a remote edit reverts or disappears. Check the original ID, renamed local file, parent Trash, deselection and independent sibling and account. A fresh worker must report the conflict again without publishing an unresolved version.

After an unconfirmed local deletion, choose restoration and verify the downloaded digest. Back up that generation and lose the database. A new review must show no stale deletion prompt and still require explicit approval.

During a successful simulated Mirror move, change local bytes or change the remote content. Assert that the response does not authorize either new baseline. Lose a Stream create reply and reopen with a same-name child. Reject unlink. Before a legacy upgrade, withhold the index in turn with Stream enabled, staging present and a detached sidecar. Verify that no replacement index or installation marker appears.

Repeat deletion prompt recovery with a nested folder, including denied Trash permission. Recreating the matching directory and restoring its child must leave zero obsolete prompts without authorizing automatic resume.

Repeat with an outstanding deletion prompt for a child followed by a confirmed parent Trash. A single provider request must retire the matching child prompt in the same transaction without clearing other conflicts.

With a retry deadline in the future, repeat the capacity deferral and dispatch requests after restart. Neither can consume an attempt or change the deadline. Advance eligibility before allowing a single new dispatch.

Recreate a missing Mirror folder after a provider rename, with and without a previous deletion prompt. Reopen, update an independent sibling and recover from a current backup. Require the original IDs at the new location and no stale prompt or uncertain operation.

Verify exclusive directory creation at a renamed destination with an unrelated occupant. A changed child can cause a warning after a directory was already recreated. Keep the warning in the pass report without reopening the obsolete prompt. After an uncertain Stream update or Trash, a sibling ID remains usable and a named destination stays reserved.

Remove all records while retaining a valid database, generation and profile. Refuse further commits and backup publication. Require isolated recovery on reopen, including across a provisional commit. Trigger a real counter threshold in the simulator before loss and verify recovery approval preserves the incident and observations. Reverse approval order still requires the incident review workflow.

For Stream replacement, interrupt a previous operation on either ID or the named destination and reopen. Assert zero provider mutations on refusal. Lose the response after Trash and verify that both IDs and the destination stay reserved across restart while a sibling remains available. When only a Mirror child is missing, rename its existing parent and restore the child. Repeat in both directions, returning to a path with an earlier decision. Run Ask before the rename, after the rename and at both points before explicitly restoring the child. Compare a current backup and require zero obsolete prompts.

Verify that unrecorded additions, invalid cursor records, missing occupancy evidence and mixed gains and losses stop processing without selecting an earlier snapshot. Check the original database digest and absence of automatic recovery for each of these ambiguous cases.

Interrupt a move after the dispatch claim. On exclusive reopen require the old mapping and unresolved prompt to agree. Only a verified acknowledgement may carry both to the new path and revision.

Verify that whitespace normalization cannot turn a typeless column with a different name into a known column. Reject unexpected triggers even if they share a table name. Require unchanged bytes and version without installation or recovery writes. Retain the prior ALTER TABLE upgrade path with cursor, digest and default inode across reopen.

For an ordinary Stream move, simulate a changed digest at the same size, an extra parent, another ID, a changed kind and an unexpected name. Reject an ambiguous source before any request. After a divergent response verify the same index, one provider mutation, an uncertain operation across restart and no replay.

Lose a Mirror move or update response. Supply another raw provider name with the same local projection or an additional parent. Require the previous mapping and one request through repeated restarts. Confirm only after the actual remote coordinate matches again. Return an unexpected ID, name or additional parent on a create or update. Keep local bytes and unrelated mappings. A create without positive identity must remain held.

For a file without a digest, a native document and a folder, change only the returned modification time. Ordinary Stream moves and replacements must retain the uncertain outcome across restart.

Change user_version or add an unexpected index to either live database with two clients open. Before maintenance, require both to stop dispatch, state and index writes and unsafe backup publication. Confirm the retired public backup command is unavailable. Verify unchanged generations, cursor and mappings without automatic recovery. Separately inject an invalid record with unchanged occupancy and check the maintenance interlock through exclusive revalidation.

Make both simulated listings and fresh lookups omit the checksum and modification time. Change five bytes to five different bytes. Require zero mutations for confirmed Mirror Trash, nested child deletion, Stream unlink, desktop folder Trash and staged edits across restart. Repeat with an empty checksum. Confirm retention of pending bytes and the original mappings. Include a timestamped positive control and an unchanged time with a different size.

Move a child into an apparently empty folder immediately after the first unfiltered empty response without changing the folder metadata. Exercise rmdir and a folder replacement. Require zero provider mutations, retained source, destination and child, and no automatic retry after restart.

Use a stale Trash selection, the wrong account, duplicate IDs, changed revision or changed Trash date. Require no provider mutation. Exercise a unique undated entry with a known revision. Lose or alter the restore response, reopen SQLite and require the exact original evidence and one request. For indexed folder Trash count exactly two provider preflight listings and zero additional folder reads while restoring and browsing.

Restart before an earlier ID with the same name arrives, including a pin before the first mount. Verify plain and numbered assignments, stale writer refusal, v0 ambiguity rollback and projection loss. Read and protect a pre-upgrade timestamp-only pin while clearing the cache, then require fresh bytes for an edit. Return duplicate and contradictory entries after a lost Trash response. Preserve the mapping and request count until exactly one current entry qualifies.

Hold an older projection across pinning, fail the live listing and then add a duplicate. Verify the pinned name after restart and retire the old path only after a fresh move check. Test a listing refresh during edit open, same-length wrong cached bytes and two competing opens. Rebuild with conflicting duplicate IDs and invalid parent links. Verify rollback of roots, cursor and metadata. Reject contradictory explicit Trash flags before filtering children.

Keep a mount alive across an offline pin that assigns a reused path to a different ID. Return the previous owner with an earlier ID and verify both online and offline that the remembered display name cannot displace the newer pin.

Pause through the private bus while another handle holds the authority lock. Assert that other clients and a reopened profile remain stopped until explicit Resume. Reopen with nested conflicts, uncertain uploads and pending edits before moving a Stream folder to desktop Trash. Require zero provider mutations for protected descendants and permit an independent sibling. Lose the folder response and check that descendants remain reserved.

Hide a pinned ID without changing its parent. Browse and pin a same-name sibling across restarts. The hidden ID cannot be selected, its name remains reserved and access restoration returns that path to its original owner.

Let a shared manual reader outlast the old timeout and verify the requesting client stops immediately. Check a second client after publication. Inject a short download with missing and empty provider checksums. Retain the last complete file and mapping. Race unlink and desktop Trash with writing a clean stage, then race a pending truncation with successful Trash.

At the final Mirror publication boundary after temporary-file verification, request Pause from a second client or change the destination bytes in place and restore its mtime. Require both replacements to fail and keep the last local bytes.

Hide a mapped Mirror ID while a lower-ID duplicate appears. Repeat after reopening with the local copy present and absent. Keep the mapping and previous bytes, send no request to modify Drive and restore the original path after access returns.

Repeat an ancestor listing through a nested Mirror selection and omit a sibling on the second read. Require failure before planning, with bytes and mapping intact. For ordinary Google item metadata and upload receipt decoding, exercise true, false and absent Trash flags on synthetic records with identical metadata. Only an explicit false flag and matching ID may count as active evidence. Verify uncertain receipt handling and retained stages separately.

Between the Mirror planning check and upload session startup, change only the remote digest and content while retaining ID, size, parent, name and timestamp. Assert no update request, no mapping change, a pending journal entry and both copies intact.

Recreate identical local bytes on a fresh inode after a deletion prompt. Compare again after backup and loss of state. Repeat with explicit restore of an item lacking a provider checksum. Require prompt retirement without inventing a checksum or approving unverifiable inventory. Test invalid feed positions, inconsistent item IDs, missing payloads and blank cursor writes. Reopen with the previous cursor intact.

Move a file and a populated folder out of a selected tree and back after Ask, preserving inode and timestamps. Require zero transfers, unchanged mappings, no obsolete prompt and an exact comparison after backup and loss of state.

Give the synthetic account a My Drive ID different from the root alias. Select root, verify that only the canonical ID was saved and require zero provider mutations.

Return the same inode with changed bytes, matching length and restored mtime after Ask. Repeat for a child inside a returned folder. Require a durable conflict on that ID across two workers, both copies intact, rejection of direct cursor advancement and one successful independent sibling edit.

After Ask, omit a file, folder or descendant from the provider listing. Repeat across restart with and without a same-inode local return. Require visible conflicts, stable mappings and local bytes, no mutations or cursor advancement and fresh verification when the original IDs reappear.

Return the same Stream item twice with conflicting parents on two recovery surveys. Both must fail before comparison. Omit a required ancestor and verify that the saved alias still blocks approval. A complete unambiguous survey must permit review without activating the profile.

Return an existing file or folder ID for a new Stream operation. Also test a known identical item, a durable alias, a contradictory concurrent feed event and a matching new event before the receipt. Reopen the profile and check the pending stage, original projected identity and mutation count. Reject folder cycles and nonfolder parents on both rebuild and incremental apply without replacing the prior cursor or listing.

Publish the matching Stream alias between the first feed event and the creation receipt. Confirm only a new assignment with the exact parent and name. Repeat with a different concurrent alias and a matching pre-existing alias. Retain both uncertain outcomes and stages across restart.

Publish a child referencing the proposed new ID as its parent before a file receipt. After projection loss reuse an exact ID from a prior folder operation, then test a distinct ID sharing the same prefix. Require exact identity comparisons and retention of uncertain work.

Repeat Mirror recovery with a selected folder also parented by its child, a multiparent leaf and a root reporting a parent. Reject each contradictory survey. Change only the declared length with unchanged digest during comparison and again between review and activation. Retain the recovery pause. EX03 also checks canonical root selection, deselection and reselection.

FS06 also reports a length one byte below or above the actual ordinary file size, with a matching provider checksum. Require a failed download without publication, successful independent work and exactly one download after correcting the length.

### Phase 3.1 follow-up evidence

The Stream migration fixture verifies version 1 before opening, then version 2, the original cursor, durable names and subsequent feed progress. An unrelated poll and another item’s removal allow a delayed creation receipt. Removal of the same item prevents resurrection. Mirror tests rename a file after a lost response and inspect the single send and three verification rounds. An interrupted worker can also relinquish a sending claim without a process restart. The journal clock covers throttling before dispatch and during verification. The first update lookup returns a simulated 120-second delay in both workers and while preparing an approved local replacement. The latter preserves both versions until the delay expires. The loopback Trash test revokes the grant at the initial GET and rejects a second connection. A separate account fixture checks that a mount warning survives a restart and clears independently.

The restored-file fixture changes only the modification time twice. The first approval expires and a new verified review updates the baseline without an upload. The notification ledger fixture resolves a private target without reading it, rejects an unverified acknowledgment and invalidates the target after a file or revision change. The fake credential store checks local access after account removal. These tests do not exercise installed portal prompts, actual provider throttling or client delivery on Wayland.

## Phase 3.2 automated evidence

The R4 extension covers a missing or damaged closed database with each of Use local, Use Drive and Keep both. Interrupt the actual Mirror worker after a durable enqueue. Verify zero claims before approval and no synchronized data changes during analysis. After approval, count Drive mutations by pass. Expect one update then zero for local, zero then zero for Drive, and zero, one separate create, then zero for both. Check original IDs, private copies, final mappings and bytes on both sides. Retain the unchanged-content and uncertain-dispatch cases. The external probe stops at activation.

The [scenario inventory](recovery-tests.md#automated-coverage) maps the 23 detailed checks into the existing matrix. Each executable Rust identifier is retained with the earlier inventory. The partial checks for history retirement exercise only the journal portion of cleanup. Other cleanup, installed desktop and packaging checks retain their own gaps. A passed scenario test covers its assertions only.


### Grouped journal and automatic point checks

The [group tests](../crates/adapter-sqlite/src/segments/group.rs) cover two processes, a changed interior, abrupt append interruptions, mixed history, marker rollback and a snapshot at transaction 255 followed by rotation and replay. [Point tests](../crates/adapter-sqlite/src/segments/points.rs) exercise independent thresholds, the archive deadline and clock discontinuities. The [backup tests](../crates/adapter-sqlite/src/backup.rs) cover original manual recovery, two valid points before a failed third and migration age. The existing startup and recovery probes reject the retired command and use verified automatic snapshots. The local test-only legacy fixture feature is absent from ordinary package builds. The [acceptance matrix](phase-3.2.3-tests.md) additionally requires variants beyond these checks.

### Phase 3.2.3 executable evidence

Apply the [mandatory test procedure](#run-after-every-change) after every change.
The [phase matrix](phase-3.2.3-tests.md) defines acceptance independently
of these executable checks. The case map records actual assignments.

| Fixture | What it exercises |
| --- | --- |
| SQLite segment group tests | Mixed format, interrupted append, prefix cut, two processes, rotation and a generated 65,537 transaction image replay |
| SQLite points, backup and protection tests | Capture thresholds, missed ticks, damaged archive, migration age, historical manual images and pressure accounting |
| Google transport tests | Local HTTP generation responses, quota reasons, provider delays and acknowledged offsets |
| File operations Q01, UP04 and UP09 | Ready Mirror queue, lost create receipt, reopened queue and older image activation after approval |

The large reader fixture generates valid frame pairs. It does not time
65,537 durable publishes. Process termination checks do not simulate
physical power failure. Offline checks cannot establish live quota limits.

### Additional 3.2.3 evidence

The executable inventory includes the two-client coverage hold, cold
archive damage, the v2 header fixture, a delayed manual manifest,
post-dispatch folder throttling, a failed Stream feed publication, a
surviving confirmed stage, repeated unusable IDs and all three outcomes
after a same-ID conflict. The upload transport tests interrupt the first
local PUT and check the status request, acknowledged prefix, remaining
bytes, checksum and source guard on the same session. Only the private
transport loop is exercised on loopback. The public upload path still
requires an approved HTTPS session and an active journal claim.

The release case map is independent of the phase acceptance subcases.
Report the executed subset and limitations for each subcase separately.

The 65,537-pair fixture also loses its current technical point and live
database, activates from a later verified copy, checks the pinned manual
copy and commits a new cursor. Additional tests cover interrupted copy
retirement, recovery space shared between profiles, automatic resumption
with an independent manual hold, a quiet Mirror folder deadline and
repeated parent denial. The Drive tests move a parent outside the selected
folder while obtaining IDs and while reading the PATCH base. Stream cases
reopen both unbound and bound folder queues and change a ready index
during a receipt check. All provider mutations in these tests are simulated.

### Cross-client recovery and upload verification

- The mixed rollback test holds a live format 1 lease before exclusive
  upgrade, then loses SQLite after a format 2 dispatch. A separate v1
  fixture replays an unassigned operation without granting another ID.
  The audit tests change coverage under continuous writer contention.
- The first-sync probe advances the policy counters and observes the
  technical point before opening the upload. The retention checks compare
  the logical total with the files identified by device and inode.
- A session hook reads the published SQLite claim and independent chain
  before the first simulated POST. The HTTP probe inspects the actual
  resumable opening body, then returns an object lookup failure. The
  interrupted transfer tests separately exercise the session protocol.
- Receipt tests cover an edited local source, changed remote object,
  Trash, lost access, a missing binding and a returned snapshot. Verify
  the pending claim again after reconnect and explicitly race another
  process with a scan and manual retry. Check upload demand while a
  generator is blocked, then cancel it before it returns any IDs.
- The GTK diagnostics test opens the protection page twice in each
  supported language, checks focus traversal and collapsed details,
  previews both report entries and invalidates the preview after a
  range change. The ZIP tests verify the saved entries separately.

The UP03 loopback transfer uses the SQLite adapter as a test-only dependency. A second account can raise the alarm during the final successful source check. The listener counts attempts on the initial PUT, zero-byte status PUT and resumed suffix PUT. The multiprocess fixture also verifies denial of cache staging under a previously unseen account.

Mirror staging checks use the real local filesystem and two independent profile handles. A successful capacity check and a written 64 KiB chunk precede the second account's alarm. Assertions cover the absent new temporary file, an uncalled allocator, the retained first chunk, refused flush and metadata preparation, unchanged destination and restart.

FS03 and FS06 exercise both successful publication paths followed by a local edit under the former scratch name. Drop the writer before directory synchronization and verify the same inode and edited bytes survive. The separate interrupted download test still requires removal of its unpublished temporary file.
