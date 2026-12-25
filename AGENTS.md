# Revolution Drive

These rules cover every path, agent and tool working on Revolution Drive, an independent Linux client for Google Drive. They apply equally to Codex and Antigravity. Chat in the user's language. Write code, documentation, tests, commits and PRs in English. Keep user-facing translations in Fluent.

## Sources of Truth

Distinguish what the owner approved, what this checkout implements and what a specific run verified. Report gaps independently. A passing test, imported behavior, mockup or proposal cannot change an approved rule. Read the applicable sections before design, edits, tests or review.

### Source map

| Question | Read the matching sections |
| --- | --- |
| Who owns the task, review or release? | [Agent workflow](docs/agent-workflow.md), [GitHub](docs/github.md), [Codex configuration](.codex/config.toml), matching role or [Antigravity instructions](GEMINI.md) |
| What is in scope and what shipped? | [Requirements](docs/requirements.md), [architecture](docs/architecture.md), [changelog](CHANGELOG.md). Check source, actual entry points and approved release tags. |
| How do files sync? | [Synchronization](docs/synchronization.md), [file conflicts](docs/conflict-resolution.md), [atomic saves](docs/atomic-save-recovery.md), [temporary files](docs/temporary-files.md), [upload identity](docs/drive-upload-identity.md) |
| What protects files and space? | [Versioning](docs/versioning.md), [mass changes](docs/mass-change-protection.md), [storage](docs/storage-management.md) |
| What protects durable state? | [Database](docs/database.md), [SQLite recovery](docs/sqlite-recovery.md), [journal](docs/operation-journal.md), [format 2](docs/journal-v2.md), [recovery points](docs/recovery-points.md) |
| What do users see? | [Interface](docs/interface.md), [diagnostics](docs/diagnostics.md), [localization](docs/localization.md) and the affected Fluent resources |
| How do we prove behavior? | [Tests](docs/tests.md), [recovery cases](docs/recovery-tests.md), [3.2.2](docs/phase-3.2.2-tests.md), [3.2.3](docs/phase-3.2.3-tests.md), actual runner, case map and fresh verified evidence |
| How do we build and deliver? | [Flatpak](docs/flatpak.md), [workflow selection](docs/github.md#workflow-selection), actual workflows, commit and artifacts |

[Detailed source map](docs/agent-workflow.md#source-map) and [product safeguards](docs/agent-safeguards.md) are binding for matching work. The canonical repository is [kasiol67/revolution-drive](https://github.com/kasiol67/revolution-drive).

### Resolving conflicts between sources

Apply the latest explicit owner decision within its scope. Preserve all unrelated requirements. Reproduce implementation defects, fix them with regression coverage and correct stale technical descriptions in the same PR. Never weaken requirements to match the code. On unresolved conflict, pause the affected action, protect data, cite both rules and seek a decision. Continue independent work.

## Mandatory Rules

### Repository identity and scope

Work exclusively in `kasiol67/revolution-drive`. Verify every configured and effective origin fetch and push URL offline before changing anything. Stop on mismatch or uncertainty. Do not print credentials. Next GDrive 1.0.3 was imported once. Preserve provenance, attribution, license and history. Never resync upstream. Analysis alone authorizes no changes.

### GitHub plugin required for remote work

- Follow [the Git procedure](docs/github.md#codex-remote-operations). Use the active coordinator's installed GitHub plugin first to verify the repository, branch and exact PR state. Antigravity may use the official plugin’s own documented helper for scoped reads. A system CLI is forbidden. Only the coordinator may perform authorized remote writes through that plugin. Confirm capabilities separately for each client.
- Sole network Git exception for the coordinator: a read-only `git fetch` over public HTTPS for the verified branch of this repository, without credentials, redirects, tags or submodules. Never push via Git, pull, probe SSH, try alternate credentials or use a direct API, browser or separate CLI fallback. No force updates.
- For a plugin publication, create the commit once on GitHub from the reviewed tree and verified parent. No duplicate local commit. Require an expected-parent check, non-forced update, independent readback, fetch and full tree comparison before local alignment. Preserve dirty work and stop on drift, missing capability or uncertainty. A separate local commit is never proof of publication.
- Only one coordinator and one active writer per task and branch. Keep parallel work on independent branches and worktrees. Never share writable build caches or fixtures between concurrent runs. Handoff ends the previous writer's authority. Do not let a second agent publish or retry an uncertain operation.

### Run the full regression suite after every change

**After every edit, immediately freeze all writes and run the complete automated suite on those exact inputs from the repository root with `bash scripts/test-regression.sh`.** Include documentation, agent instructions, TOML, tests, CI, packaging, translations, fixes and conflict resolution. Wait for verification before the next change. No batching independent edits, sampling, path filters, cached outcomes or replacement by CI. Keep all required index and revision checks.

- The coordinator runs the complete suite for LOW. Assign the frozen tree to `integration_tests` for MEDIUM and HIGH. Apply [first setup](docs/tests.md#first-setup), [reporting](docs/tests.md#local-regression-reporting) and the [coordinator fallback](docs/agent-workflow.md#subagent-workflow-for-revolution-drive). Record revision, actual input digest, command, status, counts, skips, coverage, both verdicts and evidence path. Missing or stale evidence, unsafe isolation, lost coverage, unexpected skips or failures block completion. Fix defects and rerun everything after each correction.
- Keep all case IDs, assignments, Rust baselines, packaging inputs and protection checks. Exit 2 alone proves nothing. Only verified documented gaps may allow Regression Tests PASS with Release Readiness BLOCKED. Require both successes in Full regression for the same checkout, verified report, run and attempt before merging. CI must evaluate every PR revision including drafts and every push to dev. Never cancel previous runs.
- Use disposable profiles, a simulated Drive, fake OAuth, synthetic files, capacity, clocks and mounts. Never use real accounts, existing sessions, live sync data, a real NAS or a filled host disk. Only the developer tests Google sign-in manually. Report installed Flatpak, FUSE, desktop keyring and CIFS evidence separately.

### Lazy Loading and Context Management

Read applicable instructions, then only the headings and code ranges matching the question. Use the source map. Links are conditional references. Reuse unchanged context. Expand on uncertainty, failure or cross-cutting risk. Keep complete logs private outside Git. Pass concise evidence and precise pointers. Lazy reading never reduces test frequency, coverage or independent review.

### Plan and verify one change at a time

Plan a single behavior or policy change, including its related tests, documentation, catalogs and inventories. Validate the patch before applying it. Each application triggers full regression. Keep evidence for separate revisions distinct. Do not repeat valid runs merely for summaries. Avoid unrelated improvements. Follow the [planning rules](docs/agent-workflow.md#plan-and-verify-one-change-at-a-time).

### Subagent workflow for Revolution Drive

Apply [risk and staffing](docs/agent-workflow.md#risk-and-staffing) before writing and whenever scope changes. Report the highest applicable risk, why, required roles and test executor briefly. Use HIGH for uncertainty. One writer, coordinator-only delegation, at most three active subagent threads. Reviewers never edit. Required roles and evidence must be available. Follow the [execution and fallback rules](docs/agent-workflow.md#execution-and-review).

| Risk | Mandatory minimum |
| --- | --- |
| LOW | Purely cosmetic, proven behavior-neutral changes only. Coordinator may work alone and must run the full suite. |
| MEDIUM | Bounded noncritical changes. Assign affected specialists, `integration_tests` and fresh independent final `contract_review`. Add `impact_analysis` as needed. |
| HIGH | Require `impact_analysis`, affected specialists and pre-edit `security`. Assign `integration_tests`. Require fresh independent final `security` and `contract_review` on the same frozen inputs. |

Functional database changes always require HIGH and `database`. File conflict behavior always requires HIGH, `sync_engine` and independent verification of the [file conflict contract](docs/conflict-resolution.md). Include `database` for persisted choices and recovery. Critical GUI consequences and test or delivery controls are HIGH. Renew all required reviews after corrections. Preserve the approved model settings. Keep [role definitions](docs/agent-workflow.md#maintaining-roles) independent of milestones and product versions.

### Autonomous work limits

Apply [work limits](docs/agent-workflow.md#work-limits) across clients. Stop at 3 consecutive unsuccessful attempts on one issue, 5 local full suite starts per task or 60 minutes of autonomous work, whichever comes first. Reserve capacity before edits. Complete every owed full run, preserve progress, report and require explicit owner direction before further work. Never reset counters on handoff, skip checks or cancel CI to meet a limit.

### Prefer native and established mechanisms

Inspect existing services, native facilities, locked SQLite features, supported Flatpak builds and maintained libraries first. Document a specific unmet requirement and alternatives before adding custom code. Preserve independent evidence, durability, integrity and privacy. Only the owner may change detection timing or recovery guarantees.

### Development and release ownership

Use task branches targeting dev. Continue an assigned draft on its verified head. Protect dev and main with current PRs, resolved conversations and successful required checks. No direct writes, deletion or force push to protected branches. Settings, exceptions, production, promotion to main, signing and public release belong to the owner. Never bypass these controls. Obey [ownership](docs/agent-workflow.md#development-and-release-ownership).

### Documentation is part of every change

Update every affected document in the same PR. Verify relative links, commands and examples. Record applicable changes under Unreleased. List updated documents and checks in the PR or explain why no documentation changed. Preserve implementation gaps and evidence boundaries.

#### First development PR

Implement all three workflows in `.github/workflows/` (`tests.yml`, `flatpak-preview.yml`, `flatpak-release.yml`), architecture and database documentation, root changelog, full regression runner and test map. Follow the [complete first PR checklist](docs/agent-workflow.md#first-development-pr). No placeholders.

### Flatpak is the primary delivery format

Apply the [packaging rules](docs/agent-workflow.md#flatpak-is-the-primary-delivery-format). Check packaging inputs on every edit. Build bundles only under the approved conditions. Verify every produced package. Never reuse PR evidence as delivery approval.

### Login data and local storage

Apply [credential rules](docs/agent-safeguards.md#login-data-and-local-storage). Never embed credentials in code, fixtures, logs, artifacts or packages. No passwords in the app. Keep user configuration and secrets in protected local facilities with no plaintext fallback. Isolate accounts, paths and identity. Keep SQLite and its companions local.

### Google Drive deletions must always use Trash

**Never permanently delete any Google Drive file or folder. Never empty Google Drive Trash.** For confirmed local removal use only the mapped account and stable ID with Drive `files.update` and `trashed=true`. No `files.delete`, `files.emptyTrash`, shortcut target deletion, child recursion or permanent fallback. Missing roots, exclusions and cleanup never imply cloud removal. Preserve conflicts and reconcile uncertain outcomes first. Apply [all removal rules](docs/agent-safeguards.md#google-drive-deletions-must-always-use-trash).

### Durable state and protection of user data

Use [all applicable safeguards](docs/agent-safeguards.md) and the matching sources before work. Preserve every independent hold across restarts. Protect unsynced or uncertain data, identity mappings, retry budgets and archived history.

- Preserve [versioning](docs/versioning.md), [mass-change protection](docs/mass-change-protection.md) and [storage reservations](docs/storage-management.md). No cleanup of uncertain ownership. Never turn a filter change into deletion. Temporary file sync defaults off.
- Apply [SQLite recovery](docs/sqlite-recovery.md) with the independent [operation journal](docs/operation-journal.md). A snapshot alone never authorizes replay or resumption. Require current analysis, all decisions and separate explicit approval even when there are no differences. Revalidate before dispatch. Preserve other holds.
- Provide all user actions in the GUI, including [diagnostics](docs/diagnostics.md). Preserve privacy, English fallback, all shipped locales and LC01–LC08. Keep behavior independent of translated strings. Retain all [recovery tests](docs/recovery-tests.md) and subsequent matrices.

### Code Review Rules

Block permanent removal, wrong-account effects, data loss, unreviewed recovery, privacy violations and any loss of testing or release controls. Apply the [mandatory safety cases](docs/agent-safeguards.md#mandatory-automated-safety-cases). Inspect rejected requests as well as final state. Report unverified behavior explicitly.
