# Revolution Drive

These rules cover every path, agent and tool working on Revolution Drive, an independent Linux client for Google Drive. This file is the common authority for Codex, Gemini, Antigravity and all other AI agents. Preserve client-specific [GitHub authority](docs/github.md#who-can-talk-to-github). Communicate with the project owner in Polish. Use other users' languages in their chats. Write code, documentation, tests, commits and PRs in English. Keep user-facing translations in Fluent.

## Sources of Truth

Distinguish what the owner approved, what this checkout implements and what a specific run verified. Report gaps independently. A passing test, imported behavior, mockup or proposal cannot change an approved rule. Read the applicable sections before design, edits, tests or review.

### Source map

| Question | Read the matching sections |
| --- | --- |
| Who owns the task, review or release? | [Agent workflow](docs/agent-workflow.md), [code reviews](docs/agent-reviews.md), [GitHub](docs/github.md), [commit and publication authority](#commit-and-github-publication-authority), [Codex configuration](.codex/config.toml), matching role or [Antigravity instructions](GEMINI.md) |
| What is in scope and what shipped? | [Requirements](docs/requirements.md), [architecture](docs/architecture.md), [changelog](CHANGELOG.md). Check source, actual entry points and approved release tags. |
| How do files sync? | [Synchronization](docs/synchronization.md), [file conflicts](docs/conflict-resolution.md), [atomic saves](docs/atomic-save-recovery.md), [temporary files](docs/temporary-files.md), [upload identity](docs/drive-upload-identity.md) |
| What protects files and space? | [Versioning](docs/versioning.md), [mass changes](docs/mass-change-protection.md), [storage](docs/storage-management.md) |
| What protects durable state? | [Database](docs/database.md), [SQLite recovery](docs/sqlite-recovery.md), [journal](docs/operation-journal.md), [format 2](docs/journal-v2.md), [recovery points](docs/recovery-points.md) |
| What do users see? | [Interface](docs/interface.md), [diagnostics](docs/diagnostics.md), [localization](docs/localization.md) and the affected Fluent resources |
| How do we choose, run and verify checks? | [Selection](docs/test-selection.md), [limits and resume](docs/test-operations.md), [performance](docs/test-performance.md), [publication and CI](docs/test-publication.md) |
| How do we prove behavior? | [Tests](docs/tests.md), [recovery cases](docs/recovery-tests.md), [3.2.2](docs/phase-3.2.2-tests.md), [3.2.3](docs/phase-3.2.3-tests.md), actual runner, case map and fresh verified evidence |
| How do we build and deliver? | [Flatpak](docs/flatpak.md), [workflow selection](docs/github.md#workflow-selection), actual workflows, commit and artifacts |

[Detailed source map](docs/agent-workflow.md#source-map) and [product safeguards](docs/agent-safeguards.md) are binding for matching work. The canonical repository is [kasiol67/revolution-drive](https://github.com/kasiol67/revolution-drive).

### Resolving conflicts between sources

Apply the latest explicit owner decision within its scope. Preserve all unrelated requirements. Reproduce implementation defects, fix them with regression coverage and correct stale technical descriptions in the same PR. Never weaken requirements to match the code. On unresolved conflict, pause the affected action, protect data, cite both rules and seek a decision. Continue independent work.

## Mandatory Rules

### Repository identity and scope

Work exclusively in `kasiol67/revolution-drive`. Verify every configured and effective origin fetch and push URL offline before changing anything. Stop on mismatch or uncertainty. Do not print credentials. Next GDrive 1.0.3 was imported once. Preserve provenance, attribution, license and history. Never resync upstream. Analysis alone authorizes no changes.

### Commit and GitHub publication authority

Require separate explicit owner authorization for commit and for publication. Recheck the [complete candidate](docs/test-publication.md#before-commit-and-push) before each. Among AI agents, only the owner-authorized primary Codex coordinator may create project commits, publish changes to GitHub, create or update pull requests, or align local branch history with GitHub. Antigravity may implement, test, review and stage changes. Its GitHub access is strictly read-only. All subagents, including Codex subagents, lack commit and publication authority. A handoff or an APPROVE verdict never grants publication authority.

- This procedural rule leaves human Git clients, GitHub Actions, OAuth settings, plugins and owner-only `dev` to `main` / release controls unchanged.
- Disposable commits and worktrees created strictly inside isolated synthetic temporary repositories with no project link and no remotes are allowed for automated tests only.

### GitHub plugin required for remote work

- Follow [the Git procedure](docs/github.md#codex-remote-operations). Use the active client's installed GitHub plugin first to verify the repository, branch and exact PR state. Antigravity may use its official plugin’s own documented helper strictly for scoped read-only access. A system CLI is forbidden. Among AI agents, only the owner-authorized primary Codex coordinator may perform authorized remote writes through Codex's installed GitHub plugin. Confirm capabilities separately for each client.
- Sole network Git exception for the owner-authorized primary Codex coordinator: a read-only `git fetch` over public HTTPS for the verified branch of this repository, without credentials, redirects, tags or submodules. Never push via Git, pull, probe SSH, try alternate credentials or use a direct API, browser or separate CLI fallback. No force updates.
- For a plugin publication by the owner-authorized primary Codex coordinator, create the commit once on GitHub from the reviewed tree and verified parent. No duplicate local commit. Require an expected-parent check, non-forced update, independent readback, fetch and full tree comparison before local alignment. Preserve dirty work and stop on drift, missing capability or uncertainty. A separate local commit is never proof of publication.
- Only one coordinator and one active writer per task and branch. Keep parallel work on independent branches and worktrees. Never share writable build caches or fixtures between concurrent runs. Handoff ends the previous writer's authority and never transfers commit, PR, branch-alignment or GitHub publication authority to Antigravity or any subagent. Do not let a second agent publish or retry an uncertain operation.

### Verify every change

**After every edit, including corrections and input-changing index operations, freeze writes and run the [required local checks](docs/test-selection.md) once on those exact inputs.** Reserve capacity first. Use the Python planner, only raise its minimum, verify the result before the next edit and preserve evidence. Use FULL on uncertain impact. Block on unsafe execution or unverifiable inputs. Never combine unrelated edits, skip required tests, or use CI as a substitute.

- At every risk level the coordinator invokes `scripts/test_cycle.py` once per frozen obligation. Follow [repair iterations](docs/test-selection.md#repair-iterations). Use TARGETED for eligible fixes after activation. Do not add discretionary FULL runs to the repair loop. Scripts select, run, wait, detect regressions, verify and report without a language model. The `integration_tests` role is optional and diagnostic-only. Keep [setup and reporting](docs/tests.md) and the [execution rules](docs/agent-workflow.md#execution-and-review). QUICK and TARGETED report only their actual scope. Every handoff for acceptance or publication needs a verified FULL via `bash scripts/test-regression.sh`. HIGH also requires FULL first, after protected changes and on the final candidate. No partial result grants approval.
- Keep all case IDs, assignments, Rust baselines, packaging inputs and protection checks. Exit 2 alone proves nothing. Only verified documented gaps may allow Regression Tests PASS with Release Readiness BLOCKED. Require both successes in Full regression for the same checkout, verified report, run and attempt before merging. CI must evaluate every PR revision including drafts and every push to dev. Never cancel previous runs.
- Use disposable profiles, a simulated Drive, fake OAuth, synthetic files, capacity, clocks and mounts. Never use real accounts, existing sessions, live sync data, a real NAS or a filled host disk. Only the developer tests Google sign-in manually. Report installed Flatpak, FUSE, desktop keyring and CIFS evidence separately.

### Lazy Loading and Context Management

Read applicable instructions, then only the headings and code ranges matching the question. Use the source map. Links are conditional references. Reuse unchanged context. Expand on uncertainty, failure or cross-cutting risk. Keep complete logs private outside Git. Pass concise evidence and precise pointers. Lazy reading never reduces test frequency, coverage or independent review.

### Plan and verify one change at a time

Plan a single behavior or policy change, including its related tests, documentation, catalogs and inventories. Validate the patch before applying it. Each application triggers immediate verification at the required level. Keep evidence for separate revisions distinct. Do not repeat valid runs merely for summaries. Avoid unrelated improvements. Follow the [planning rules](docs/agent-workflow.md#plan-and-verify-one-change-at-a-time).

### Subagent workflow for Revolution Drive

Apply [risk and staffing](docs/agent-workflow.md#risk-and-staffing) before writing and whenever scope changes. Report the highest applicable risk, why, required roles and scripted checks briefly. Use HIGH for uncertainty. One writer, coordinator-only delegation, at most three active subagent threads. Reviewers never edit. Required roles and evidence must be available. Follow the [execution and fallback rules](docs/agent-workflow.md#execution-and-review).

| Risk | Mandatory minimum |
| --- | --- |
| LOW | Purely cosmetic, proven behavior-neutral changes only. Coordinator may work alone and must invoke the scripted cycle and read its verified result. |
| MEDIUM | Bounded noncritical changes. Assign affected specialists and independent `contract_review`. Start with a fresh full review. Allow at most three consecutive eligible incremental rounds. Add `impact_analysis` as needed. |
| HIGH | Require `impact_analysis`, affected specialists and pre-edit `security`. Require fresh independent full `security` and `contract_review` on the first and final candidate. Up to two incremental rounds may check corrections. Only a fresh full pair may approve the same frozen inputs. |

Functional database changes always require HIGH and `database`. File conflict behavior always requires HIGH, `sync_engine` and independent verification of the [file conflict contract](docs/conflict-resolution.md). Include `database` for persisted choices and recovery. Critical GUI consequences and test or delivery controls are HIGH. Invalidate prior approvals after every correction and renew reviews under the [code review rules](docs/agent-reviews.md). Preserve the approved model settings. Keep [role definitions](docs/agent-workflow.md#maintaining-roles) independent of milestones and product versions.

### Code review across clients

- Apply the [decision table](docs/agent-reviews.md#decision-table) and [full review triggers](docs/agent-reviews.md#when-a-full-review-is-required). HIGH incremental VERIFIED never means APPROVE. A successful first full round suffices. Require complete evidence and zero unresolved blockers.
- Follow the [private handoff procedure](docs/agent-reviews.md#private-state-and-handoff). Only the coordinator writes review state and may maintain the specified local task refs. All budget and test obligations survive handoff. Keep sessions independent and summaries brief.
- Preserve approvals only under the [same candidate rule](docs/agent-reviews.md#publication-of-the-same-tree). Verify every new HEAD. Only the owner-authorized primary Codex coordinator may record [publication equivalence](docs/test-publication.md). Reuse verified evidence before publication only while all inputs and conditions match. Preserve the supervised local post-publication control. Keep original receipts unchanged. Always run independent FULL in CI.

### Continuous repair and owner control

This standing rule applies to every task, client, model, restart and handoff, including Codex, Gemini and Antigravity. Approval covers all in-scope repairs, regressions, tests and reviews until verified completion or explicit STOP. Keep the same task and stable causes. Diagnose each failure with evidence. Seek independent reassessment for recurring failures and change strategy. Neither the third failure nor the third request requires a new prompt, permission, copy or task. Refresh an exhausted incremental review with FULL/FRESH and continue. Never waive a safety gate.

Time, size, local starts and FULL counts are forecasts by default. Track actual use without estimating service quotas. Honor real platform restrictions, earlier binding limits and explicit owner caps. First [assign free parent capacity](docs/test-operations.md#unit-allocations), including settled savings. Use the procedure below only for a remaining binding shortfall. Apply the latest applicable owner decision within its scope once. Retain refusals and spent permissions. Never renew a current approval. Report a denial, its source, reason and required permission. Preserve progress and continue independent permitted work. Changes of scope, dependencies, real data, commit, publication, merge and release require separate authority.

One coordinator writes in the original checkout. Specialists and reviewers are read-only. Check identity, ownership, real locks and live operations first. Leave uncertain or conflicting paths read-only. Inactive records, holds, costs and findings stay with their own tasks. Keep private [Git checkpoints](docs/test-operations.md#git-checkpoints) before editing, before long operations and at coherent boundaries. Check the aggregate diff. Preserve partial staging, untracked work and permissions. Never require routine per-file approvals or write receipts. Never discard unrelated changes or rewind history, charges or decisions. Require separate, exact single-use authority for exceptional transfer.

Report in the active Polish chat at the start, every 15 minutes including waits and unchanged intervals, promptly on significant events and at completion. Use the [report and interruption procedure](docs/agent-workflow.md#chat-and-stop). On STOP, PRZERWIJ, WSTRZYMAJ or equivalent, stop launching work immediately, notify agents, safely stop or account for operations, identify survivors and preserve both checkpoints. Never cancel remote CI. Save private Polish reports, resume instructions and a verified secret-free archive. Confirm the pause in chat. Resume only on explicit owner direction after reconciliation.

### Owner decisions on budget extensions

This procedure binds every agent when an explicit or existing binding cap is insufficient after reallocation. The owner chooses how to proceed. The coordinator handles calculations, records and resumption. Never ask the owner to supply internal identifiers, parameters, a special prompt or restart instructions.

**Stop and save first.** Apply this procedure whenever an extendable resource needs an owner decision, including active time, test time, local starts, FULL starts, insufficient capacity for the next edit or a threat to protected reserves. Keep the [75% and 90% warnings](docs/test-operations.md#ceilings). Finish safe owed checks, reconcile workers and save the exact work, history, results, counters, reservations, holds and next step. Follow [durable progress](docs/test-operations.md#durable-progress) and [record the pause and request](docs/test-operations.md#shared-cli-and-owner-extensions). Preparing an audit archive never replaces the funding choices. If a known shortfall remains, present the current saved offer even after archiving and wait for an explicit decision. Verify the checkpoint before asking. If it cannot be verified, report the problem and keep work stopped.

**Ask briefly in plain Polish.** Lead with “Praca została wstrzymana”. State what is done, why work stopped, whether progress was saved and what remains. Give a realistic remaining duration or range separately from any extra time requiring approval. Explicitly say when no extra time is needed. Show use against each relevant current limit, what is held or protected, the shortfall and a short reason for recommending option 2. Use existing records and reports. Keep IDs, generations, hashes, paths and internal names private. Omit repeated history and never convert time or starts into model quota percentages. When existing evidence suffices, run no extra agents, regressions or audits to prepare this message.

**Offer these choices in order** under “Wybierz sposób kontynuowania pracy”. Use interactive buttons when supported, otherwise a numbered list of ready replies. Also accept a custom amount in plain language. For every available choice show exact additions and resulting limits, grouping unchanged resources together. Count test time within active time and FULL within local starts. Account for work already funded and protect each remaining gate once.

1. **“Dodaj domyślny budżet”** — Use the scripted [fixed default extension](docs/test-operations.md#fixed-default-extension) of 50% of the original `SIZE_LIMITS` for this size. Round start counts up. Never compound previous grants. If this option cannot cover the full remaining scope, warn before selection and specify whether work would remain paused. Each increase requires an explicit choice.
2. **“Zatwierdź zalecany budżet LLM (rekomendowane)”** — Estimate the outstanding need from actual progress, remaining scope, measured timings, expected edits, required tests, independent reviews, closing work and reserves. Include a justified margin for further fixes. Leave sufficient limits unchanged.
3. **“Zatwierdź minimalny budżet LLM”** — Calculate the smallest increases covering all currently known remaining work, required checks, independent reviews and closure with all safeguards and protected reserves intact. Exclude optional contingency. Warn that new problems may require another extension.
4. **“Pozostaw zadanie w pauzie”** — Add zero, keep all limits unchanged and retain the complete checkpoint for later resumption. Do no work requiring the extension.

**Act on one explicit decision.** Save the exact options and amounts privately against the current request before presenting them. An explicit selection of an available option 1–3 authorizes precisely its displayed increases and continuation of the current task. Require no second confirmation or restart prompt. Honor an unambiguous custom decision on the same terms. Silence, a preselection, a timeout or an unavailable choice grants nothing.

The coordinator must identify the single active request, confirm it and the saved offer are current, match the reply to the exact terms and [apply the decision once](docs/test-operations.md#shared-cli-and-owner-extensions). For stale, missing or ambiguous information, make no grant, refresh the status and ask for a new choice. Preserve all prior charges, counters, attempt history and protected reserves. Verify [safe resumption](docs/test-operations.md#resume-decision), available capacity and outstanding obligations. Resume automatically at the saved step when safe, without duplicating work. If an increase falls short or a separate hold remains, keep work stopped and explain what still blocks it.

A budget decision changes only the approved resources. Preserve earlier permissions and restrictions within their original scope. It cannot expand functionality, authorize commits, publication, PR creation or merge, change permissions, waive tests or independent reviews, or weaken security.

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
