# Choosing a local test level

Use this policy together with [the execution procedure](tests.md), [task limits](test-operations.md) and [reviews](agent-reviews.md). Use the [local validation command](test-operations.md#local-validation-command) once per frozen candidate. Selection, waiting and verification run in scripts. Every applied edit, including an index operation that changes inputs, needs a verified result before the next edit. A coherent patch can include the matching tests, translation and documentation. No grouping unrelated edits. A read-only diagnosis or a reviewer returning an opinion does not create an edit.

## Order of decisions

1. Confirm the repository, task, writer, trusted policy, original base, worktree and any binding limit. Forecast overruns do not block tests. A wrong checkout, unsafe execution, corrupt counter record or unknown writer blocks work. A safe checkout with uncertain test coverage requires FULL.
2. Run the Python planner before editing on the proposed change. Reserve the required runs, including potential escalation and final checks. Recompute on the actual frozen candidate. The higher minimum wins. Never use an option, environment variable, model opinion or predicted duration to lower a level.
3. Build the scope below. Apply hard FULL rules first, then the narrow HIGH exception, then the ordinary selection table. Predict cost only after correctness. Freeze writes, execute, persist and verify one receipt. A change to inputs during a run invalidates it. A failure remains visible until resolved and retested.
4. Final acceptance for publication, publication handoff, integration, hosted CI and package gates require FULL. A verified FULL already on those unchanged inputs within the task satisfies the local candidate requirement once. A pause or unfinished handoff transfers obligations and confers no acceptance. See [publication](test-publication.md) for a new commit.

## Repair iterations

Scripts select, execute and verify checks. The coordinator starts one supervised run, interprets its verified summary and corrects the cause. The optional diagnostic specialist never runs tests. Preserve the plan, receipts and outstanding failures across sessions. A review, status request or handoff alone never justifies a duplicate run.

- **Activation.** Keep FULL for project edits while partial execution is limited to fixtures or the current task requires FULL. Enable partial checks only after the actual project runner demonstrates selection, execution, failure detection, receipt verification and escalation on representative inputs. A policy edit cannot activate itself.
- **Diagnosis.** Distinguish an assertion failure from incomplete execution, invalid evidence and a known readiness gap. Preserve the original failure. A documented, unchanged readiness gap with verified regression PASS does not trigger a retry. Never rerun unchanged failures until they pass by chance.
- **Correction.** After activation, use TARGETED for each eligible bounded fix. Recompute the plan on the frozen inputs. Union unresolved failed IDs, directly and transitively affected targets, required cross-module checks and safety guards. Deduplicate by full test identity. Include pending checks in the affected scope. Missing results never count as passes. A further failure repeats diagnosis under [continuous repair and owner control](../AGENTS.md#continuous-repair-and-owner-control). QUICK cannot clear a failed test.
- **Escalation.** Respect the mandatory minimum, protected domains, HIGH restrictions and planner rules below. Use FULL for uncertain impact when safe. Record the reason when FULL supersedes TARGETED. Block on untrusted inputs or unsafe execution. Never reduce scope to fit a budget.
- **Acceptance.** Keep any failed FULL unresolved until a verified FULL passes on the corrected candidate. A partial PASS proves only its scope. Require one verified local FULL on the final inputs. Reuse an already valid matching FULL under the same-task rules above. Preserve independent reviews, publication checks and CI.

## Minimum checks

| Level | Eligible local work | Required evidence |
| --- | --- | --- |
| QUICK | Allowlisted non-normative prose or a demonstrably cosmetic asset or message with unchanged IDs, parameters, actions and meaning. | Common guards plus relevant documentation, resources, syntax, catalog structure and locale checks. Verify visible output when applicable. Promote if any required check cannot run here. |
| TARGETED | Known bounded behavior outside a protected domain, compiled layout code, UI rendering or the eligible HIGH correction below. | QUICK guards, build and lint affected targets, run every impacted Rust target and named cross-module, integration, locale and Python check. For GTK include isolated startup, rendering and applicable interaction tests. |
| FULL | A hard trigger, ambiguous impact, final acceptance or an escalation. | Execute `bash scripts/test-regression.sh` at repository root. All checks, both builds, complete current inventory, retention history and both verdicts from one verified report. |

Common guards include source and index identity before and after, whitespace and patch sanity, changed-file validation, applicable formatting, credential and packaging-input checks, and policy and inventory integrity. Preserve private home, network isolation, synthetic inputs and real assertions at all levels. A translation requires checks for all affected catalogs, fallback, variables and markup. A change in the consequences of a choice is functional. An empty plan, missing expected check or unexpected skip cannot pass. A newly discovered uncertainty raises scope. An assertion failure never becomes an automatic retry.

Risk governs staffing separately. LOW is normally QUICK, MEDIUM normally TARGETED and HIGH normally FULL. A demonstrably non-normative prose correction can qualify for QUICK under MEDIUM staffing. Take the highest minimum across all actual effects. A full review and a FULL execution are separate requirements.

## Deterministic scope

- Use the trusted task base and last verified FULL candidate in the same scope. Record cumulative impact from task base, changes since that FULL and any open findings. Without a trusted FULL for an ordinary small edit, allow only a verified exact base with trusted policy, complete dependency and test inventory and an intact prior baseline. Otherwise use FULL. For HIGH require an actual same-task FULL first.
- Compare Git objects, ordinary index and actual worktree including relevant untracked inputs. Handle both sides of renames, paths with spaces, deletes, mode changes, staged and unstaged overlap and reverts. Use NUL-delimited paths, full object IDs in the repository format and the established input fingerprint. Detect unsupported paths, identity drift and symlinks before execution. Never use branch name, extension or last commit alone.
- Use locked offline Cargo metadata for the supported workspace feature sets, including `revolution-drive-composition/isolated-fixtures`. Combine relevant old and new edges. Traverse reverse dependents transitively with a visited set. Include dev and build consumers, integration targets, resources, schemas, Python scripts, catalogs, configuration and implicit edges in a reviewed `scripts/test-impact.json`. Validate paths, ownership, targets and IDs against actual inventories. Ambiguous mapping or dependency data requires FULL.
- Union direct tests, dependent target tests, cross-cutting checks, previously failing tests and required safety checks once. Preserve all tests from selected targets even with no case assignment. Use `scripts/cases.json` and `scripts/rust-baseline.txt` as floors. Do not recurse from a shared case to every unrelated case containing the same test. Never stop traversal at an arbitrary depth. Explain each selected group and any escalation.
- A change cannot redefine its own minimum. The planner checks the path of `scripts/test-impact.json` independently of the candidate rules, including prospective paths, cumulative changes and changes since the last trusted FULL. Any such edit requires FULL and governance review. If FULL is unavailable, stop. Compare trusted base policy with the candidate. A runner, manifest, rule, mapping or dependency change forces FULL and comparison against prior retained coverage. Reject coverage loss even if the new runner calls itself green.

## Protected work and HIGH corrections

FULL is unconditional for functional SQLite work including reads, schema, WAL, durable queues, identity, journal or restoration, conflict behavior and user choices, overwrites, remote mutations, Trash, filter or exclusion semantics, retry or acknowledgement, versioning, synchronization safety, mass-change protection, account separation, credentials, FUSE, space reservations and data loss controls. Also require FULL for unknown paths, behavior-sensitive warning text, dependencies, workspace features, test code or fixtures, baselines, CI, packaging, agent rules, normative contracts and testing or review infrastructure.

HIGH starts and ends with FULL. Require [independent reviews](agent-reviews.md) separately. At most two consecutive intermediate fixes may use TARGETED, only with all of the following.

1. An intact same-task verified FULL, matching policy, no unexplained failure, known finding and complete cumulative diff. No critical behavior changed since that FULL. Retain the original affected domains in the plan.
2. The correction is confined to a proven noncritical helper or presentation detail with no new dependency, public contract, control-flow or persistence consequence. A cosmetic detail in a task about conflicts can qualify only if the choice, meaning, data and execution path remain unchanged.
3. Run all impacted checks, all tests for the finding and the complete data safety set below. No QUICK. Any uncertainty, new protected effect, third correction, changed scope, partial failure or unresolved selection issue forces FULL before further acceptance. For HIGH, a failed FULL still requires FULL after correction.
4. A partial round may establish VERIFIED for the specific fix only. It cannot grant HIGH APPROVE, advance a full baseline or replace either independent final reviewer. Recheck the entire candidate in FULL even if the last TARGETED passed.

The safety set must bind these invariants to actual executable identifiers and assertions. Use the existing case vocabulary. Missing proof disables the exception. A FULL run still reports genuine coverage gaps.

| Invariant | Observable check |
| --- | --- |
| Trash only | A confirmed removal requests Trash only. Permanent deletion and emptying Trash are absent. |
| Conflict preservation | Before a verified decision both originals survive, including a restart. |
| Recovery consent | Unresolved differences or missing confirmation prevent resume. |
| Atomic persistence | Injected transaction failure leaves a consistent previous state. |
| Mass-change hold | No protected mutation before the user decides, also after restart. |
| Lost acknowledgement | A retry resolves the same identity without a duplicate. |
| Profile isolation | No cross-account data, queue action or authorization reuse. |
| Exclusion | Pending local work is preserved and exclusion causes no remote deletion. |
| Restart | Replay is idempotent and keeps outstanding holds. |
| Persistence failure | A failed durable write prevents unsafe dispatch or false success. |

## Results

Use a distinct type for partial receipts. Record planned and executed IDs, omitted groups, reasons, timestamps, profile and tool versions, candidate identity and failures. Report the level and its own PASS, FAIL or BLOCKED. Mark full regression NOT_RUN and readiness NOT_EVALUATED. Full evidence readers reject partial reports. Never update coverage, readiness, approval or publication eligibility from a partial receipt.

Only verified complete FULL evidence can produce Regression Tests PASS with Release Readiness BLOCKED for known documented coverage gaps. An exit code alone proves nothing. Real Google login remains manual. Report real FUSE, Secret Service, CIFS and installed Flatpak checks separately.

Current CLI: `python3 -IB scripts/test_plan.py plan --task <id> --policy-id <64-hex> [--task-dir <dir>] [--history <file>]` binds `material_digest` and `plan_id` to exact index/worktree bytes, modes, toolchain and flags, and derives interim count and spare FULL availability from private state when `--task-dir` is supplied. `execute --plan <file> --repo <dir> --allow-isolated-fixture --receipt-out <file>` exercises allowlisted `QUICK`/`TARGETED` fixture checks without executing shell strings from plans during infrastructure validation. `verify --plan <file> --receipt <file>` rejects duplicate IDs, any `passed`/`failed`/`skipped` overlap, extra or missing IDs, inconsistent verdicts and stale digests.

### Workspace evidence

The planner reads Cargo metadata offline and locked for the base HEAD and the current input. It uses disposable workspaces with the matching manifests, lockfile and target source names. Each workspace supplies the default configuration, isolated fixtures, legacy SQLite fixtures and their combination. Only names and manifest directories relative to the workspace enter the package graph. Each plan binds the graph digest, feature configurations and affected package and target pairs. Traverse the union before selecting tests, including integration binaries, build and dev edges and feature-only dependencies removed from the current revision. Missing, inconsistent or ambiguous metadata for either revision or any feature set requires FULL even for prose. This includes failed Cargo commands and incomplete dependency lists. Block when mandatory FULL cannot run safely. Neither QUICK nor TARGETED can override this decision.

### Bounded presentation changes

The planner records specialist routing independently of the caller's risk. A GUI filename alone cannot establish eligibility. The current bounded fixture changes only a literal margin in notifications.rs, preserving its receiver, property, mode and surrounding code. Editing a binding, callback, decision or control flow forces FULL. The HIGH exception requires reviewed findings and positive evidence for every test of the ten distinct safety assertions, including a short write or lost flush with no dispatch, failed binding with no transport and separate account queues and grants. Unknown evidence disables the exception.

### Authority and capacity

A paired task supplies its own last verified FULL, open findings and correction history. A caller can add prospective paths. It cannot narrow the observed union or assert an arbitrary delta. The planner verifies hashes of the original report, summary and plan, rechecks the FULL verdict against the base, and compares actual indexed, unstaged and untracked paths to the saved tree. The effective risk is the highest recorded risk. All infrastructure rollout edits require FULL. For subsequent tasks use the [activation conditions](#repair-iterations) and the [operating procedure](test-operations.md#local-validation-command).

Use `--active-seconds` and `--test-seconds` for prospective work. Only under a binding limit, all four unprotected balances must cover the proposed work. Final checks use their own purpose. An existing FULL obligation uses `--reservation-id` with the exact frozen candidate so execution cannot be blocked by charging it twice. Only unprotected capacity may fund an economic promotion.

### Isolated partial execution

Run the planner from an isolated fixture checkout with a real base, matching policy digest, staged change, MEDIUM or LOW risk and the edit phase. Use the execute invocation above from that same directory with an absolute external receipt path. The script re-plans before and after executing, checks whitespace and the entire Git fingerprint and receives observations through the existing anonymous channel inside Bubblewrap. QUICK runs package and documentation guards including relative links. The bounded margin fixture additionally runs formatting, GUI clippy and tests, ordinary and isolated builds, volatile storage refusal and GTK startup on a private display and bus. Unsupported partial profiles stop. Neither profile is enabled for project edits in T3.

The receipt includes source, exact commands, test identities, skipped and failed checks, time, toolchain and environment. CLI verify checks the original plan against the receipt. An accurately reported failure is valid evidence of a failed run. Only a verified PASS qualifies for its limited scope.

The planner checks prose receipt round trips and feature-only dependency removal with distinct fixtures. A stale partial receipt and missing execution context both fail verification.

### Verified repair scopes

A repair plan joins exact failed identities with the checks affected by the new edit, including transitive dependencies, mandatory guards and the applicable safety set. The isolated executor reconstructs the approved commands independently. Rust filters use the package, library or named integration target, and exact qualified names. The verified identities must match the union, even on failure. Missing observations, unsupported targets, command errors without attributable failures or uncertain impact cannot justify another reduced run. Keep these special timings out of ordinary GUI forecasts. A partial PASS cannot serve as full evidence.

A correction receipt accounts for every planned identity, including those absent from both observed sets. The supervisor distinguishes an isolated fixture from a task correction. For a correction it also binds the frozen edit, digest, still-held terminal reservation and original cause. A worker exit without that verified receipt cannot advance the series.

In TARGETED, check volatile storage refusal against the ordinary executable before the isolated build replaces it. Use the isolated executable for startup. Both observations are mandatory for a layout edit. A locale probe without its build context requires escalation.

The unassigned inventory count measures the difference between all retained Rust IDs and the case map. It may fall to zero as assignments improve. Every FULL still requires the complete inventory. A nonzero libtest filtered count blocks a workspace run, including when a filtered test has no case assignment. Only the single ignored bus probe and explicitly scoped repair commands may use filters.

A historical FULL is checked against the Rust inventory, case assignments, documented case list and shell checks from its own frozen tree. The history comparison starts at its recorded base. Only data is read from older trees. Current FULL verification uses the complete current inventories and retains prior gains. A changed baseline always requires FULL. A prior receipt cannot satisfy new checks.

Changes in the Google adapter, authorization and Drive ports, token handling, account setup or Drive browsing require google_drive_api alongside the existing specialists. Check both cumulative paths and changes since the last FULL, including reversions. Keep FULL mandatory.
