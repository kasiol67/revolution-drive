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
- Apply the same review and full regression requirements to every revision, including single-message fixes. Run [LC01 through LC08](tests.md#localization-tests) within the required regression job. Report malformed files, missing IDs and variable mismatches with the affected locale. Review meaning, especially warnings, independently of automated checks.
- Review changes to protected actions against [the interface requirements](interface.md). A translation may explain an operation but cannot change its effect. Preserve credentials and publishing restrictions on contributor PRs.

## Configure the development environment

1. Read the local Cargo workspace, toolchain configuration and lockfile. Initial requirements are Rust 1.92 or newer, GTK 4.14+, libadwaita 1.5+ and FUSE 3 for streaming. Verify them against this checkout and keep the exact setup and test commands in [docs/tests.md](tests.md).
2. Use Revolution Drive's own application ID, state paths, session bus name and package identity. Keep development profiles and test sync roots isolated from existing installations.
3. Every automated test must use isolated profiles, synthetic data and fake services. Provide a private session bus and display for UI tests. Never give Codex or CI any real Google credentials, browser sessions, account files or access to a real Drive. Separate privileged integration from untrusted test runs. Keep signing keys and write credentials out of untrusted PR jobs.
4. Apply [repository protection](#repository-protection) before integration. Keep development automation separate from the human owner and from administrative and release credentials. Never write directly to `dev` or change the contents of `main` as Codex.

## Mandatory regression checks

- **Codex runs the [complete automated procedure](tests.md) after every change**, including local changes before a commit, documentation changes and fixes after a failure. Record the exact tree tested. A targeted test or a later CI job cannot replace this run.
- Configure `tests.yml` to require `bash scripts/test-regression.sh` on every new or updated PR revision and every push to `dev`. No path filters, skip directives or cancellation of required runs. Verify the SHA after any conflict resolution. A failed, skipped, missing or obsolete required result blocks integration. A failed integrated check blocks delivery.
- Isolate dependency preparation from test execution. Deny external network access to the tests. Upload redacted test summaries, never user profiles or raw authentication traces. Check the [package contents](flatpak.md#credential-checks-before-distribution) before artifact upload. No Google credentials in repository variables, GitHub Secrets, workflow inputs, caches or artifacts.
- The [real sign-in test](tests.md#developer-only-manual-google-sign-in) belongs to a human developer outside Actions. Record its status separately for the tested build. No workflow, including a manual dispatch, authorizes a live account test.

## Workflow selection

Implement all three workflows under `.github/workflows/` in the [first development PR](../AGENTS.md#first-development-pr). This table governs trigger selection. The [Flatpak guide](flatpak.md) governs packaging, naming and verification. Every row that builds a package requires a full automated pass on the same revision.

| Event | Tests | Packaging and delivery |
| --- | --- | --- |
| Any local edit, including docs, CI, translations or a fix | Full local suite immediately | None required. Check packaging inputs in the suite. |
| PR opened, reopened or updated | `tests.yml` on each revision | Checks only, including packaging inputs. No distributable artifact. |
| Ordinary push or merge into `dev` | `tests.yml` on every push | No preview by default. Several changes can share one later build. |
| Packaging inputs change on `dev` | `tests.yml` on the integrated commit | Automatically call `flatpak-preview.yml` once after a pass, channel `dev`. |
| Feature ready for user testing or explicit request | Full suite on the selected `dev` SHA | Coordinator or owner dispatches `flatpak-preview.yml` on demand. |
| Beta or release candidate | Full suite on the selected `dev` SHA | Dispatch the same preview workflow with `beta` or `rc`. Artifacts only. |
| Promotion to `main` by the owner | Test any changed revision before approval | A push, merge or tag alone never publishes anything. |
| Public release authorized by the owner | Full suite on the exact approved `main` SHA | `flatpak-release.yml` builds, verifies, signs and publishes through a protected job. |

### Tests and automatic previews

1. Run `tests.yml` for `pull_request` and every `push` to `dev`. Give the required regression job a stable name. Run formatting, Clippy, workspace tests, all [automated cases](tests.md), translations, metadata, documentation and workflow checks. Do not filter the test trigger or test steps by path, package decision or PR label. Keep PR runs unprivileged with read-only access. Never execute contributed code with release secrets or elevated permissions.
2. On trusted `dev` pushes, compare the complete range from the event's previous SHA to its new SHA, including additions, removals and renames across all commits. Evaluate packaging separately from the required tests. Include `flatpak/**`, Cargo manifests and lockfiles, Rust toolchain files, runtime, SDK, bundled dependencies, FUSE helper, packaged desktop files, icons, AppStream metadata, production catalogs (`crates/i18n/locales/**`), catalog embedding and metadata generation tools, shared build scripts and packaging workflows. Documentation examples under `docs/examples/locales/` are excluded from the build. An edit confined to those examples still requires every test and does not by itself request a preview. Keep this list aligned with the actual manifest. Application source or prose changes alone need no automatic bundle. If the base is unavailable or the impact is uncertain, request a preview after tests and report why.
3. Only for a qualifying `dev` push with a successful regression job, call `./.github/workflows/flatpak-preview.yml` using `workflow_call` with the exact tested SHA and `channel=dev`. Keep this condition on the packaging job alone. A packaging failure must remain visible and block delivery. Reuse an already verified artifact for the same SHA, channel and inputs instead of issuing a duplicate for the same request.
4. For a test-ready feature, the coordinator must arrange a preview even if only application code changed. Check for an existing matching automatic run, otherwise dispatch the preview on `dev`. A request for a beta or RC selects its own channel. Return the run URL, SHA, version, architecture-specific download links and verification status. Report missing results accurately.

### Manual previews and production

- Enable `workflow_dispatch` for both package workflows. Manual dispatch requires the workflow on the default branch. The owner handles any required promotion. For previews validate `refs/heads/dev`, `expected_sha` and the allowed channel. A manual run executes the full suite again. For an automatic call accept only the tested, trusted `dev` push through the required job dependency. Reject a mismatched ref or SHA before building.
- Restrict `flatpak-release.yml` to owner-authorized manual runs on `refs/heads/main`. Require the exact full SHA and stable version, verify tag availability, then run all tests on that checkout. Do not accept PR outputs or rename an RC as stable. Use the same reviewed build and verification scripts as previews. Limit signing keys and publication rights to a protected job after build verification and the owner's approval for that exact revision. Preserve branch protections. Never allow the automation identity to approve its own release.
- Both packaging workflows use [one shared procedure](flatpak.md#shared-build-procedure). A changed source, manifest or lockfile invalidates the previous result. If the revision changes after RC testing, report the difference, repeat the full suite and required package checks, and obtain owner approval for the new release revision.

### First setup and verification

- Inspect the repository before implementing the three workflows. Retire a superseded combined workflow in the same migration. Keep required checks active throughout and confirm one run per intended event.
- Verify a sample merge by the actual automation identity. A merge made with a workflow's default `GITHUB_TOKEN` may suppress the ensuing push workflow. Prefer an authorized GitHub App identity for this case. If the run is missing, block delivery and restore the required test run on the exact integrated SHA. Never substitute a package-only dispatch for regression.
- Check the scenarios in [the test guide](tests.md#workflow-policy-tests) using simulated events, then verify the applicable real PR, `dev` and preview runs. Test release denials without signing or publishing. Record the SHA, check outcomes, run links and reasons for any unavailable verification.

## Implementation and external controls

The [regression action](../.github/actions/regression/action.yml) prepares locked dependencies and invokes the isolated suite. The input checks validate environment mappings across jobs and composite actions. Regression simulations reject skipped or error-tolerant test steps. The [policy module](../scripts/policy.py) checks full object IDs, detects changes across the complete push range and validates the two output reports. Preview numbering uses the serialized `preview-build-ledger` deployment history with an independent sequence per version and channel. Preserve the records. The allocator has deployment access and read-only contents. The native [package action](../.github/actions/package/action.yml) has read-only contents. Inspect any failed or incomplete pair before retrying. Reuse requires a successful trusted run on the requested dev commit, both unexpired artifact archives with matching digests, exact contents, package checksums and two passing reports. Both reports must match the source version, run URL, manifest and lockfile digests. Conflicting production approval records block signing. The hosted runner uses a dedicated namespace bootstrap described in [the test procedure](tests.md).

Manual dispatch depends on the workflow existing on the default branch. The first imported base predates these jobs. The release workflow checks reviewer, triggering identity, tag and SHA. The owner provisions the production signing key and fingerprint separately. Never expose them to previews or build jobs.

## Repository protection

The owner authorizes the coordinator to configure and strengthen the following controls on [this repository](https://github.com/kasiol67/revolution-drive). No subagent may change live controls. Never bypass, remove, disable or weaken an existing safeguard. Inspect active and inherited rules, classic protections, collaborators, installed apps and environment settings first. Keep stronger requirements. If a stricter setting prevents the requested setup, preserve it and report the conflict. Never use a push or a release as a probe.

Use the repository administrator UI or a repository-scoped connection with **Administration (write)** for [rulesets](https://docs.github.com/en/rest/repos/rules#create-a-repository-ruleset), [environments](https://docs.github.com/en/rest/deployments/environments#create-or-update-an-environment) and [deployment branches](https://docs.github.com/en/rest/deployments/branch-policies#create-a-deployment-branch-policy). Readback needs access to Metadata, Rulesets, Actions and Checks as applicable. Never send tokens in chat or give administrative credentials to Actions. A connector may report an admin account while lacking the settings operations.

### Branches

1. Open [Settings → Rules → Rulesets](https://github.com/kasiol67/revolution-drive/settings/rules). Create separate **Active** branch rulesets for the exact branches `main` and `dev`. Use **New ruleset → Import a ruleset** with [main.json](github/main.json) and [dev.json](github/dev.json) or create them manually. Review the target and rules before saving. These JSON files also describe the request bodies for creating new rulesets. Never overwrite an existing ruleset with a template.
2. On each, leave the bypass list empty, select **Restrict deletions**, **Block force pushes** and **Require a pull request before merging**. The templates add no reviewer quota. Preserve all existing approval requirements. These rules prevent direct pushes to `dev` and protect both branches. Keep other writers out of `main` as described below.
3. On `dev`, enable **Require status checks to pass** and **Require branches to be up to date before merging**. Add the exact job **Full regression** with **GitHub Actions** as expected source. The observed check on PR #1 used app ID `15368`. The workflow name is `Regression`. Confirm the source and unique job name on the current PR. If GitHub cannot select the check, it may need a [successful run within seven days](https://docs.github.com/en/pull-requests/how-tos/merge-and-close-pull-requests/troubleshooting-required-status-checks). Keep all available protections active and integration blocked until the full suite actually succeeds and the check is required. Never manufacture a successful result.
4. Only `kasiol67` may select the tested `dev` SHA and merge the promotion PR into `main`. The main template protects the branch but cannot identify the person at the keyboard. GitHub's [per-branch push allowlist](https://docs.github.com/en/repositories/configuring-branches-and-merges-in-your-repository/managing-protected-branches/about-protected-branches#restrict-who-can-push-to-matching-branches) requires an organization. On a personal repository, **Restrict updates** with no exceptions would also block the owner. Do not add a bypass. With the existing repository identity, exclusive human control requires the owner to keep sole write access and withhold owner credentials from automation. Check Settings → Collaborators, Deploy keys, installed apps and any identities with write access. Such a change would also prevent autonomous merges to `dev` by a separate writer. Report the trade-off for an owner decision before changing access or repository ownership. Leave promotion pending if exclusivity cannot be verified.

### Production approval

1. Open [Settings → Environments](https://github.com/kasiol67/revolution-drive/settings/environments), create or select `production`, then enable **Required reviewers** and select only `kasiol67`. Clear **Allow administrators to bypass configured protection rules**. Save the protection rules.
2. The release workflow requires the same human owner to dispatch and separately approve. For a new environment leave **Prevent self-review** unchecked. If already enabled, keep it and report the blocked approval flow. Codex may never dispatch or approve a release, even when a connector uses the owner's identity.
3. Select **Selected branches and tags**, add one **Branch** rule with exact name `main` and no tag rules. **Protected branches only** would also allow `dev`. Do not provision secrets or run a deployment to check the configuration. See [GitHub environment settings](https://docs.github.com/en/actions/how-tos/deploy/configure-and-manage-deployments/manage-environments).

### Verify without mutation

After each change, pause writes, run the [complete suite](tests.md) and read back effective settings separately. Under `/repos/kasiol67/revolution-drive`, inspect `GET /rules/branches/dev`, `GET /rules/branches/main`, individual rulesets including bypass lists, and any classic protections. Check PR check runs, the candidate SHA and the latest tested base. GitHub can accept neutral or skipped checks. Require an actual successful run with complete case coverage. Inspect `GET /environments/production` and `GET /environments/production/deployment-branch-policies` plus the administrator bypass setting in the UI. Verify the reviewer ID against the repository owner and one branch policy for `main` with no tags. Record settings, missing access and pending evidence separately from CI01 and CI06 simulations. A template, a workflow or a 404 response cannot prove enforcement.

## References

[Reusable workflows](https://docs.github.com/en/actions/how-tos/reuse-automations/reuse-workflows) · [Manual runs](https://docs.github.com/en/actions/how-tos/manage-workflow-runs/manually-run-a-workflow) · [GitHub rules](https://docs.github.com/en/repositories/configuring-branches-and-merges-in-your-repository/managing-rulesets/available-rules-for-rulesets) · [Workflow triggers](https://docs.github.com/en/actions/how-tos/write-workflows/choose-when-workflows-run/trigger-a-workflow) · [Workflow security](https://docs.github.com/en/actions/reference/security/secure-use)
