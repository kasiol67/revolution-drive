# Revolution Drive

These instructions apply to the entire Revolution Drive repository. Revolution Drive is an independently developed Google Drive client for Linux.

## Sources of Truth

**MANDATORY for the coordinator and every subagent.** Before editing or reviewing, identify the question you need to answer. Follow the [lazy loading rules](#lazy-loading-and-context-management) and consult only the relevant rows and sections. Keep three kinds of evidence separate.

- **Expected behavior** comes from the owner's approved decisions and the requirements for that area.
- **Implemented behavior** comes from the current Revolution Drive working tree, including local changes.
- **Verified behavior** is limited to what was actually observed on the identified revision, working tree or build. Mark missing evidence as unverified.

### Source map

| Question | Authoritative source and scope |
| --- | --- |
| What must the release deliver? | [docs/requirements.md](docs/requirements.md) defines scope and acceptance criteria. |
| How must sync, conflicts, exclusions and document conversion work? | [docs/synchronization.md](docs/synchronization.md) defines file behavior. The [Trash rule](#google-drive-deletions-must-always-use-trash) applies to every code path. |
| How does Mirror recovery handle a replaced local file? | The [atomic save guide](docs/atomic-save-recovery.md) governs evidence, queued edits, one review and the approval boundary. |
| Which temporary files can sync? | The [temporary file guide](docs/temporary-files.md) governs defaults, patterns, rename handling and protected data. |
| Which additional checks cover phase 3.2.2? | Use the [phase 3.2.2 matrix](docs/phase-3.2.2-tests.md) and [full test procedure](docs/tests.md#run-after-every-change). |
| Capturing, publishing, deduplicating, pruning or restoring history? | [docs/versioning.md](docs/versioning.md) governs archive ownership, local staging and verification. |
| Observing or authorizing changes, retries, alerts or resumption? | [docs/mass-change-protection.md](docs/mass-change-protection.md) governs global detection, delay and review. |
| Opening, migrating, validating, backing up, restoring or rebuilding SQLite? | [docs/sqlite-recovery.md](docs/sqlite-recovery.md) governs storage, identity, incidents, comparison and approval. |
| Should we rely on an existing mechanism or add custom code? | Apply [the reuse rule](#prefer-native-and-established-mechanisms). For SQLite, compare [the database design](docs/database.md), [journal requirements](docs/operation-journal.md), the actual build and the relevant upstream documentation. |
| Which phase 3.2.3 journal rules apply? | Read [format 2 and J7](docs/journal-v2.md) with the relevant operation journal sections. |
| When can a range leave active verification? | Use [recovery points and retention](docs/recovery-points.md) for precise coverage, automatic protection, storage and diagnosis. |
| Which ID protects a new upload? | Follow [Drive creation identity](docs/drive-upload-identity.md) for demand, quota scope, uncertain replies and restoration. |
| How do we prove phase 3.2.3? | Apply the matching rows of the [acceptance matrix](docs/phase-3.2.3-tests.md) and the [complete suite](docs/tests.md#run-after-every-change). |
| What proves the state between backups? | [docs/operation-journal.md](docs/operation-journal.md) governs segmented binary evidence, counters, commit order, retention and reconciliation. |
| How can someone diagnose a problem and approve recovery? | [docs/diagnostics.md](docs/diagnostics.md) governs GUI access, individual review, all entry points and local report privacy. |
| How do we verify phase 3.2? | Use the applicable [recovery scenarios](docs/recovery-tests.md) and [full test procedure](docs/tests.md#run-after-every-change). |
| Allocating, staging, moving or reclaiming data, handling pressure or clearing pauses? | [docs/storage-management.md](docs/storage-management.md) governs reservations, protected data and independent restrictions. |
| Which upload retries and alerts apply? | Read [upload retries](docs/synchronization.md#upload-retries) and [notifications and tray behavior](docs/interface.md#notifications-and-system-tray-behavior). |
| How do we handle a lost profile? | Follow the [startup decision](docs/sqlite-recovery.md#startup-decision), [new locations](docs/sqlite-recovery.md#when-no-backup-is-usable) and [combined review](docs/sqlite-recovery.md#review-and-resume). |
| What should users see and be told? | [docs/interface.md](docs/interface.md) defines interaction and required explanations. Consult only the affected mockups. |
| How are languages and translations managed? | [docs/localization.md](docs/localization.md) defines selection and fallback. Use `crates/i18n/locales/en-US/main.ftl` for reference IDs and the matching locale catalog for wording. |
| Which safeguards and permissions apply? | This file governs [credentials](#login-data-and-local-storage), [release ownership](#development-and-release-ownership), mandatory tests and delegation. |
| What does the application currently implement? | Inspect the relevant Rust sources, entry points, configuration and build definitions in this checkout. Trace the actual call path. |
| How are components organized? | [docs/architecture.md](docs/architecture.md) maps components and dependencies. Verify the map against the current workspace and entry points. |
| What schema is intended and what is present? | [docs/database.md](docs/database.md) records the intended schema. Check migrations and inspect a disposable database initialized by those migrations for the actual schema. |
| Which checks are required and which passed? | [docs/tests.md](docs/tests.md) defines procedures and case IDs. Routine runs require no reread. Use the actual runner, executed case list and current run report for results. Record manual Google login separately. |
| How are branches, PRs and CI managed? | [docs/github.md](docs/github.md) defines the process. Inspect the relevant workflow definitions and the run for the exact commit to establish what ran. |
| How is a Flatpak built and verified? | [docs/flatpak.md](docs/flatpak.md) defines the shared build and verification procedure. [docs/github.md](docs/github.md#workflow-selection) determines when to build. Check the actual SHA and artifacts. |
| Which models and reasoning levels are configured? | [.codex/config.toml](.codex/config.toml) sets project defaults. The matching `.codex/agents/<role>.toml` defines each specialist's instructions and settings. |
| Which changes have shipped? | [CHANGELOG.md](CHANGELOG.md) records history. Confirm releases against owner-approved tags and artifacts. Entries under `Unreleased` are pending. |
| Which repository is authoritative? | [kasiol67/revolution-drive](https://github.com/kasiol67/revolution-drive) |

### Using the sources

- Before implementing, locate existing or partial solutions in this repository. Verify symbols, paths and dependencies directly. Reuse compatible mechanisms and avoid duplicate logic. Treat earlier sessions and the one-time Next GDrive 1.0.3 import as historical context.
- Codex and each affected specialist, tester and reviewer must read the rules and relevant sections in every matching row before design, changes, tests or review, including related UI, localization, packaging and documentation. Report gaps. Never invent file paths, schema details or results. When delegating, provide the relevant paths, sections or case IDs.

### Resolving conflicts between sources

1. Apply the owner's latest explicit decision within the scope it changes. Preserve all other requirements and safeguards. A proposal, mockup, existing implementation or passing test cannot authorize a policy change.
2. If the requirement is clear and the implementation disagrees, report the discrepancy and its impact. Reproduce the defect, correct the implementation and add or correct regression coverage. Keep the approved requirement intact. Run the full suite after every change.
3. If a technical description is stale, verify the code and update the description in the same PR. Record any remaining implementation gap. Never rewrite a functional requirement or weaken a test to make the current code appear correct.
4. If approved sources conflict and intent remains unclear, pause the affected operation, preserve user data and continue independent work. Give the owner both references, the potential consequences and a recommendation. Ask for the missing decision before proceeding.

**Example.** A confirmed local deletion of a synchronized file moves the mapped Drive item to Trash (`TR01`). Excluding a Mirror folder removes only safe local copies and must cause zero Drive changes, even after restart (`EX01`, `EX02`). A test that accepts a Trash request during exclusion must be corrected alongside the defect. See [Trash, exclusions and recovery](docs/tests.md#trash-exclusions-and-recovery).

## Mandatory Rules

Apply all rules below together. The decision to build a Flatpak never changes the scope or frequency of regression testing.

### Repository identity and scope

- **Codex MUST work exclusively in the `kasiol67/revolution-drive` repository.**
- Canonical repository: https://github.com/kasiol67/revolution-drive
- Before edits or Git operations, inspect all local `origin` fetch and push URLs without network access. Accept SSH or HTTPS URL syntax only as repository identity. Never print embedded credentials or probe either transport.
- If the repository identity cannot be verified or differs from the expected repository, stop and notify the owner.
- Apply this restriction to all subagents and GitHub operations.

### GitHub plugin required for remote work

- **From the first remote operation, Codex and its subagents MUST use only the installed GitHub plugin for GitHub reads and authorized writes.** Follow [the handoff procedure](docs/github.md#codex-remote-operations). Local Git is for offline work. Do not try HTTPS or SSH Git transport, a dry-run push, `gh`, direct API calls or alternative credentials, even when the plugin lacks an operation.
- If unavailable, identify the missing capability, preserve local work and continue independent local checks. Never infer remote success. All existing scope, review and branch restrictions apply. This instruction governs Codex sessions, leaving the owner's tools and GitHub Actions unchanged.

### Run the full regression suite after every change

**After every change, Codex MUST run the complete automated regression suite on the exact changed working tree.** This includes code, tests, refactors, configuration, CI, packaging, translations, documentation and fixes made after a failed run. Never wait until the PR, commit or release. A new edit invalidates the previous result. A focused test is useful for diagnosis but cannot replace the full run.

- Run `bash scripts/test-regression.sh` from the repository root. If setup is incomplete, follow [the test procedure](docs/tests.md#first-setup). Never claim a missing or incomplete suite has passed.
- **Freeze writes after every edit.** This includes applying a patch, amending `AGENTS.md`, editing a role TOML, changing a test inventory, resolving a conflict or correcting a previous failure. Start or resume `integration_tests` on those exact inputs. Wait for the complete run before another edit. Record the input digest, command, counts, verdicts and unresolved gaps. Follow the [coordinator fallback](#subagent-workflow-for-revolution-drive) if the role is unavailable.
- A failure, an absent required case ID or implemented check, an unexpected skip, an unsafe environment or a stale result blocks completion and merge. Diagnose, correct and rerun the entire suite. Report the exact revision or working tree, command, counts, failures and limitations. CI must independently repeat the suite on every PR revision and every push to `dev`, without path filters or exclusions for documentation.
- Report **Regression Tests** and **Release Readiness** from the same verified [execution evidence](docs/tests.md#two-verdicts-from-one-run). Compare every implemented check, case ID and assignment with the versioned baseline. Preserve gains in coverage. Only documented functional gaps may coexist with a passing regression. A test failure takes priority. Require all automatic cases to pass for readiness. Exit 2 alone proves neither result.
- Include Draft PRs. Keep the required GitHub Actions job named **Full regression** on both protected branches. Always evaluate it after both checks, even on failure. Require both successes on the same checkout and report for this run attempt. Never cancel an earlier regression or reuse PR results for a package.
- Automate all file operations using isolated temporary files and a simulated Drive. **Real Google login is a manual developer test only.** Codex and CI must never sign in to a real Google account, use an existing session, or access real Drive data. Keep manual and hardware results separate from the automated verdict. Use simulated archive, clock, capacity and mount faults. Never use a real NAS or fill a host disk. Report real CIFS, FUSE and installed Flatpak evidence separately.
- Run all packaging input checks, including `PK01`, even when no bundle is due. Apply the additional [bundle checks](docs/tests.md#additional-checks-for-built-packages) to every package actually produced. A missing required package blocks delivery.

### Prefer native and established mechanisms

- **MANDATORY before designing or adding custom mechanisms.** Check existing project services, relevant native facilities and maintained libraries. For storage, assess the SQLite version and features available through the locked Rust dependencies and the intended Flatpak build first. Prefer the simplest supported solution that satisfies the approved behavior.
- For a new or duplicated mechanism, document the alternatives considered, evidence, the exact unmet requirement and why the proposed amount of custom code is necessary. Limit custom code to that gap. Do not duplicate database functionality already meeting the requirement or enable optional features without a demonstrated need.
- Preserve independent evidence for external effects, durability, integrity checks, recovery, privacy and every existing hold. A change to detection timing or recovery guarantees needs an explicit owner decision. An analysis authorizes no implementation. For analysis-only assignments, document defects and candidate fixes within the authorized scope.
- The [full regression rule](#run-the-full-regression-suite-after-every-change) applies after every repository change, including this file, documentation, subagent TOML and corrections. Keep the exact inputs frozen through the end of the run.

### Repository language and localization

- **Write all code and documentation in English, regardless of the chat language.** Reply to the user in their language. Use English for identifiers, comments, tests, scripts, configuration, agent instructions, commits and PRs. Keep translated text in localization resources. Preserve proper names, original data and multilingual test fixtures.
- **Use Fluent for all user-facing text** in the GUI, CLI, notifications, errors and accessibility labels. Follow [localization](docs/localization.md). Keep all shipped catalogs complete, including `en-US`, `pl`, `es` and `pt-BR`, discover languages automatically and default to the system language with a persistent user override and English fallback.
- Update affected catalogs in the same PR. Keep action IDs, stored state and sync decisions independent of wording. Include [LC01 through LC08](docs/tests.md#localization-tests) in the full suite after every change, including a one-line translation.

### GUI access and diagnostic privacy

- **Every user-facing feature MUST be operable through the graphical interface.** Include setup, settings, maintenance, recovery, diagnostics, history and report export. Never require terminal commands, manual file edits or database manipulation. Keep the CLI for advanced use and automation. Developer-only tools may remain command-line only. Apply identical safety, authorization and validation to every entry point.
- Use plain language, explain consequences before action and put technical codes behind expandable details. Provide keyboard and accessible alternatives. Include automated GUI behavior checks and all shipped Fluent catalogs for every new user workflow.
- Keep [Diagnostics](docs/diagnostics.md) available during database or sync failures wherever safe. Present six sections, readable events and a local, previewed, allowlisted ZIP with a human summary and JSON. Omit real identities, paths, private values and raw files. Never transmit automatically. Protect journal evidence independently of visible activity history.

### Journal and recovery approval

- **Use a local, independent, versioned, segmented binary [operation journal](docs/operation-journal.md) in addition to SQLite WAL, the durable queue and verified backups.** Track technical and sync generations separately. Journal attempts before effects and retain outcomes, identities, decision evidence, retry budgets and all ranges required by retained snapshots. Stop affected effects on unverified persistence. No credentials, sessions or file contents in records.
- An older verified snapshot is a recovery source. Account for the interval, preserve existing accounts and roots, compare in isolation and support a new search even with a candidate selected. A gap alone never permits a reset. Never infer a harmless poll from a counter or matching files, replay a request blindly, or reconstruct from a journal alone after total loss.
- **No recovery release without a complete, explicitly reviewed, current report, zero unresolved blockers and a separate deliberate approval.** Require inspection and durable decisions on every flagged file, including exact reviewed groups. Deferred, skipped, hidden or unsaved outstanding items still block. Zero differences still require review and approval. Revalidate before activation and dispatch. Enforce this in the service across GUI, tray, CLI, D-Bus, notifications, jobs, retries, restarts and headless operation. No automatic acknowledgment or waiver. Never clear another hold.
- Apply the [phase 3.2 checks](docs/recovery-tests.md) through the existing case map. Preserve every earlier case, assignment and Rust check. Run the entire regression suite after every change, including these instructions and subagent definitions.

### Phase 3.2.3 data protection and upload identity

- **MANDATORY.** Apply [journal v2](docs/journal-v2.md) to new writes. Read legacy v1 safely. Append multiple independently durable transactions per file. Keep WAL FULL and current authority checks, including independent proof before each effect. Only verified, covered archive bytes may have delayed detection. Check all active dependencies before protected actions. Complete archive checks at exclusive startup and every 15 minutes. Hold on damage, uncertainty or overdue verification.
- **Automate database protection.** Use [verified recovery points](docs/recovery-points.md). Separate rotation, active coverage and retirement. Never expose manual database backup creation, deletion, scheduling or retention controls. Protect existing manual copies. Keep accessible diagnosis, per-file decisions and explicit recovery approval even at zero differences. No quota or cleanup threshold releases protected evidence.
- **Bind every supported create before sending.** Use [Drive creation identity](docs/drive-upload-identity.md) in Mirror and Stream. Generate IDs dynamically in account-scoped groups of at most 100. Persist the original binding in SQLite and the independent journal before a create. Never substitute a second ID, fall back to an ID-less supported create or replay an uncertain effect. Preserve the shared three-round budget and quota deadlines across workers, restart and restore.
- **Run every test after every change.** Add the [phase 3.2.3 checks](docs/phase-3.2.3-tests.md) without losing earlier coverage. After each edit, including instructions, TOML, tests, documentation and fixes, freeze all writes and run `bash scripts/test-regression.sh` on those exact inputs. Wait for the complete result before the next edit. No smaller check or performance experiment substitutes.

### Atomic saves and temporary files

- **Reuse existing mechanisms first.** Trace the shared service, journal, comparison, review, filters and worker before adding state or UI. Keep the smallest change that preserves the safety evidence. Do not build editor integrations, lock polling, a parallel filesystem, a second scheduler or a second recovery workflow.
- Apply [atomic-save recovery](docs/atomic-save-recovery.md) to verified regular Mirror pairs. Distinguish the old mapping, the actual source at enqueue and the current observation. Never relax checks globally, auto-pair by path or silently retire uncertain work. One proven difference gets one decision. Retain every independent blocker, explicit review and separate approval even at zero differences.
- Keep [temporary file sync](docs/temporary-files.md) off by default. Share classification across Mirror and Stream. Protect internal data unconditionally. Re-evaluate the final name of a replacement. A filter change never implies deletion. Keep folder deselection and Trash-only deletion separate.
- Extend [the 3.2.2 checks](docs/phase-3.2.2-tests.md) with executable evidence. Preserve the in-place controls, post-enqueue and post-approval refusals, coverage inventory, existing release gates and all mandatory full runs.

### Lazy Loading and Context Management

Always apply this `AGENTS.md` and any applicable instructions for the paths you work on. **Load other documentation only when the task requires it.** A link is a reference, never a request to open every linked file.

- Start with the task, changed paths and targeted searches. Read only the relevant headings, sections or code ranges. Expand to related files only when needed to understand dependencies, risks or failures. Avoid repository-wide reviews unless the task calls for one.
- Reuse unchanged material already available in the current context. Reopen only the necessary portions if the file changed, the context is missing or the earlier excerpt is insufficient.
- Run the full command above directly. Follow [local regression reporting](docs/tests.md#local-regression-reporting). Keep full evidence private and pass concise results between roles. **Lazy loading never reduces test coverage or frequency.** Expand relevant evidence whenever a check, review or decision requires it.

### Plan and verify one change at a time

- Plan one behavior or policy change per patch. Include its required tests, inventories, translations and documentation together where applicable. Check the proposed patch before applying it. Never bundle unrelated work or defer regression across separate edits. Every application or subsequent correction immediately triggers the full suite. Preserve required index and revision checks. Never repeat an unchanged valid run just to obtain a summary. Rerun whenever required by policy, changed inputs, invalid evidence or a demonstrated reliability issue.
- Resolve in-scope defects. Report unrelated ideas once for later consideration. Escalate any blocking risk or conflicting requirement under the existing rules. Avoid new benchmarks, features or reports outside the agreed scope.
- While inputs are frozen, use spare time for read-only analysis. Keep the single writer paused through validation. Give agents a focused question and evidence references. For long tasks, maintain a short private POSTEP-PL.md outside Git. Update it after each run or review with the verified input, decision, blocker and next action. Link detailed records instead of repeating them.

### Subagent workflow for Revolution Drive

This section applies to the primary Codex thread. Subagents follow their assigned role and the shared project rules. Only the primary thread delegates. Use the role names and explicit model and reasoning settings in `.codex/agents/*.toml`. The project defaults for the coordinator are in [.codex/config.toml](.codex/config.toml). Do not start another coordinator or recursively spawn agents.

1. For every task that will modify the repository, including changes to docs, CI, packaging or tests, explicitly spawn `impact_analysis` before the first edit. Wait for its scope, acceptance criteria, risk flags and relevant sources. Reassess if the scope changes. For questions and read-only analysis, delegate only when useful.
2. Select the affected specialists below. Give each a question, relevant source paths, ownership boundaries, expected evidence and a stop condition. Read only the needed sections. Keep up to three subagent threads open at once. Close completed threads to free capacity. Parallelize analysis. Assign a single active writer for the shared working tree. The primary thread may implement simple changes itself.
3. After each edit, freeze all writes and explicitly resume the same `integration_tests` agent when available with current instructions. Otherwise spawn it afresh. Require a new complete run on the exact current inputs. Never reuse results. Follow the [local build and reporting procedure](docs/tests.md#local-regression-reporting). Wait for verification before the next edit. Route defects to the writer. New coverage belongs to the writer or coordinator, separate from independent validation. Follow the first-setup procedure when checks are missing. Never declare a missing or incomplete suite successful.
4. Reserve full final reviews for a candidate that meets the task criteria. Collect related issues in one review, use focused analysis during development and never suppress a blocker. For the final candidate, explicitly spawn a fresh independent `contract_review` and any required fresh `security` review. Give each the task, governing requirements, base and full candidate diff or paths. Run them alongside the final regression on identical frozen inputs when capacity and independence permit. Wait for every result. After a correction repeat full regression and renew all required final reviews on the corrected candidate.
5. The coordinator verifies results, resolves disagreements against approved requirements, checks affected documentation and reports the tested revision, agents used, decisions, remaining risks and evidence. A failed or missing required review, incomplete test run or stale result blocks completion and merge. If the test agent cannot run, the coordinator must still run the full suite safely, disclose the missing role and retry that role when available. Report any unavailable role, model or reasoning level. Do not silently substitute models or claim an unperformed review.
6. CI independently runs the full suite on every PR revision and every push to `dev`. The owner or the coordinator may request a preview. Subagents report the need to the coordinator. Follow the [Flatpak policy](#flatpak-is-the-primary-delivery-format). Only the owner promotes to `main` and authorizes public releases. Real Google login is a separate manual developer test. Codex and CI must never access a real account.

#### Specialist selection

Use the following roles when their scope is affected. For overlapping scopes, sequence work so each path has a single owner. Reviewers never edit project inputs.

| Agent | Trigger |
| --- | --- |
| `sync_engine` | Reconciliation, conflicts, duplicates, exclusions, deletions or queue recovery, incident handling or guarded dispatch |
| `google_drive_api` | Drive adapter, OAuth, account tokens, native document import or export, read-only comparison or uncertain outcomes |
| `database` | Persistent state, identity mapping, schema, migrations, backup, segmented journal, recovery or history indexes |
| `filesystem` | File events, FUSE, offline pins, cache, archive, storage reservations, staging, cleanup or mount failures |
| `gui` | GTK4, libadwaita, diagnostics, recovery review, actions, layout, notifications, Fluent, locale selection or translation changes |
| `flatpak` | Manifest, permissions, dependencies, embedded catalogs, shared packaging procedure, bundle verification and packaging diagnostics |
| `github_ci` | Regression triggers, catalog validation, conditional previews, release gates, signing permissions and artifacts |
| `security` | Mandatory before risky edits and again on the final candidate for data loss, overwrites, deletion, exclusion, migrations affecting user data, account isolation, credentials, permissions, trust boundaries or release controls |

Apply the [conflict resolution rules](#resolving-conflicts-between-sources) whenever a subagent reports inconsistent requirements, code or test results.

### Project origin and scope

- **Import Next GDrive 1.0.3 once.** Follow the one-time setup in [docs/github.md](docs/github.md). If this repository already contains that import, continue from its own history. Preserve the source attribution, copyright notices and license.
- **Develop Revolution Drive independently from then on.** Use this repository's code, approved requirements, tests and build definitions. Never synchronize the two repositories. Do not fetch later Next GDrive releases, merge or rebase onto its branches, cherry-pick its changes or apply a patch series over a fresh download. Do not configure automation for any of these operations.
- Maintain dependencies and build tools as part of Revolution Drive. Fix problems here and cover them with tests. The imported version identifies the source of the initial code only. Revolution Drive has its own version numbers, roadmap and release process.

### Development and release ownership

- The first public version is **0.1.0**. Deliver the entire agreed feature set in that release, including files on demand. Work incrementally on development branches. Report any gaps and keep the release pending until the agreed scope is met.
- Within this repository, Codex may manage development work, configure CI, create branches, open and review pull requests, resolve Git conflicts, merge passing PRs into `dev` and prepare test builds. Start ordinary work from `dev` and target `dev` in pull requests.
- **GitHub protections are owner-managed and read-only for Codex and all subagents.** The owner has configured the branch rules, required tests and `production`. Follow [read-only verification](docs/github.md#repository-protection). Never alter, bypass or weaken these settings, change exceptions or approve deployments. Report discrepancies and missing evidence to the owner. Run the full suite after every change, including local policy and documentation edits.
- Both `dev` and `main` require PRs, resolved conversations, an up-to-date branch and a successful `Full regression` check from GitHub Actions. Never push directly to either branch, force push or delete either branch. Respect the separate update restriction on `main`. Only the owner may approve `production` and only the branch `main` may deploy there. Workflow files alone cannot prove enforcement.
- **Only the repository owner promotes `dev` to `main`.** Never write to `main`, complete or auto-merge a PR into it, bypass the owner's protection, or trigger a public release on the owner's behalf. A test build from `dev` must stay separate from the public release.
- Keep proposals separate from approved requirements.

### Documentation is part of every change

#### First development PR

**In the first development PR targeting `dev`, Codex MUST create and implement all three GitHub Actions workflows and complete all three documents listed below.** Include all six files in the resulting tree. If a file already exists, inspect it, adapt it to Revolution Drive and preserve useful history. Do not merge this PR with missing files, placeholders, disabled jobs or work deferred to a later PR.

| Path from repository root | Required content |
| --- | --- |
| [`.github/workflows/tests.yml`](.github/workflows/tests.yml) | Run the complete regression suite on every PR revision and every push to `dev` without path filters. Only a trusted `dev` push with successful **Full regression** may trigger an automatic preview when packaging inputs warrant it. |
| [`.github/workflows/flatpak-preview.yml`](.github/workflows/flatpak-preview.yml) | Accept the conditional call from `tests.yml` and validated manual requests for `dev`, `beta` or `rc`. Require a fresh full PASS on the exact `dev` SHA for every dispatch. Deliver verified Actions artifacts only. |
| [`.github/workflows/flatpak-release.yml`](.github/workflows/flatpak-release.yml) | Require the owner's manual authorization for an exact `main` SHA and stable version. Repeat regression, build and verify before protected signing and publication. Codex must never trigger a public release. |
| [`docs/architecture.md`](docs/architecture.md) | Map actual Rust crates and entry points to their responsibilities. Trace one sync operation through the GUI or CLI, worker, storage and Drive API. Describe account isolation and the Mirror and Stream paths. |
| [`docs/database.md`](docs/database.md) | Document the storage engine, schema and migration locations, tables, keys, relationships and indexes. Explain account and Drive ID mappings, duplicate names, pending work, upgrades and recovery. Flag any gaps between the schema and intended behavior. |
| [`CHANGELOG.md`](CHANGELOG.md) | Keep this file at the repository root. Start a Revolution Drive `Unreleased` section for changes made since the initial import. Record the source version as provenance. Do not list features as delivered before implementation or mark `0.1.0` as released in advance. |

In the same PR, implement `bash scripts/test-regression.sh` and complete the case-to-test map in the existing [docs/tests.md](docs/tests.md). Verify the documents against the imported code, schema, build definitions and tests. Keep the six links above current.

Follow [workflow selection](docs/github.md#workflow-selection) and the [shared build procedure](docs/flatpak.md#shared-build-procedure). Before merge, verify the PR checks and exercise `CI01` through `CI08` with simulated events, including release denials. Record the results in the PR. Verify real `dev` and preview runs when their events become available. List pending checks separately. Never promote `dev` to `main`, sign or publish to test the setup.

#### Every PR, including the first

1. Determine which documentation the change affects. **Update all affected documents in the same PR as the code, tests or configuration.** Do this without a separate request. Include user instructions, requirements, examples, diagrams and screenshots when they would otherwise become misleading.
2. Keep the affected sections current using the [source map](#source-map). Update `CHANGELOG.md` under `Unreleased` for user-visible changes, fixes and operational changes that affect installation or upgrades. Preserve published entries. Group released changes under the actual project version and date when the owner approves a release.
3. Check relative links, file paths and examples. Run the mandatory full suite and distinguish verified results from pending ones. A behavior change requires regression coverage. Keep the docs consistent with the decision and record any implementation gap explicitly.
4. In the PR description, name the documents updated and checks run. If no documentation is affected, give a specific reason. Do not merge a PR with missing required documentation or defer the update to a later PR.

### Login data and local storage

**No Google credentials in code or packages.** This rule covers development, tests, CI, previews and public releases. It applies to both an application OAuth client and a user-supplied one.

- Never include an actual client ID, client secret, API key, credential JSON, password, authorization code, access token, refresh token or session cookie in source, fixtures, Git history, build settings, generated code, binaries, caches or artifacts. Never inject them during a build, including through CI secrets. Omit sensitive values from logs, errors, crash reports, screenshots and PRs. Never ask a developer to send these values to Codex.
- Load a desktop OAuth configuration only at runtime after installation. Support local JSON import and manual entry. A default profile must already exist in the user's protected storage. If none exists, show setup. Use the system browser with PKCE and validate the authorization response. Never collect the user's Google password.
- Store persistent login data encrypted in the current user's private home directory. For Flatpak, use `$XDG_DATA_HOME/credentials/` inside the sandbox, normally `~/.var/app/<APP_ID>/data/credentials/`. Use an established secure storage library backed by the desktop keyring through the Secret portal. Keep encryption keys out of the application files. Use owner-only permissions (`0700` directories, `0600` files). Separate accounts by internal ID and keep this storage outside every sync root.
- Keep short-lived access tokens and one-time authorization data in memory only. Store the minimum needed for reauthorization. Never persist plaintext credentials in settings, database rows, temporary files or copies of imported JSON. Leave the user's original import file untouched. If secure storage is unavailable or locked, pause affected access, offer retry and never fall back to plaintext. On disconnect, clear that account's local credentials and session without affecting other accounts.
- Apply the [Flatpak checks](docs/flatpak.md#credential-checks-before-distribution) before any package is shared. Block a change that bypasses these rules.

### Flatpak is the primary delivery format

**GitHub Actions builds all distributable packages.** Keep [testing, previews and releases](docs/github.md#workflow-selection) in three separate workflows. Use one shared [packaging procedure](docs/flatpak.md) for previews and releases. Keep existing secondary packaging where practical.

- `tests.yml` runs the complete regression suite on every PR revision and every push to `dev`. A routine merge needs no new bundle. Never skip a test because a package is unnecessary.
- `flatpak-preview.yml` runs automatically for packaging or relevant dependency changes integrated into `dev`. The coordinator or owner also requests it on demand, when a feature is ready for user testing, or for a beta or release candidate. Build from the tested `dev` SHA. Keep all previews, including RCs, in Actions artifacts only.
- `flatpak-release.yml` runs only on the owner's authorization for the exact approved `main` SHA and version. Repeat the full suite, build, verify, sign and publish through the protected release process. Codex cannot authorize, trigger or publish a release.
- Deliver one installable `.flatpak` per architecture (`x86_64` and `aarch64`), with `SHA256SUMS` and `BUILD-INFO.txt`. Verify each package before upload. Report the SHA, version, run URL, artifact links and results for installation, startup and hardware separately. The primary desktop test target is Fedora Atomic x86_64.
- Use [local reproduction](docs/flatpak.md#3-local-diagnostics) only for an explicitly requested diagnostic or to investigate a packaging failure. Routine development and full regression must work without Flatpak Builder on the development host. Local outputs never qualify for distribution.

### Google Drive deletions must always use Trash

**Never permanently delete any Google Drive file or folder. Never empty Google Drive Trash.** Apply this rule to every account, My Drive and shared drives, in Mirror and Stream modes, through the GUI, CLI, background worker, retries, recovery, cleanup and bulk operations. No preference, force flag, confirmation dialog or error handler may bypass it.

1. Propagate a confirmed local deletion of a synchronized item by moving the matching remote item to Google Drive Trash. Resolve the original account and stable Drive file ID from the sync mapping. Never choose a target by name, numbered suffix or path alone. Never follow a Drive shortcut to delete its target. A generated local representation of a Google document is a different case. Verify its mapping and explain any effect on the original before propagating a deletion.
2. Use Drive API v3 `files.update` with `{"trashed": true}` for that ID. Include `supportsAllDrives=true` for shared drives. For a folder, trash the mapped folder without enumerating its contents for deletion. Confirm the result before reporting success.
3. Forbid `files.delete`, `files.emptyTrash`, equivalent HTTP DELETE requests, library wrappers that permanently erase items, and any fallback that bypasses Trash. A permission to delete permanently never substitutes for permission to trash.
4. If the mapping is ambiguous, the wrong account is active for the request, or trashing is denied, leave the remote item alone. Keep the mapping and show an actionable, account-specific problem. On timeout, check the original ID before retrying. Do not retry blindly after a restore or a new conflicting edit. If the item is already in Trash, finish without another mutation.
5. A missing path alone is insufficient evidence of deletion. Account removal, exclusion, unmounting, cache eviction, loss of access, an incomplete scan and a missing database must never generate remote trash operations. Preserve safeguards against accidental mass removal. If the state is uncertain, pause the affected operation for review.

### Durable state and protection of user data

These are approved 0.1.0 requirements. Use the linked procedures and report incomplete paths. Apply them to Mirror and Stream in both directions across all accounts, clients, workers, retries, maintenance and restarts.

- [SQLite recovery](docs/sqlite-recovery.md) requires verified local, private application storage for **every** database, sidecar, temporary file, migration, backup and recovery copy. Keep SQLite temporaries there or in memory. Verify actual mounts and aliases before access, including in Flatpak. Reject remote, overlapping or uncertain paths. Never silently relocate or create replacement state. Check installation and independent safety records before opening services. An empty state requires verified first setup or explicit, isolated reconfiguration after confirmed loss with no usable backup.
- Keep authoritative mappings, cursors, stable names, conflicts and the durable queue in `state.sqlite3`. Preserve identity before rebuilding Stream metadata in `drive-index.sqlite3`. Reserve `versions.sqlite3` for the local history index. Validate structures and logical ownership, version schemas independently, refuse unknown or newer layouts and test transactional migrations on a copy after verified Online Backup. Serialize maintenance, retain verified generations and protect originals with matching sidecars.
- Journal intent and dependencies before mutation. Keep the original account, drive, stable identity, operation, revision, staged bytes and version evidence. Confirm outcomes and mapping changes atomically. Reconcile interrupted or uncertain operations before bounded retries. Hold ambiguity and preserve both sides. Never replay a stale plan, infer deletion from lost state or include credentials, contents or session URLs in diagnostics.
- Confirmed loss or corruption of authoritative state pauses all accounts before notification. Preserve evidence and automatically restore the newest verified compatible snapshot in isolation. Compare current data read-only. Only after confirmed loss of authoritative state and a complete search establishing that all applicable backups are unusable, preserve the old profile, require affected accounts to be configured again in new empty locations and never reconstruct old mappings. Distinguish this from first setup, adding accounts, access errors and index rebuilds. Require a complete, viewed, current report and deliberate approval even at zero differences. Revalidate, activate crash-safely, verify and replan. Neither storage failures nor an unrecognized schema authorize rollback. Keep index rebuilds isolated until complete validation.
- Apply the [automatic backup policy](docs/sqlite-recovery.md#automatic-backup-policy) without schedule or retention controls. Keep the human summary, interface, tests and implementation aligned. Present all recovery differences in one durable review. Preserve displaced bytes and recheck decisions before any effect.
- For each upload allow one initial attempt and three shared automatic retry or verification rounds. Verify uncertain outcomes before any resend, including manual retries. Preserve unsent bytes and never duplicate an ambiguous create. Follow [upload retries](docs/synchronization.md#upload-retries).
- Ordinary problems must never steal focus. Group native alerts and route clicks to the affected account and operation, with a persistent tray indicator and accessible in-app fallback. Respect notification settings and independent incident rules. Verify [desktop behavior](docs/interface.md#notifications-and-system-tray-behavior) on GNOME and KDE Plasma.
- [Mass change protection](docs/mass-change-protection.md) is on by default even without history. Evaluate complete batches and rolling distinct identities across accounts before dispatch. Preserve the independent deletion ratio and individual Trash checks. Enforce delay and revalidate at every write. At any limit close dispatch for all accounts **before notification**. Persist the incident outside rollback, retain pending work and block transfers, retries, cleanup, pruning and suspect publication indefinitely, even headless or after restart. Only explicit, fresh, one-use review of the exact incident revision and operations can release that batch.
- [File versioning](docs/versioning.md) is optional per account. Explain unencrypted storage before opt-in. Bind one installation and writer to one verified local or user-mounted CIFS archive. Never administer a NAS, mount a share or request network credentials. Keep SQLite and secrets out. Use immutable whole-file SHA-256 objects per account, verify bytes before reuse and preserve independent identities and events. Stage required versions durably under hidden local home storage before destructive changes. Publish the manifest last. Verify both final files at the bound destination and acknowledge durably before releasing unreferenced pending bytes. Require complete reference evidence for retention and revalidate restores.
- [Storage management](docs/storage-management.md) requires coordinated peak reservations per backing filesystem before allocation, including temporary copies, backups and required captures. Recheck capacity, quotas, reserve, ownership and revisions before extending or committing. Keep the last complete copy and all unacknowledged, pinned, staged, conflicting, pending or uncertain data with their metadata. Only reclaim proven disposable data after revalidation. Never accelerate retention, infer ownership from age or suffix, or generate sync events or Drive mutations from maintenance.
- Track recovery, mass activity, storage, manual, authentication and conflict restrictions independently. Fail closed if safety evidence or persistence fails. Clearing one never clears another. Space recovery and reconnect require fresh checks. No timeout, dismissal, ordinary Resume or settings change can grant incident approval. Preserve existing pause and Trash safeguards in every path.

### Architecture and account isolation

- Keep the existing Rust synchronization engine and GTK4/libadwaita interface stack. Reuse existing Drive adapters, storage and sync logic. Keep transfer and deletion decisions out of widgets.
- Support two-way sync, selective folders, streaming, offline access, multiple accounts, shared drives and stable local names for duplicates. Check existing behavior and regression tests in this repository before changing it.
- Show a vertical account switcher on the left with an avatar or initials per account and a separate **+** button below the accounts. Switching accounts changes the view. A queued operation stays bound to its original account and file ID.
- Use the [local login policy](#login-data-and-local-storage) for every account. Switching accounts must never reuse another account’s tokens.
- Show sync progress and distinguish errors from version conflicts. Notify the user and retain unresolved items in the application. Preserve both versions while resolution is pending. A duplicate name alone is not a version conflict.
- Keep browser shortcuts and optional exports of native Google documents. Show the same per-account preference at **initial account setup** and in **account settings**. For edited exports, offer exactly two policies with visible consequences. **Upload a separate file** creates a new DOCX for a Word export and leaves the Google document intact. **Replace Google document contents** converts the edit back into the original Drive ID, replacing the full contents for collaborators too. Warn about loss of formatting and unsupported features. Never treat a regular Office file as a linked export.
- Store the choice per account. Apply it only to genuine user edits. Check source identity, revision, conversion support and write access before replacement. If uncertain, preserve the edit and report a conflict or error. Never silently change policy or upload another copy as a retry.

### Folder selection and conflicts

- In Mirror mode, applying a folder exclusion automatically removes the synchronized local copies, including those in its subfolders. Explain the effect before applying the selection. Do not offer a keep-or-remove choice. Never change Drive contents or send cloud deletions for this cleanup. Persist the exclusion before cleanup and honor it across restarts. Protect unuploaded edits, conflicts and local-only or unrecognized items. Report any copies that could not safely be removed. Re-enabling a folder downloads missing Drive files.
- Keep deselection, temporary pause, an exclusion pattern, unpinning offline content and deleting a file distinct. A temporary pause keeps the sync history intact.
- When a folder with existing files is selected again, test for identical copies, divergent content, one-sided files and duplicate names. Do not equate name equality with identity. Preserve both sides when uncertain. See `docs/synchronization.md` for ambiguous cases.
- Present a file conflict to the user with the exact local and remote consequences of each available action before it is executed. Let the user inspect each version, keep both or decide later. Do not silently choose the newest file. Only the affected item waits unless an independent restriction applies. Git merge conflicts in development remain Codex's responsibility.
- Keep the existing Stream design in 0.1.0, including FUSE, offline pins, cache and pending uploads. The owner will evaluate its behavior after the first build. Keep the existing smoke checks and document results without redesigning this mode.

### Code Review Rules

#### Remote removal

Block any change that can bypass Trash, target an item by name alone, detach an operation from its original account, or treat an unavailable sync root as an empty one. Review retries, background paths and data migrations as carefully as interactive actions.

#### Mandatory automated safety cases

Use an isolated fake Drive service and temporary directories. Inspect outbound operations as well as final state. A forbidden request must fail the test even if the server would reject it. Do not run destructive tests against personal or production data.

| Scenario | Required outcome |
| --- | --- |
| Local file or folder removed, including a local permanent delete | Only the intended ID moves to Trash. A folder generates no child deletion requests. |
| Two files share a name and a second account has the same path | Only the mapped ID in the originating account changes. Other IDs, local names and contents remain stable. |
| Shared drive denies trashing, or the sync mapping is uncertain | No permanent removal, no false success. The issue remains visible. |
| A request times out after the server moved the item | Reconcile by ID. An already trashed item needs no second write. |
| The account is switched while a removal is queued | The original account remains the only possible target. |
| Apply a folder exclusion, then restart | Verified synced copies disappear locally. Unsynced work stays safe. Zero cloud changes, including trash requests. |
| Unmounted disk, cache eviction or incomplete scan | No remote removal requests. |
| Two accounts with opposite export preferences | Edited exports follow only the correct account policy. Retrying creates no extra copy. |
| Original document changed or conversion unsupported | Preserve the edit and the remote version. No automatic overwrite. |
| Local deletion competes with a remote edit | Preserve the remote change and surface the conflict for review. |

Codex must implement these cases and run them after every change as part of [the mandatory suite](docs/tests.md). Assert request history, file contents and saved mappings. Test recovery wherever interruption is possible.

## References

- [Google desktop OAuth](https://developers.google.com/identity/protocols/oauth2/native-app) and [credential handling](https://developers.google.com/identity/protocols/oauth2/resources/best-practices)
- [Secret portal](https://flatpak.github.io/xdg-desktop-portal/docs/doc-org.freedesktop.portal.Secret.html) and [Flatpak data paths](https://docs.flatpak.org/en/latest/sandbox-permissions.html)
- [Google Drive API — move to Trash and restore](https://developers.google.com/workspace/drive/api/guides/delete)
- [Google Drive API — permanent deletion, prohibited here](https://developers.google.com/workspace/drive/api/reference/rest/v3/files/delete)
- [Google Drive API — file capabilities](https://developers.google.com/workspace/drive/api/reference/rest/v3/files)
- See [interface mockups](docs/interface.md) for the proposed screens. Mockups are visual references. They do not decide unresolved product policies.
