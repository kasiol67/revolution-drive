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

1. Inspect local Git state offline, including every configured fetch and push URL, branch, HEAD, diff and index. Check the owner and repository without displaying credentials. Use the installed GitHub plugin immediately for remote state, objects, PRs, Actions and allowed writes. Confirm repository, PR number, source repository, head branch and SHA, base and draft status before changes. A local tracking ref is only a local observation.
2. Keep offline status, diffs, history, tests, staging and authorized local commits in the working copy. For remote operations never run network Git commands such as fetch, pull, push, ls-remote, dry runs or SSH probes. Do not fall back to a GitHub CLI, browser, raw HTTP requests, other credentials or configuration changes. This policy applies to Codex and its agents. Existing CI checkout and owner workflows stay unchanged.
3. Before an authorized publication, verify the expected remote parent again. Send only reviewed paths using a plugin operation that preserves the complete intended tree, executable modes and deletions. Require a safe, non-forced update based on the verified tip. If the plugin creates a different commit, verify its full tree, parentage and message, preserve the local commit and report both IDs. Use one authoritative commit when supported. Never substitute a different revision in test evidence.
4. Verify the resulting tip, PR and actual workflow attempt through the plugin, including the tested merge and both verdicts. If a response is lost, read back before retrying. On divergence, missing capability, insufficient authorization or uncertain state, leave the affected operation pending. Preserve the local state and report the exact gap. Continue independent work. Do not manufacture Git metadata or claim local and remote alignment without evidence.

## Daily development

