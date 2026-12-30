# Revolution Drive · GitHub and development workflow

After the one-time import, develop only from this repository. For routine work use [Daily development](#daily-development). For delivery use [Workflow selection](#workflow-selection) and the [Flatpak guide](flatpak.md).

## One-time source import

**Source of the initial code** — [Next GDrive](https://github.com/diegofaraujo/nextgdrive), release **1.0.3**. The first public version of Revolution Drive is **0.1.0**.

1. Inspect the repository and its history first. If the owner has already imported the code, verify and document the existing import. Never repeat the import over an existing working tree or reset later work.
2. For a new project, use the source corresponding to release `1.0.3`. Verify its release tag and commit, or the exact release archive and its SHA-256. Reject a moving branch or an unverified latest release. If the source cannot be identified, report the discrepancy before importing it.
3. Record the verified source reference, source commit or archive digest, local import commit and location of the license and attribution notices in `docs/architecture.md` during the first development PR. Keep the original copyright notices, license and existing history. Treat the import as complete once it has been recorded.
4. Verify that `origin` points to Revolution Drive. Establish `dev` from the verified import if it does not yet exist. Use the existing `dev` for an initialized repository. Keep the owner's control of `main` intact.
5. Inspect the sources, build scripts, manifests, test data and workflows for embedded login data and credential injection before the first build. Remove any such input. Never display a suspected value. Review the local workflows, scheduled jobs, release scripts, application identifiers, package metadata and update URLs before enabling automation. Remove dependencies on the original project's branches, workflows, credentials and distribution channels. Keep the project’s own manifests, scripts, tests and docs under version control. Review any imported contributor or agent instructions for stale release and update procedures.

The original repository has no role in ongoing development. Do not configure a second remote for updates, use GitHub's **Sync fork** action, fetch new versions, import later commits or rebuild by applying local patches to a fresh copy. A GitHub fork relationship, if present, records ancestry only. Updates to Rust crates, SDKs and tools go through ordinary Revolution Drive PRs.

## Codex remote operations

This procedure covers Codex and Antigravity. Among AI agents, only the owner-authorized primary Codex coordinator may create project commits, publish changes to GitHub, create or update pull requests, or align local branch history with GitHub. Antigravity is strictly read-only on GitHub. All subagents, including Codex subagents, lack commit and publication authority. A handoff or an APPROVE verdict never grants publication authority. This leaves human Git clients and GitHub Actions unchanged. An instruction to inspect a branch grants no permission to edit it.

### Who can talk to GitHub

| Client | Allowed interface | Limits |
| --- | --- | --- |
| Codex | Installed GitHub plugin from the first request | Authorized reads. Among AI agents, only the owner-authorized primary Codex coordinator may create project commits, publish a reviewed revision to GitHub, create or update PRs, or align local branch history with GitHub within the assigned scope. Never promote `dev` to `main` or authorize releases. |
| Antigravity | Its connected GitHub plugin, including its own bundled `skills/github/scripts/gh` entry point when that is the interface declared by the installed plugin | Resolve the exact entry point from that plugin. Strictly read-only on GitHub for scoped repository and PR metadata. May implement, test, review, resolve file conflicts, stage changes, compute trees and maintain private local review refs, and hand off evidence. No project commits, fetch, pull, push, merge, rebase, branch/tag/history changes, PR creation or updates, publication or any remote write, including via intermediaries. Disposable synthetic temporary repositories with no project link and no remotes are allowed for tests only. |
| Subagents | Their assigned client's verified plugin for the authorized read scope only | No fetch, staging, commits, PR creation or updates, branch history alignment, publication, retries of writes or delegation. Return evidence to the coordinator. |

An MCP operation name is not required for an installed plugin. A matching program name alone is insufficient. Never search PATH for the plugin's helper, use a system `gh`, invoke a generic API subcommand, copy OAuth data, change accounts or fall back to another client. Do not print account details or authentication output. If the interface is unknown, unsupported or unavailable, stop that operation. Do not register another integration. Confirm capabilities separately for each client. The ability to view a PR says nothing about atomic publication.

### Before work

1. Verify the repository root and every raw and resolved fetch and push URL for origin offline. Accept only the canonical GitHub owner and repository, with no embedded credentials, rewritten destination or extra remote target. SSH syntax may identify a repository locally. Never contact an SSH Git endpoint. SSH from an editor to the owner's LXD host is separate.
2. Check local branch, HEAD, index, untracked work, operations in progress and any other active writer. Confirm the repository, public visibility, PR, source repository, head branch, full SHA, base and draft state with the installed plugin. For an existing PR use its source branch, never the temporary merge or the default branch. The tracking ref alone proves nothing about the live tip.
3. For public `kasiol67/revolution-drive` only, the owner-authorized primary Codex coordinator may run one anonymous HTTPS Git fetch per needed observation of an exact plugin-verified branch. Use the fixed URL `https://github.com/kasiol67/revolution-drive.git`, explicit branch refspec, no credentials or prompts, no URL rewriting, redirects, pruning, tags or submodule recursion. Verify the fetched SHA against the plugin and require continuity. A mismatch stops the operation. No other network Git operations, push, pull, dry runs, probes, raw HTTP, separate CLI or browser fallback are allowed.
4. For a clean branch already based on published history, only the owner-authorized primary Codex coordinator may fast-forward or align local branch history with GitHub after verification. Preserve uncommitted changes. A different local history needs an explicit reconciliation plan. Never overwrite concurrent work or silently replay prior patches.

### Publish a reviewed change once

Only the owner-authorized primary Codex coordinator executes this publication procedure. Require separate explicit owner decisions for commit and publication. Recheck [the full candidate and environment](test-publication.md#before-commit-and-push) before commit and again before updating the branch. Apply the [unchanged candidate checks](agent-reviews.md#publication-of-the-same-tree). When the exact reviewed staged tree is published once on the verified parent, retain independent code review decisions only after full equivalence verification. Never substitute a tree comparison for a check of the actual base, origin, branch, authorized scope, message, metadata effects, evidence and remote readback. Repeat local regression for the published HEAD and inspect the real CI attempt. Preserve the earlier evidence separately.

1. Use one coordinator, one writer and one named task branch. Assemble a single coherent patch outside the checkout. Check it with `git apply --check --index` and apply it once with `git apply --index` on clean inputs where possible. This updates files and the index together. Immediately freeze writes and run the [required test level](test-selection.md). Include new files, deletions and executable modes. No blanket staging. Never defer tests across edits.
2. Keep the approved base, working tree, index tree ID, paths, evidence and reviews together. Check for additional unstaged, untracked or omitted inputs. Require verified regression with no lost coverage and all required reviews. Record documented release gaps. A publication to an authorized draft does not permit a merge, delivery or release.
3. Re-read the remote tip. It must equal the approved parent. Use the plugin to prepare the complete reviewed tree on that parent, preserving unaffected paths, modes, deletions and binary data. Compare the tree ID with the local index tree before making the branch visible. If object formats differ or the plugin cannot verify the tree, leave publication pending. Never send a series of per-file commits.
4. Create the target commit once through the plugin. Verify the message, tree and exact parent. Require an atomic non-forced branch update conditional on the expected previous SHA. Neither an unconditional update nor a pair of read and write calls implements that condition. If the installed plugin cannot perform the operation, preserve the tested candidate and hand off explicitly. Do not create a competing local commit or try alternative transports.
5. If a response is lost, read back the PR and tip before any decision. Do not repeat a write automatically. If remote publication succeeded but local import failed, resume at verification. A fresh publication is forbidden.
6. Re-read the published head and fetch that exact branch as above. Verify the commit, parent, message, complete tree, tracking ref and unchanged local inputs. With the reviewed files still staged and identical to the new tree, advance only the checked-out task ref using a checked Git ref transaction against the old SHA. Preserve a local backup. Never rewrite the worktree to hide differences. Recheck HEAD, tracking ref, remote tip, index and clean status. Stop on any drift. Never equate matching files with identical histories.
7. Keep pre-publication evidence bound to its true inputs and revision. Apply [new HEAD verification](test-publication.md) after publication. Never re-label an old report. Inspect the PR and the actual Actions attempt through the plugin. Record PR head, tested merge, run and both verdicts. Only verified success of the required aggregate allows integration. Record missing observations separately.

### Existing duplicate histories

For an owner-approved one-time alignment executed by the owner-authorized primary Codex coordinator, first verify an idle clean checkout and the plugin's exact source tip. Preserve the old local branch tip, including all its ancestors, under a new private local reference. Check both pairs of parent trees, complete tips, messages and the common base against the accepted report. Require a checked update of local references with their old values. Leave files and the index unchanged. Stop if anything differs. Do not merge the duplicate histories, reset files, reapply patches, change remote settings, delete backups or force an update. A Git-only history correction never supplies a passing regression result.

## Daily development

| Stage | Responsibility | Required outcome |
| --- | --- | --- |
| Task branch | Primary Codex coordinator or a contributor | Start from the current `origin/dev` of Revolution Drive. Open a PR targeting `dev`. |
| Review and integration | Primary Codex coordinator | Resolve Git conflicts against `dev`. Check behavior, regression tests and documentation. Merge only after required checks pass. For a read-only contributor branch, use an integration branch and preserve attribution. |
| Updated `dev` | GitHub Actions | Run the complete regression suite on the exact integrated SHA. Evaluate packaging separately under [Workflow selection](#workflow-selection). |
| Test delivery | Primary Codex coordinator or owner | When a feature is ready for user testing or a preview is requested, select the tested `dev` SHA. Return verified download links and results. |
| Promotion | Owner only | Choose a tested revision and promote it from `dev` to `main`. If the candidate changes, test the new revision. |
| Public release | Owner only | Approve the exact `main` SHA and version. Authorize the protected release job to sign and publish. PRs and `dev` cannot publish releases. |

### Documentation review

The [first development PR to `dev`](../AGENTS.md#first-development-pr) must deliver all six files in that checklist. Implement `.github/workflows/tests.yml`, `.github/workflows/flatpak-preview.yml` and `.github/workflows/flatpak-release.yml` in that PR. Create or complete `docs/architecture.md`, `docs/database.md` and the root `CHANGELOG.md`, implement the regression runner and map every automated case in [docs/tests.md](tests.md). Verify the [workflow scenarios](#first-setup-and-verification) and record which runs depend on later events.

For every PR, update all affected documentation in the same PR. Verify paths and commands from the same commit. In the PR description, identify changed behavior, tests run, skipped checks and documents updated. Explain any conclusion that the change requires no documentation update.

### Translation contributions

- Use English for source code, documentation, commit messages and PR descriptions, regardless of the chat language. Translated values belong in [Fluent catalogs](localization.md#add-a-language). Accept a new language through a catalog-only PR to `dev`. Maintainers own common loader and metadata tooling.
- Review and verify each edit, including single-message fixes. Require FULL before acceptance. Run [LC01 through LC08](tests.md#localization-tests) within Regression Tests. Report malformed files, missing IDs and variable mismatches with the affected locale. Review meaning, especially warnings, independently of automated checks.
- Review changes to protected actions against [the interface requirements](interface.md). A translation may explain an operation but cannot change its effect. Preserve credentials and publishing restrictions on contributor PRs.

## Configure the development environment

1. Read the local Cargo workspace, toolchain configuration and lockfile. Initial requirements are Rust 1.92 or newer, GTK 4.14+, libadwaita 1.5+ and FUSE 3 for streaming. Verify them against this checkout and keep the exact setup and test commands in [docs/tests.md](tests.md).
2. Use Revolution Drive's own application ID, state paths, session bus name and package identity. Keep development profiles and test sync roots isolated from existing installations.
3. Every automated test must use isolated profiles, synthetic data and fake services. Provide a private session bus and display for UI tests. Never give Codex or CI any real Google credentials, browser sessions, account files or access to a real Drive. Separate privileged integration from untrusted test runs. Keep signing keys and write credentials out of untrusted PR jobs.
4. Verify [repository protection](#repository-protection) before integration. Keep development automation separate from the human owner and from administrative and release credentials. Never write directly to `dev` or change the contents of `main` as Codex.

## Mandatory regression checks

- Freeze and [verify each local edit](test-selection.md) through the scripted cycle. Require verified FULL on the final staged candidate. Apply [publication verification and CI observation](test-publication.md). Never replace either obligation with the other.
- Configure `tests.yml` to require `bash scripts/test-regression.sh` on every new or updated PR revision and every push to `dev`. No path filters, skip directives or cancellation of required runs. Verify the SHA after any conflict resolution. A failed, skipped, missing or obsolete required result blocks integration. A failed integrated check blocks delivery.
- Isolate dependency preparation from test execution. Deny external network access to the tests. Upload redacted test summaries, never user profiles or raw authentication traces. Check the [package contents](flatpak.md#credential-checks-before-distribution) before artifact upload. No Google credentials in repository variables, GitHub Secrets, workflow inputs, caches or artifacts.
- The [real sign-in test](tests.md#developer-only-manual-google-sign-in) belongs to a human developer outside Actions. Record its status separately for the tested build. No workflow, including a manual dispatch, authorizes a live account test.

### One suite and three checks

| GitHub Actions job | Evidence required for success |
| --- | --- |
| **Regression Tests** | Run the isolated suite once, including on Draft PRs. Verify the [JSON report](tests.md#two-verdicts-from-one-run) and upload it for this run and attempt. Every implemented check must pass. Only documented gaps are allowed. |
| **Release Readiness** | Require successful regression for the current SHA. Download that attempt's report, recompute its hash, checkout fingerprint and verdicts, and require every automated case to pass. Documented gaps yield BLOCKED in the summary and a failed Actions job. |
| **Full regression** | Keep the exact required name. Depend on both jobs with `needs` and evaluate with `if: always()`. Compare both job results, both tested SHAs and both report receipts against the current event. Fail on missing outputs, failure, cancellation, skip or disagreement. Never run the suite here. |

On a PR, record the contributor head and verify the parents of the tested merge commit. The tested SHA is the checkout at `github.sha`. A push must match the event's new SHA. A dispatch must match the requested SHA. The report binds these identities to the repository, workflow, event, ref, input digest, run ID and attempt. The receipt contains the run ID, attempt, SHA-256 of the JSON bytes and the verified process code. Rerun **all jobs** for new evidence. A partial retry cannot borrow a previous attempt's successful checks.

### Protection and recovery evidence

On every revision retain the original case inventory and the [protection matrix](tests.md#data-protection-and-recovery). Check assignments against both sides of merge history. Only documented functional gaps allow Regression Tests to pass while Release Readiness stays blocked. Full regression still requires both successes. Compare local and hosted evidence on the actual inputs. Separate simulated Drive, clock, capacity and archive checks from installed, hardware and CIFS evidence.

Changes to shipped Fluent catalogs and SQLite dependency features qualify for preview selection on a successful trusted dev push. All PR revisions and dev pushes require full regression, including documentation or tests alone. Never place profile databases, incident evidence or archive files in CI artifacts.

For [phase 3.2](recovery-tests.md), keep old case identities, assignments and Rust inventory on both histories. Add executable checks to the existing cases. Do not treat external baseline probes or a checklist as newly passed coverage. Validate the new source links and role instructions as part of DC01. Never upload local journals, profile data, diagnostic reports or raw fixtures. Retain the same jobs, trigger rules and delivery gates.

## Workflow selection

Implement all three workflows under `.github/workflows/` in the [first development PR](../AGENTS.md#first-development-pr). This table governs trigger selection. The [Flatpak guide](flatpak.md) governs packaging, naming and verification. Every row that builds a package requires a full automated pass on the same revision.

| Event | Tests | Packaging and delivery |
| --- | --- | --- |
| Any local edit, including docs, CI, translations or a fix | Immediate local selection and verification, FULL at acceptance | None required. Check packaging inputs in the suite. |
| PR opened, reopened or updated, including Draft | `tests.yml` on each revision | Checks only, including packaging inputs. No distributable artifact. |
| Ordinary push or merge into `dev` | `tests.yml` on every push | No preview by default. Several changes can share one later build. |
| Packaging inputs change on `dev` | `tests.yml` on the integrated commit | Automatically call `flatpak-preview.yml` once after a pass, channel `dev`. |
| Feature ready for user testing or explicit request | Full suite on the selected `dev` SHA | Primary Codex coordinator or owner dispatches `flatpak-preview.yml` on demand. |
| Beta or release candidate | Full suite on the selected `dev` SHA | Dispatch the same preview workflow with `beta` or `rc`. Artifacts only. |
| Promotion to `main` by the owner | Test any changed revision before approval | A push, merge or tag alone never publishes anything. |
| Public release authorized by the owner | Full suite on the exact approved `main` SHA | `flatpak-release.yml` builds, verifies, signs and publishes through a protected job. |

### Tests and automatic previews

1. Run `tests.yml` for `pull_request` and every `push` to `dev`. Preserve the three checks above. Run formatting, Clippy, workspace tests, all [automated cases](tests.md), translations, metadata, documentation and workflow checks. Do not filter the test trigger or test steps by path, package decision or PR label. Keep PR runs unprivileged with read-only access. Never execute contributed code with release secrets or elevated permissions.
2. On trusted `dev` pushes, compare the complete range from the event's previous SHA to its new SHA, including additions, removals and renames across all commits. Evaluate packaging separately from the required tests. Include `flatpak/**`, Cargo manifests and lockfiles, Rust toolchain files, runtime, SDK, bundled dependencies, FUSE helper, packaged desktop files, icons, AppStream metadata, production catalogs (`crates/i18n/locales/**`), catalog embedding and metadata generation tools, shared build scripts and packaging workflows. Documentation examples under `docs/examples/locales/` are excluded from the build. An edit confined to those examples still requires every test and does not by itself request a preview. Keep this list aligned with the actual manifest. Application source or prose changes alone need no automatic bundle. If the base is unavailable or the impact is uncertain, request a preview after tests and report why.
3. Only for a qualifying `dev` push with successful **Full regression**, call `./.github/workflows/flatpak-preview.yml` using `workflow_call` with the exact tested SHA, receipt and `channel=dev`. The reusable workflow verifies the calling workflow path and reads the same report before the preview ledger can be used. Keep this condition on the packaging job alone. A packaging failure must remain visible and block delivery. Reuse an already verified artifact for the same SHA, channel and inputs instead of issuing a duplicate for the same request.
4. For a test-ready feature, the primary Codex coordinator must arrange a preview even if only application code changed. Check for an existing matching automatic run, otherwise dispatch the preview on `dev`. A request for a beta or RC selects its own channel. Return the run URL, SHA, version, architecture-specific download links and verification status. Report missing results accurately.

### Manual previews and production

- Enable `workflow_dispatch` for both package workflows. Manual dispatch requires the workflow on the default branch. The owner handles any required promotion. For previews validate `refs/heads/dev`, `expected_sha` and the allowed channel. A manual run executes the full suite again. The shared action defaults to requiring full PASS, including for RC and release. A PR artifact cannot authorize a build. For an automatic call accept only the tested, trusted `dev` push through the required job dependency. Reject a mismatched ref or SHA before building.
- Restrict `flatpak-release.yml` to owner-authorized manual runs on `refs/heads/main`. Require the exact full SHA and stable version, verify tag availability, then run all tests on that checkout. Do not accept PR outputs or rename an RC as stable. Use the same reviewed build and verification scripts as previews. Limit signing keys and publication rights to a protected job after build verification and the owner's approval for that exact revision. Preserve branch protections. Never allow the automation identity to approve its own release.
- Both packaging workflows use [one shared procedure](flatpak.md#shared-build-procedure). A changed source, manifest or lockfile invalidates the previous result. If the revision changes after RC testing, report the difference, repeat the full suite and required package checks, and obtain owner approval for the new release revision.

### First setup and verification

- Inspect the repository before implementing the three workflows. Retire a superseded combined workflow in the same migration. Keep required checks active throughout and confirm one run per intended event.
- Verify a sample merge by the actual automation identity. A merge made with a workflow's default `GITHUB_TOKEN` may suppress the ensuing push workflow. Prefer an authorized GitHub App identity for this case. If the run is missing, block delivery and restore the required test run on the exact integrated SHA. Never substitute a package-only dispatch for regression.
- Check the scenarios in [the test guide](tests.md#workflow-policy-tests) using simulated events, then verify the applicable real PR, `dev` and preview runs. Test release denials without signing or publishing. Record the SHA, check outcomes, run links and reasons for any unavailable verification.

## Implementation and external controls

The [regression action](../.github/actions/regression/action.yml) prepares locked dependencies and invokes the isolated suite. The input checks validate environment mappings across jobs and composite actions. Regression simulations reject skipped or error-tolerant test steps. The [policy module](../scripts/policy.py) checks full object IDs, detects changes across the complete push range and validates the two output reports. A [workflow concurrency group](https://docs.github.com/en/actions/how-tos/write-workflows/choose-when-workflows-run/control-workflow-concurrency) queues automatic and manual previews by SHA and channel through final verification. The regression workflow remains independent. A different request must confirm that the original reservation belongs to a completed trusted run for the same SHA before retrying. An unknown or active owner blocks the build. Preview numbering uses the serialized `preview-build-ledger` deployment history with an independent sequence per version and channel. Preserve the records. The allocator has deployment access and read-only contents. The native [package action](../.github/actions/package/action.yml) has read-only contents. Inspect any failed or incomplete pair before retrying. Reuse requires a successful trusted run on the requested dev commit, both unexpired artifact archives with matching digests, exact contents, package checksums and two passing reports. Both reports must match the source version, run URL, manifest and lockfile digests. Conflicting production approval records block signing. The hosted runner uses a dedicated namespace bootstrap described in [the test procedure](tests.md).

Manual dispatch depends on the workflow existing on the default branch. The first imported base predates these jobs. The release workflow checks reviewer, triggering identity, tag and SHA. The owner provisions the production signing key and fingerprint separately. Never expose them to previews or build jobs.

## Repository protection

**Read-only for Codex, Antigravity and all subagents.** The owner configured and verified the branch rules and `production`. No AI agent may modify the settings, add exceptions, bypass a control, trigger a release or approve a deployment. If a control appears absent, report the exact discrepancy to the owner. Never test protection with a push, deletion, deployment or release.

### Expected controls and evidence

The owner reported verification through GitHub's API. A separate public read on 2026-12-23 observed the following controls for [kasiol67/revolution-drive](https://github.com/kasiol67/revolution-drive).

| Scope | Effective controls observed | Read-only check |
| --- | --- | --- |
| `dev` and `main` | Both protected. Shared branch protection (30264910) requires a PR, resolved review threads, an up-to-date branch and the `Full regression` job from GitHub Actions (app 15368). It blocks deletion and force pushes. | [dev rules](https://api.github.com/repos/kasiol67/revolution-drive/rules/branches/dev) and [main rules](https://api.github.com/repos/kasiol67/revolution-drive/rules/branches/main) |
| `main` | Main branch ownership (30264967) additionally restricts updates. | [Ownership rule](https://api.github.com/repos/kasiol67/revolution-drive/rulesets/30264967) |
| `production` | Only `kasiol67` may review. Administrator bypass is disabled. The owner can dispatch and separately approve. One custom deployment policy admits only the branch `main`, with no tags. | [Environment](https://api.github.com/repos/kasiol67/revolution-drive/environments/production) and [branch policies](https://api.github.com/repos/kasiol67/revolution-drive/environments/production/deployment-branch-policies) |

The authenticated ruleset read showed no bypass on shared branch protection. The main update rule allows a pull-request-only exception for repository role 5. The exact actors who can update `main` could not be independently confirmed. Only the owner may promote a tested `dev` revision to `main`. An authenticated tool using the owner's account never grants Codex this authority. Never rely on a skipped or neutral check. Verify a successful run of the full suite on the current candidate before integration.

### Repeat verification

Verify protection settings read-only. Codex uses the GitHub plugin exclusively. The linked endpoints are references for owner verification. Report fields the plugin cannot read. Compare the effective policies, source of the required check, exact PR revision, reviewer, branch type and administrator bypass setting. Record unavailable fields and distinguish owner confirmation from independent evidence. Do not fetch secrets. Do not change settings to match local files.

[dev.json](github/dev.json), [main.json](github/main.json) and [production.json](github/production.json) contain inert test expectations. CI01 and CI06 compare those expectations with the workflows offline. They cannot establish live enforcement. Verify every local edit under [selection](test-selection.md). Require FULL for policy changes. Verify real integrated and preview runs separately when those events occur.

## References

[Reusable workflows](https://docs.github.com/en/actions/how-tos/reuse-automations/reuse-workflows) · [Manual runs](https://docs.github.com/en/actions/how-tos/manage-workflow-runs/manually-run-a-workflow) · [GitHub rules](https://docs.github.com/en/repositories/configuring-branches-and-merges-in-your-repository/managing-rulesets/available-rules-for-rulesets) · [Workflow triggers](https://docs.github.com/en/actions/how-tos/write-workflows/choose-when-workflows-run/trigger-a-workflow) · [Workflow security](https://docs.github.com/en/actions/reference/security/secure-use)
