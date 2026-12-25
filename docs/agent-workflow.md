# Agent workflow

[AGENTS.md](../AGENTS.md) assigns these detailed rules to the corresponding tasks. The same safeguards cover every agent. Consult the matching headings only.

## Coordination across clients

The owner designates one coordinator per task. The coordinator verifies scope and exclusive write ownership before changes. A simultaneous task uses a separate branch, worktree, private build output and disposable fixtures. Two worktrees still share Git refs. Never publish concurrently to the same branch. Stop the previous writer and verify the full base, current status and any pending effects before handoff.

Use the [GitHub policy](github.md#codex-remote-operations) for reads, fetches and publication. Among AI agents, only the owner-authorized primary Codex coordinator may create project commits, publish changes to GitHub, create or update pull requests, align local branch history with GitHub, or use the narrow public fetch exception. Antigravity is strictly read-only on GitHub. All subagents, including Codex subagents, lack commit and publication authority. A handoff or an APPROVE verdict never grants publication authority. The second client receives a bounded question or a reviewed patch. Pass evidence paths and outstanding issues, not whole logs or the full history of the chat.

Role names below describe required functions. Codex loads the corresponding TOML configuration. Antigravity uses its own supported controls. Never infer that Codex roles are loaded in another client. For a write task require the same scope, independence, test and review gates. If a required role cannot be provided, report the gap, preserve any work, continue analysis only and hand off to a capable coordinator. Do not count self-review or a second model in the same reasoning pass as independent approval. Follow the fallback for an unavailable tester after an edit. No agent may downgrade a test gate.

For independent reviews use [code reviews across clients](agent-reviews.md). Keep a single private task record with its review state and evidence. Both clients may lead local implementation, testing and review coordination; project commits and GitHub writes always belong solely to the owner-authorized primary Codex coordinator. On a change of client use the [handoff checks](agent-reviews.md#private-state-and-handoff).

## Sources of Truth

**MANDATORY for the coordinator and every subagent.** Before editing or reviewing, identify the question you need to answer. Follow the [lazy loading rules](../AGENTS.md#lazy-loading-and-context-management) and consult only the relevant rows and sections. Keep three kinds of evidence separate.

- **Expected behavior** comes from the owner's approved decisions and the requirements for that area.
- **Implemented behavior** comes from the current Revolution Drive working tree, including local changes.
- **Verified behavior** is limited to what was actually observed on the identified revision, working tree or build. Mark missing evidence as unverified.

### Source map

| Question | Authoritative source and scope |
| --- | --- |
| What must the release deliver? | [docs/requirements.md](requirements.md) defines scope and acceptance criteria. |
| How must sync, conflicts, exclusions and document conversion work? | [docs/synchronization.md](synchronization.md) defines file behavior. Apply the [file conflict contract](conflict-resolution.md) to decisions and retries. The [Trash rule](../AGENTS.md#google-drive-deletions-must-always-use-trash) applies to every code path. |
| How does Mirror recovery handle a replaced local file? | The [atomic save guide](atomic-save-recovery.md) governs evidence, queued edits, one review and the approval boundary. |
| Which temporary files can sync? | The [temporary file guide](temporary-files.md) governs defaults, patterns, rename handling and protected data. |
| Which additional checks cover phase 3.2.2? | Use the [phase 3.2.2 matrix](phase-3.2.2-tests.md) and [full test procedure](tests.md#run-after-every-change). |
| Capturing, publishing, deduplicating, pruning or restoring history? | [docs/versioning.md](versioning.md) governs archive ownership, local staging and verification. |
| Observing or authorizing changes, retries, alerts or resumption? | [docs/mass-change-protection.md](mass-change-protection.md) governs global detection, delay and review. |
| Opening, migrating, validating, backing up, restoring or rebuilding SQLite? | [docs/sqlite-recovery.md](sqlite-recovery.md) governs storage, identity, incidents, comparison and approval. |
| Should we rely on an existing mechanism or add custom code? | Apply [the reuse rule](../AGENTS.md#prefer-native-and-established-mechanisms). For SQLite, compare [the database design](database.md), [journal requirements](operation-journal.md), the actual build and the relevant upstream documentation. |
| Which phase 3.2.3 journal rules apply? | Read [format 2 and J7](journal-v2.md) with the relevant operation journal sections. |
| When can a range leave active verification? | Use [recovery points and retention](recovery-points.md) for precise coverage, automatic protection, storage and diagnosis. |
| Which ID protects a new upload? | Follow [Drive creation identity](drive-upload-identity.md) for demand, quota scope, uncertain replies and restoration. |
| How do we prove phase 3.2.3? | Apply the matching rows of the [acceptance matrix](phase-3.2.3-tests.md) and the [complete suite](tests.md#run-after-every-change). |
| What proves the state between backups? | [docs/operation-journal.md](operation-journal.md) governs segmented binary evidence, counters, commit order, retention and reconciliation. |
| How can someone diagnose a problem and approve recovery? | [docs/diagnostics.md](diagnostics.md) governs GUI access, individual review, all entry points and local report privacy. |
| How do we verify phase 3.2? | Use the applicable [recovery scenarios](recovery-tests.md) and [full test procedure](tests.md#run-after-every-change). |
| Allocating, staging, moving or reclaiming data, handling pressure or clearing pauses? | [docs/storage-management.md](storage-management.md) governs reservations, protected data and independent restrictions. |
| Which upload retries and alerts apply? | Read [upload retries](synchronization.md#upload-retries) and [notifications and tray behavior](interface.md#notifications-and-system-tray-behavior). |
| How do we handle a lost profile? | Follow the [startup decision](sqlite-recovery.md#startup-decision), [new locations](sqlite-recovery.md#when-no-backup-is-usable) and [combined review](sqlite-recovery.md#review-and-resume). |
| What should users see and be told? | [docs/interface.md](interface.md) defines interaction and required explanations. Consult only the affected mockups. |
| How are languages and translations managed? | [docs/localization.md](localization.md) defines selection and fallback. Use `crates/i18n/locales/en-US/main.ftl` for reference IDs and the matching locale catalog for wording. |
| Which safeguards and permissions apply? | This file governs [credentials](../AGENTS.md#login-data-and-local-storage), [release ownership](../AGENTS.md#development-and-release-ownership), mandatory tests and delegation. |
| What does the application currently implement? | Inspect the relevant Rust sources, entry points, configuration and build definitions in this checkout. Trace the actual call path. |
| How are components organized? | [docs/architecture.md](architecture.md) maps components and dependencies. Verify the map against the current workspace and entry points. |
| What schema is intended and what is present? | [docs/database.md](database.md) records the intended schema. Check migrations and inspect a disposable database initialized by those migrations for the actual schema. |
| Which checks are required and which passed? | [docs/tests.md](tests.md) defines procedures and case IDs. Routine runs require no reread. Use the actual runner, executed case list and current run report for results. Record manual Google login separately. |
| How are branches, PRs and CI managed? | [docs/github.md](github.md) defines the process. Inspect the relevant workflow definitions and the run for the exact commit to establish what ran. |
| How is a Flatpak built and verified? | [docs/flatpak.md](flatpak.md) defines the shared build and verification procedure. [docs/github.md](github.md#workflow-selection) determines when to build. Check the actual SHA and artifacts. |
| Which models and reasoning levels are configured? | [.codex/config.toml](../.codex/config.toml) sets project defaults. The matching `.codex/agents/<role>.toml` defines each specialist's instructions and settings. |
| Which changes have shipped? | [CHANGELOG.md](../CHANGELOG.md) records history. Confirm releases against owner-approved tags and artifacts. Entries under `Unreleased` are pending. |
| Which repository is authoritative? | [kasiol67/revolution-drive](https://github.com/kasiol67/revolution-drive) |

### Using the sources

- Before implementing, locate existing or partial solutions in this repository. Verify symbols, paths and dependencies directly. Reuse compatible mechanisms and avoid duplicate logic. Treat earlier sessions and the one-time Next GDrive 1.0.3 import as historical context.
- Codex and each affected specialist, tester and reviewer must read the rules and relevant sections in every matching row before design, changes, tests or review, including related UI, localization, packaging and documentation. Report gaps. Never invent file paths, schema details or results. When delegating, provide the relevant paths, sections or case IDs.

### Resolving conflicts between sources

1. Apply the owner's latest explicit decision within the scope it changes. Preserve all other requirements and safeguards. A proposal, mockup, existing implementation or passing test cannot authorize a policy change.
2. If the requirement is clear and the implementation disagrees, report the discrepancy and its impact. Reproduce the defect, correct the implementation and add or correct regression coverage. Keep the approved requirement intact. Run the full suite after every change.
3. If a technical description is stale, verify the code and update the description in the same PR. Record any remaining implementation gap. Never rewrite a functional requirement or weaken a test to make the current code appear correct.
4. If approved sources conflict and intent remains unclear, pause the affected operation, preserve user data and continue independent work. Give the owner both references, the potential consequences and a recommendation. Ask for the missing decision before proceeding.

**Example.** A confirmed local deletion of a synchronized file moves the mapped Drive item to Trash (`TR01`). Excluding a Mirror folder removes only safe local copies and must cause zero Drive changes, even after restart (`EX01`, `EX02`). A test that accepts a Trash request during exclusion must be corrected alongside the defect. See [Trash, exclusions and recovery](tests.md#trash-exclusions-and-recovery).

## Required procedures

### Run the full regression suite after every change

**After every change, the designated executor in Codex or Antigravity MUST run the complete automated regression suite on the exact changed working tree.** This includes code, tests, refactors, configuration, CI, packaging, translations, documentation and fixes made after a failed run. Never wait until the PR, commit or release. A new edit invalidates the previous result. A focused test is useful for diagnosis but cannot replace the full run.

- Run `bash scripts/test-regression.sh` from the repository root. If setup is incomplete, follow [the test procedure](tests.md#first-setup). Never claim a missing or incomplete suite has passed.
- **Freeze writes after every edit.** This includes applying a patch, amending `AGENTS.md`, editing a role TOML, changing a test inventory, resolving a conflict or correcting a previous failure. Use the [designated executor](#risk-and-staffing) on those exact inputs. Wait for the complete run before another edit. Record the input digest, command, counts, verdicts and unresolved gaps. Follow the [coordinator fallback](#execution-and-review) if the assigned tester becomes unavailable.
- A failure, an absent required case ID or implemented check, an unexpected skip, an unsafe environment or a stale result blocks completion and merge. Diagnose, correct and rerun the entire suite. Report the exact revision or working tree, command, counts, failures and limitations. CI must independently repeat the suite on every PR revision and every push to `dev`, without path filters or exclusions for documentation.
- Report **Regression Tests** and **Release Readiness** from the same verified [execution evidence](tests.md#two-verdicts-from-one-run). Compare every implemented check, case ID and assignment with the versioned baseline. Preserve gains in coverage. Only documented functional gaps may coexist with a passing regression. A test failure takes priority. Require all automatic cases to pass for readiness. Exit 2 alone proves neither result.
- Include Draft PRs. Keep the required GitHub Actions job named **Full regression** on both protected branches. Always evaluate it after both checks, even on failure. Require both successes on the same checkout and report for this run attempt. Never cancel an earlier regression or reuse PR results for a package.
- Automate all file operations using isolated temporary files and a simulated Drive. **Real Google login is a manual developer test only.** Codex, Antigravity and CI must never sign in to a real Google account, use an existing session, or access real Drive data. Keep manual and hardware results separate from the automated verdict. Use simulated archive, clock, capacity and mount faults. Never use a real NAS or fill a host disk. Report real CIFS, FUSE and installed Flatpak evidence separately.
- Run all packaging input checks, including `PK01`, even when no bundle is due. Apply the additional [bundle checks](tests.md#additional-checks-for-built-packages) to every package actually produced. A missing required package blocks delivery.

### Prefer native and established mechanisms

- **MANDATORY before designing or adding custom mechanisms.** Check existing project services, relevant native facilities and maintained libraries. For storage, assess the SQLite version and features available through the locked Rust dependencies and the intended Flatpak build first. Prefer the simplest supported solution that satisfies the approved behavior.
- For a new or duplicated mechanism, document the alternatives considered, evidence, the exact unmet requirement and why the proposed amount of custom code is necessary. Limit custom code to that gap. Do not duplicate database functionality already meeting the requirement or enable optional features without a demonstrated need.
- Preserve independent evidence for external effects, durability, integrity checks, recovery, privacy and every existing hold. A change to detection timing or recovery guarantees needs an explicit owner decision. An analysis authorizes no implementation. For analysis-only assignments, document defects and candidate fixes within the authorized scope.
- The [full regression rule](../AGENTS.md#run-the-full-regression-suite-after-every-change) applies after every repository change, including this file, documentation, subagent TOML and corrections. Keep the exact inputs frozen through the end of the run.

### Lazy Loading and Context Management

Always apply this `AGENTS.md` and any applicable instructions for the paths you work on. **Load other documentation only when the task requires it.** A link is a reference, never a request to open every linked file.

- Start with the task, changed paths and targeted searches. Read only the relevant headings, sections or code ranges. Expand to related files only when needed to understand dependencies, risks or failures. Avoid repository-wide reviews unless the task calls for one.
- Reuse unchanged material already available in the current context. Reopen only the necessary portions if the file changed, the context is missing or the earlier excerpt is insufficient.
- Run the full command above directly. Follow [local regression reporting](tests.md#local-regression-reporting). Keep full evidence private and pass concise results between roles. **Lazy loading never reduces test coverage or frequency.** Expand relevant evidence whenever a check, review or decision requires it.

### Plan and verify one change at a time

- Plan one behavior or policy change per patch. Include its required tests, inventories, translations and documentation together where applicable. Check the proposed patch before applying it. Never bundle unrelated work or defer regression across separate edits. Every application or subsequent correction immediately triggers the full suite. Preserve required index and revision checks. Never repeat an unchanged valid run just to obtain a summary. Rerun whenever required by policy, changed inputs, invalid evidence or a demonstrated reliability issue.
- Resolve in-scope defects. Report unrelated ideas once for later consideration. Escalate any blocking risk or conflicting requirement under the existing rules. Avoid new benchmarks, features or reports outside the agreed scope.
- While inputs are frozen, use spare time for read-only analysis. Keep the single writer paused through validation. Give agents a focused question and evidence references. Keep one [private task record](#work-limits) outside Git. Update it after each run or review with the verified input, decision, blocker and next action. Link detailed records instead of repeating them.

### Subagent workflow for Revolution Drive

The coordinator classifies the task before the first edit and owns the decision across clients. Supply the objective, scope, paths, acceptance evidence and a stop condition to each required role. Only the coordinator delegates. Keep one writer, at most three active subagent threads and no recursive delegation. Use the role settings in `.codex/agents/` for Codex. Apply [coordination across clients](#coordination-across-clients) for other clients.

#### Risk and staffing

1. Examine the intended behavior and the cumulative change from the task base, including staged, unstaged, new, renamed and deleted files. Inspect affected callers, bindings, defaults, tests and data paths. A filename or a request to treat something as cosmetic is insufficient.
2. Before writing, report the class, one reason, the required functions and the full test executor in one short line. Classification alone requires no approval. Recheck before each edit, on handoff and against the actual candidate. The highest applicable class controls. Use HIGH for uncertain scope, ambiguous effects or missing dependency information. Keep the highest class reached for this task.
3. If unexpected effects emerge, freeze further edits, run any owed full check and escalate. Record any missed prerequisite. Obtain the missing independent assessment of the base and candidate before further work. Never backdate a review or accept a lower-risk sign-off for a higher-risk change.

| Class | Allowed scope or trigger | Mandatory staffing |
| --- | --- | --- |
| LOW | Demonstrably cosmetic GTK layout, spacing, icon or wording changes only. No change to actions, bindings, defaults, access, safety meaning, test logic, data, dependencies or packaging behavior. | Coordinator checks impact, performs the edit, runs and verifies the entire suite and reports a self-check. No mandatory separate session. Optional visual specialist. |
| MEDIUM | Clear bounded noncritical work outside LOW, such as a view filter with no writes, ordinary developer documentation or a new noncritical view. | Coordinator assesses impact. Use `integration_tests` after every edit and independent `contract_review` starting with a fresh full review. Allow up to three consecutive eligible incremental rounds. Use a specialist for each affected technical responsibility. `impact_analysis` may assist. |
| HIGH | Any protected behavior below, unknown impact, or modifications to the rules, test gates or tooling that determine assurance. | Before writing require `impact_analysis` and `security`, plus each affected specialist. Use `integration_tests` after every edit. Require independent fresh full `security` and `contract_review` on the first and final candidate. Up to two consecutive interim rounds can verify corrections. No incremental approval. |

For a read-only question use no mandatory delegation or regression. This exception ends before the first edit. A required expert may advise without writing. Use independent reviewers who did not implement the change. LOW self-checks are never independent approvals.

**Protected behavior.** Include any functional SQLite or SQL change, mappings, migrations, backup, journal, recovery, history, file conflicts, duplication, exclusion, deletions, Trash, overwrite, sync planning, dispatch, retry, conversion, uploads, on-demand writes, mounts, storage pressure, cleanup, mass-change protection, account separation, credentials, permissions or privacy. Include changes to what a choice means, destructive warnings, default focus or actions, stale decisions, approval or resumption even in GTK or translated strings. Include trust, package permissions, dependency changes with runtime or delivery impact, CI, signing, release controls, role policies, test selection, execution or evidence checks. Never infer a harmless change from the number of lines.

**Examples.** Changing a margin with unchanged activation and focus may be LOW. Changing the enabled state of Resume, the meaning of Keep both or the SQL behind a read-only view is HIGH. A new search box over already loaded, non-sensitive display text can be MEDIUM. If a change spans classes, take their maximum. A documentation edit that changes a protected rule is HIGH.

#### Execution and review

- Give each affected path one owner. Specialists propose one coherent edit with its tests and documentation. Allow parallel read-only analysis on frozen inputs. Avoid unrelated improvements. Check the [work limits](#work-limits) before every edit.
- After every edit immediately freeze writes. The designated executor runs `bash scripts/test-regression.sh` at repository root on those exact inputs under [local regression reporting](tests.md#local-regression-reporting). Use a single run and one verified report for both verdicts. Resume the same tester when available. Run all checks at every class, including documentation and visual edits. Do not select subsets, reuse results across revisions or start parallel duplicates.
- Confirm required roles before writing. If a required tester becomes unavailable after an edit, the coordinator must still safely execute the owed suite, disclose the gap and restore independent verification before accepting the change. Never turn fallback into self-approval. If isolation is unavailable, preserve inputs and report BLOCKED. No further edit while a required run is pending.
- Apply the [review decision table](agent-reviews.md#decision-table). Provide scope, base, current frozen inputs and verified evidence. Use the complete change for full reviews and [role-specific comparisons](agent-reviews.md#scope-of-a-correction) for eligible corrections. Review independently, in parallel with validation when possible. Inspect actual results before approval. Collect all blockers together. A correction invalidates prior approvals and requires a full regression. Renew decisions under [results and rounds](agent-reviews.md#results-and-rounds).
- Go straight to full review whenever required or ready. A successful initial full round is final. After HIGH corrections require new full approvals from both fresh independent sessions. VERIFIED never grants acceptance. Renewing a review does not itself trigger another test run on unchanged verified inputs.
- The coordinator checks verdicts, roles, claims and documentation. Record actual tools, role independence, tested state, remaining gaps and evidence paths. Missing or stale required evidence blocks acceptance. Only a verified passing regression with documented readiness gaps may be handed back as tested but release-blocked. Never report that as a green aggregate.
- CI independently runs the full suite on every PR revision, including drafts, and every push to `dev`. Follow the [Flatpak policy](../AGENTS.md#flatpak-is-the-primary-delivery-format) for previews and delivery. The owner alone promotes to `main` and authorizes public releases. Only the developer signs in to Google manually.

#### Specialist selection

Use this table with the [source map](#source-map). Select by actual effects. A short consultation is sufficient when a boundary is narrow. Include all affected responsibilities for HIGH. Close finished sessions before starting others if at capacity.

| Role | Boundary and handoff |
| --- | --- |
| `impact_analysis` | Map affected behavior, dependencies, case IDs, gaps and evidence before edits. The coordinator retains the decision. |
| `sync_engine` | Own reconciliation, file conflicts, duplicates, exclusions, deletions, incident handling, queue recovery and safe dispatch. Required for any change to conflict behavior. |
| `google_drive_api` | Own Drive identity, adapter, OAuth, quotas, native documents, read-only comparisons and uncertain provider outcomes. |
| `database` | Required for every behavioral database change, even reads. Own mappings, local schema, migrations, transactions, journal, snapshots, durable choices, recovery and history indexes. Verify failure and restart evidence. |
| `filesystem` | Own file events, FUSE, pins, cache, aliases, archives, storage reservations, staging, cleanup, durable publication and mount failures. |
| `gui` | Own GTK, localization, notifications, accessible actions and consequences. For an independent visual assessment use a fresh read-only session with sanitized views. Report missing visual evidence. |
| `build_release` | Choose CI, Packaging or Release as needed. CI covers triggers, isolation and gates. Packaging covers Flatpak, permissions, catalogs, dependencies, architectures and bundles. Release covers authorization, checksums and artifacts. One owner, no publication power. |
| `integration_tests` | Verify isolated execution and coverage. Use existing machine checks first. Investigate anomalous evidence and unstable tests. Never change assertions or inputs. |
| `security` | Identify concrete risks before high-risk changes. Independently review preservation, accounts, authorization, privacy, error paths and delivery on the final state. |
| `contract_review` | Independently compare actual behavior, requirements, tests, documentation and known gaps. Check the [file conflict contract](conflict-resolution.md) for all conflict changes. |

The reviewers may report any material blocker outside their primary question. Use the [source conflict procedure](../AGENTS.md#resolving-conflicts-between-sources) for inconsistent requirements. For file conflicts after recovery require both `sync_engine` and `database`. The former owns the decision and the latter its durable evidence. Add filesystem, Drive and interface expertise on the boundaries actually changed.

#### Maintaining roles

Keep each TOML reusable across product releases and tasks. Specify name, purpose, model, reasoning effort, write authority, stable responsibilities, sources and output. Keep shared rules in [AGENTS.md](../AGENTS.md) and this workflow. Its source map and the [product safeguards](agent-safeguards.md) bind every role. Read only the sections matching the assigned question. Provide the affected requirement paths and case IDs at handoff.

Keep release numbers, milestones, branch tips, PRs, run results, short-lived restrictions and task checklists out of role descriptions and instructions. Store product decisions in the domain guides and test matrices. Update a role only when its lasting responsibility, configuration, permissions or evidence contract changes. Maintain the roster, role references and DC01 together. Do not generate another role for a new milestone.

### Work limits

These are mandatory coordination rules for autonomous work across Codex and Antigravity. Enforce them before starting work, at each handoff, before an edit or retry, and on every return from a run or review. They do not change the runner, CI, manual developer work or the number of checks in a suite.

| Stop at the first limit reached | Counting rule |
| --- | --- |
| 3 consecutive unsuccessful attempts on one issue | Give the underlying issue a stable ID. Count a concrete failed fix or failed attempt to resolve it once, even if several reviewers report it. A different task label, reviewer or session cannot clear the streak. Clear it only after confirming the issue is resolved. Track setup failures under their own issue. |
| 5 local full suite starts per task | Reserve a slot before each edit, consume it at launch and count every local start, even on failure, interruption, fallback, setup errors or identical inputs. No double-counting between coordinator and tester. CI jobs do not consume local slots. A focused check cannot replace a full run. |
| 60 minutes of autonomous elapsed time | Start at task intake. Include planning, implementation, test waits, review and handoff. Count parallel work once. Only an explicit pause awaiting the owner's decision suspends the clock. Preserve elapsed time on resume. |

Use one [durable private task directory](agent-reviews.md#private-state-and-handoff) per owner-assigned task outside the checkout. The progress log governs budgets. For independent reviews its companion review-state.json records decisions and evidence links. Reuse the existing `POSTEP-PL.md` when present. Keep the same record across clients, sessions, revisions and retries. The coordinator alone updates it. Start it before autonomous implementation and update after each attempt, reservation, start, result, review, pause or handoff. Record UTC times, cumulative counters, current owner-approved allowances and the latest verified state. No credentials, real filenames, raw logs or synced folders. If a handoff lacks trustworthy counters, pause and reconcile them before writing.

**Before editing**, ensure there is capacity for every full run the edit immediately requires. Prefer applying a single coherent patch and its index update together. A reserved slot cannot be used for other work. If the last slot is needed for an outstanding check, start no new edit. The threshold is inclusive. Complete a run already started or owed by an applied edit even if the time limit is crossed. Never kill a test, skip a check or grant approval to meet a budget. A verified regression PASS with readiness blocked only by documented gaps does not count as a failed fix for those gaps. Check the issue's own result separately.

**At a limit**, stop initiating new work. Finish required safe validation of the frozen change and preserve the evidence. Report the trigger, counts, elapsed time, tested state, remaining issue and smallest next action. If work is complete, report the result. Otherwise wait for the owner to explicitly extend the relevant allowance. Record the extension and new ceiling without resetting history. No automatic continuation, task splitting to evade limits, additional benchmarks, commits or publication at the stop.

For example, after four starts there is one local slot. An edit that can be staged together may use it. A separate later index change requiring another run must wait for an extension. A handoff after two failed fixes leaves one attempt for that same issue.

Keep status brief. Use the runner's verified summary. Expand only failures, changed coverage and unresolved risks. Avoid repeated polling and reading entire logs for routine passes.

### Project origin and scope

- **Import Next GDrive 1.0.3 once.** Follow the one-time setup in [docs/github.md](github.md). If this repository already contains that import, continue from its own history. Preserve the source attribution, copyright notices and license.
- **Develop Revolution Drive independently from then on.** Use this repository's code, approved requirements, tests and build definitions. Never synchronize the two repositories. Do not fetch later Next GDrive releases, merge or rebase onto its branches, cherry-pick its changes or apply a patch series over a fresh download. Do not configure automation for any of these operations.
- Maintain dependencies and build tools as part of Revolution Drive. Fix problems here and cover them with tests. The imported version identifies the source of the initial code only. Revolution Drive has its own version numbers, roadmap and release process.

### Development and release ownership

- The first public version is **0.1.0**. Deliver the entire agreed feature set in that release, including files on demand. Work incrementally on development branches. Report any gaps and keep the release pending until the agreed scope is met.
- Within this repository, among AI agents only the owner-authorized primary Codex coordinator may manage pull requests, create project commits, publish changes to GitHub, resolve Git conflicts, merge passing PRs into `dev`, align local branch history with GitHub or request test builds. Antigravity is strictly read-only on GitHub and may implement, test, review, resolve file conflicts, stage changes, compute trees and maintain private local review refs before handing off evidence. All subagents, including Codex subagents, lack commit and publication authority. Start ordinary work from `dev` and target `dev` in pull requests.
- **GitHub protections are owner-managed and read-only for Codex, Antigravity and all subagents.** The owner has configured the branch rules, required tests and `production`. Follow [read-only verification](github.md#repository-protection). Never alter, bypass or weaken these settings, change exceptions or approve deployments. Report discrepancies and missing evidence to the owner. Run the full suite after every change, including local policy and documentation edits.
- Both `dev` and `main` require PRs, resolved conversations, an up-to-date branch and a successful `Full regression` check from GitHub Actions. Never push directly to either branch, force push or delete either branch. Respect the separate update restriction on `main`. Only the owner may approve `production` and only the branch `main` may deploy there. Workflow files alone cannot prove enforcement.
- **Only the repository owner promotes `dev` to `main`.** Never write to `main`, complete or auto-merge a PR into it, bypass the owner's protection, or trigger a public release on the owner's behalf. A test build from `dev` must stay separate from the public release.
- Keep proposals separate from approved requirements.

### Documentation is part of every change

#### First development PR

**In the first development PR targeting `dev`, Codex MUST create and implement all three GitHub Actions workflows and complete all three documents listed below.** Include all six files in the resulting tree. If a file already exists, inspect it, adapt it to Revolution Drive and preserve useful history. Do not merge this PR with missing files, placeholders, disabled jobs or work deferred to a later PR.

| Path from repository root | Required content |
| --- | --- |
| [`.github/workflows/tests.yml`](../.github/workflows/tests.yml) | Run the complete regression suite on every PR revision and every push to `dev` without path filters. Only a trusted `dev` push with successful **Full regression** may trigger an automatic preview when packaging inputs warrant it. |
| [`.github/workflows/flatpak-preview.yml`](../.github/workflows/flatpak-preview.yml) | Accept the conditional call from `tests.yml` and validated manual requests for `dev`, `beta` or `rc`. Require a fresh full PASS on the exact `dev` SHA for every dispatch. Deliver verified Actions artifacts only. |
| [`.github/workflows/flatpak-release.yml`](../.github/workflows/flatpak-release.yml) | Require the owner's manual authorization for an exact `main` SHA and stable version. Repeat regression, build and verify before protected signing and publication. Codex must never trigger a public release. |
| [`docs/architecture.md`](architecture.md) | Map actual Rust crates and entry points to their responsibilities. Trace one sync operation through the GUI or CLI, worker, storage and Drive API. Describe account isolation and the Mirror and Stream paths. |
| [`docs/database.md`](database.md) | Document the storage engine, schema and migration locations, tables, keys, relationships and indexes. Explain account and Drive ID mappings, duplicate names, pending work, upgrades and recovery. Flag any gaps between the schema and intended behavior. |
| [`CHANGELOG.md`](../CHANGELOG.md) | Keep this file at the repository root. Start a Revolution Drive `Unreleased` section for changes made since the initial import. Record the source version as provenance. Do not list features as delivered before implementation or mark `0.1.0` as released in advance. |

In the same PR, implement `bash scripts/test-regression.sh` and complete the case-to-test map in the existing [docs/tests.md](tests.md). Verify the documents against the imported code, schema, build definitions and tests. Keep the six links above current.

Follow [workflow selection](github.md#workflow-selection) and the [shared build procedure](flatpak.md#shared-build-procedure). Before merge, verify the PR checks and exercise `CI01` through `CI08` with simulated events, including release denials. Record the results in the PR. Verify real `dev` and preview runs when their events become available. List pending checks separately. Never promote `dev` to `main`, sign or publish to test the setup.

#### Every PR, including the first

1. Determine which documentation the change affects. **Update all affected documents in the same PR as the code, tests or configuration.** Do this without a separate request. Include user instructions, requirements, examples, diagrams and screenshots when they would otherwise become misleading.
2. Keep the affected sections current using the [source map](../AGENTS.md#source-map). Update `CHANGELOG.md` under `Unreleased` for user-visible changes, fixes and operational changes that affect installation or upgrades. Preserve published entries. Group released changes under the actual project version and date when the owner approves a release.
3. Check relative links, file paths and examples. Run the mandatory full suite and distinguish verified results from pending ones. A behavior change requires regression coverage. Keep the docs consistent with the decision and record any implementation gap explicitly.
4. In the PR description, name the documents updated and checks run. If no documentation is affected, give a specific reason. Do not merge a PR with missing required documentation or defer the update to a later PR.

### Flatpak is the primary delivery format

**GitHub Actions builds all distributable packages.** Keep [testing, previews and releases](github.md#workflow-selection) in three separate workflows. Use one shared [packaging procedure](flatpak.md) for previews and releases. Keep existing secondary packaging where practical.

- `tests.yml` runs the complete regression suite on every PR revision and every push to `dev`. A routine merge needs no new bundle. Never skip a test because a package is unnecessary.
- `flatpak-preview.yml` runs automatically for packaging or relevant dependency changes integrated into `dev`. The primary Codex coordinator or owner also requests it on demand, when a feature is ready for user testing, or for a beta or release candidate. Build from the tested `dev` SHA. Keep all previews, including RCs, in Actions artifacts only.
- `flatpak-release.yml` runs only on the owner's authorization for the exact approved `main` SHA and version. Repeat the full suite, build, verify, sign and publish through the protected release process. Codex cannot authorize, trigger or publish a release.
- Deliver one installable `.flatpak` per architecture (`x86_64` and `aarch64`), with `SHA256SUMS` and `BUILD-INFO.txt`. Verify each package before upload. Report the SHA, version, run URL, artifact links and results for installation, startup and hardware separately. The primary desktop test target is Fedora Atomic x86_64.
- Use [local reproduction](flatpak.md#3-local-diagnostics) only for an explicitly requested diagnostic or to investigate a packaging failure. Routine development and full regression must work without Flatpak Builder on the development host. Local outputs never qualify for distribution.