| Stage | Responsibility | Required outcome |
| --- | --- | --- |
| Task branch | Codex or a contributor | Start from the current `origin/dev` of Revolution Drive. Open a PR targeting `dev`. |
| Review and integration | Codex | Resolve Git conflicts against `dev`. Check behavior, regression tests and documentation. Merge only after required checks pass. For a read-only contributor branch, use an integration branch and preserve attribution. |
| Updated `dev` | GitHub Actions | Run the complete regression suite on the exact integrated SHA. Evaluate packaging separately under [Workflow selection](#workflow-selection). |
| Test delivery | Coordinator or owner | When a feature is ready for user testing or a preview is requested, select the tested `dev` SHA. Return verified download links and results. |
| Promotion | Owner only | Choose a tested revision and promote it from `dev` to `main`. If the candidate changes, test the new revision. |
| Public release | Owner only | Approve the exact `main` SHA and version. Authorize the protected release job to sign and publish. PRs and `dev` cannot publish releases. |

### Documentation review

The [first development PR to `dev`](../AGENTS.md#first-development-pr) must deliver all six files in that checklist. Implement `.github/workflows/tests.yml`, `.github/workflows/flatpak-preview.yml` and `.github/workflows/flatpak-release.yml` in that PR. Create or complete `docs/architecture.md`, `docs/database.md` and the root `CHANGELOG.md`, implement the regression runner and map every automated case in [docs/tests.md](tests.md). Verify the [workflow scenarios](#first-setup-and-verification) and record which runs depend on later events.

For every PR, update all affected documentation in the same PR. Verify paths and commands from the same commit. In the PR description, identify changed behavior, tests run, skipped checks and documents updated. Explain any conclusion that the change requires no documentation update.

### Translation contributions

- Use English for source code, documentation, commit messages and PR descriptions, regardless of the chat language. Translated values belong in [Fluent catalogs](localization.md#add-a-language). Accept a new language through a catalog-only PR to `dev`. Maintainers own common loader and metadata tooling.
- Apply the same review and full regression requirements to every revision, including single-message fixes. Run [LC01 through LC08](tests.md#localization-tests) within Regression Tests. Report malformed files, missing IDs and variable mismatches with the affected locale. Review meaning, especially warnings, independently of automated checks.
- Review changes to protected actions against [the interface requirements](interface.md). A translation may explain an operation but cannot change its effect. Preserve credentials and publishing restrictions on contributor PRs.

## Configure the development environment

1. Read the local Cargo workspace, toolchain configuration and lockfile. Initial requirements are Rust 1.92 or newer, GTK 4.14+, libadwaita 1.5+ and FUSE 3 for streaming. Verify them against this checkout and keep the exact setup and test commands in [docs/tests.md](tests.md).
2. Use Revolution Drive's own application ID, state paths, session bus name and package identity. Keep development profiles and test sync roots isolated from existing installations.
3. Every automated test must use isolated profiles, synthetic data and fake services. Provide a private session bus and display for UI tests. Never give Codex or CI any real Google credentials, browser sessions, account files or access to a real Drive. Separate privileged integration from untrusted test runs. Keep signing keys and write credentials out of untrusted PR jobs.
4. Verify [repository protection](#repository-protection) before integration. Keep development automation separate from the human owner and from administrative and release credentials. Never write directly to `dev` or change the contents of `main` as Codex.

## Mandatory regression checks

- **Codex runs the [complete automated procedure](tests.md) after every change**, including local changes before a commit, documentation changes and fixes after a failure. Record the exact tree tested. A targeted test or a later CI job cannot replace this run.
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

Changes to shipped Fluent catalogs and SQLite dependency features qualify for preview selection on a successful trusted dev push. Documentation or test-only edits still require full regression. Never place profile databases, incident evidence or archive files in CI artifacts.

For [phase 3.2](recovery-tests.md), keep old case identities, assignments and Rust inventory on both histories. Add executable checks to the existing cases. Do not treat external baseline probes or a checklist as newly passed coverage. Validate the new source links and role instructions as part of DC01. Never upload local journals, profile data, diagnostic reports or raw fixtures. Retain the same jobs, trigger rules and delivery gates.

## Workflow selection

Implement all three workflows under `.github/workflows/` in the [first development PR](../AGENTS.md#first-development-pr). This table governs trigger selection. The [Flatpak guide](flatpak.md) governs packaging, naming and verification. Every row that builds a package requires a full automated pass on the same revision.

| Event | Tests | Packaging and delivery |
| --- | --- | --- |
| Any local edit, including docs, CI, translations or a fix | Full local suite immediately | None required. Check packaging inputs in the suite. |
| PR opened, reopened or updated, including Draft | `tests.yml` on each revision | Checks only, including packaging inputs. No distributable artifact. |
| Ordinary push or merge into `dev` | `tests.yml` on every push | No preview by default. Several changes can share one later build. |
| Packaging inputs change on `dev` | `tests.yml` on the integrated commit | Automatically call `flatpak-preview.yml` once after a pass, channel `dev`. |
| Feature ready for user testing or explicit request | Full suite on the selected `dev` SHA | Coordinator or owner dispatches `flatpak-preview.yml` on demand. |
| Beta or release candidate | Full suite on the selected `dev` SHA | Dispatch the same preview workflow with `beta` or `rc`. Artifacts only. |
| Promotion to `main` by the owner | Test any changed revision before approval | A push, merge or tag alone never publishes anything. |
| Public release authorized by the owner | Full suite on the exact approved `main` SHA | `flatpak-release.yml` builds, verifies, signs and publishes through a protected job. |

### Tests and automatic previews

1. Run `tests.yml` for `pull_request` and every `push` to `dev`. Preserve the three checks above. Run formatting, Clippy, workspace tests, all [automated cases](tests.md), translations, metadata, documentation and workflow checks. Do not filter the test trigger or test steps by path, package decision or PR label. Keep PR runs unprivileged with read-only access. Never execute contributed code with release secrets or elevated permissions.
2. On trusted `dev` pushes, compare the complete range from the event's previous SHA to its new SHA, including additions, removals and renames across all commits. Evaluate packaging separately from the required tests. Include `flatpak/**`, Cargo manifests and lockfiles, Rust toolchain files, runtime, SDK, bundled dependencies, FUSE helper, packaged desktop files, icons, AppStream metadata, production catalogs (`crates/i18n/locales/**`), catalog embedding and metadata generation tools, shared build scripts and packaging workflows. Documentation examples under `docs/examples/locales/` are excluded from the build. An edit confined to those examples still requires every test and does not by itself request a preview. Keep this list aligned with the actual manifest. Application source or prose changes alone need no automatic bundle. If the base is unavailable or the impact is uncertain, request a preview after tests and report why.
3. Only for a qualifying `dev` push with successful **Full regression**, call `./.github/workflows/flatpak-preview.yml` using `workflow_call` with the exact tested SHA, receipt and `channel=dev`. The reusable workflow verifies the calling workflow path and reads the same report before the preview ledger can be used. Keep this condition on the packaging job alone. A packaging failure must remain visible and block delivery. Reuse an already verified artifact for the same SHA, channel and inputs instead of issuing a duplicate for the same request.
4. For a test-ready feature, the coordinator must arrange a preview even if only application code changed. Check for an existing matching automatic run, otherwise dispatch the preview on `dev`. A request for a beta or RC selects its own channel. Return the run URL, SHA, version, architecture-specific download links and verification status. Report missing results accurately.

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

**Read-only for Codex.** The owner configured and verified the branch rules and `production`. Neither the coordinator nor any subagent may modify the settings, add exceptions, bypass a control, trigger a release or approve a deployment. If a control appears absent, report the exact discrepancy to the owner. Never test protection with a push, deletion, deployment or release.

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

[dev.json](github/dev.json), [main.json](github/main.json) and [production.json](github/production.json) contain inert test expectations. CI01 and CI06 compare those expectations with the workflows offline. They cannot establish live enforcement. Repeat the [complete suite](tests.md) after every change. Verify real integrated and preview runs separately when those events occur.

## References

[Reusable workflows](https://docs.github.com/en/actions/how-tos/reuse-automations/reuse-workflows) · [Manual runs](https://docs.github.com/en/actions/how-tos/manage-workflow-runs/manually-run-a-workflow) · [GitHub rules](https://docs.github.com/en/repositories/configuring-branches-and-merges-in-your-repository/managing-rulesets/available-rules-for-rulesets) · [Workflow triggers](https://docs.github.com/en/actions/how-tos/write-workflows/choose-when-workflows-run/trigger-a-workflow) · [Workflow security](https://docs.github.com/en/actions/reference/security/secure-use)
