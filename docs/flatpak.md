# Revolution Drive · Flatpak build guide

**GitHub Actions builds every distributable Flatpak.** Apply [selection](test-selection.md) after every local edit and run FULL independently in CI on every PR revision and every push to `dev`. Ordinary changes can accumulate before the next preview. The [workflow selection table](github.md#workflow-selection) defines when to package.

Build from a single Revolution Drive commit. Use its source tree, manifest, `Cargo.lock`, FUSE helper and packaging scripts. External downloads are limited to declared dependencies, build tools and runtimes. Never fetch another application's sources or apply patches over a new upstream download.

## 1. Request and retrieve a preview

| Need | Action |
| --- | --- |
| Test a routine edit or PR | Verify the required local level and run [FULL](tests.md) for every PR revision. Check packaging inputs every time. |
| Check a packaging or relevant dependency change | After integration into `dev`, inspect the preview job called by `tests.yml` for that SHA. |
| Hand a completed feature to the owner or fulfill a request | Reuse a matching verified preview or dispatch `flatpak-preview.yml` on `dev` with channel `dev`. |
| Test a beta or release candidate | Request channel `beta` or `rc` for the specific `dev` commit. All three channels produce Actions artifacts only. |
| Release the stable version | The owner controls [release authorization](#5-release-and-troubleshooting) on `main`. |
| Investigate a build failure locally | Use [local diagnostics](#3-local-diagnostics) on a disposable Linux host when needed. This is optional. |

### Versioning

Read the base version from `workspace.package.version` in `Cargo.toml`. The first public version is `0.1.0`. Keep the application ID and base version stable across previews. Put the full build label in filenames, artifact names, reports and `BUILD-INFO.txt`. A preview must not edit tracked version files merely to issue a bundle.

| Purpose | Example build label | Git ref | Flatpak branch |
| --- | --- | --- | --- |
| Development preview | `0.1.0-dev.1`, then `0.1.0-dev.2` | `dev` | `dev` |
| Wider testing | `0.1.0-beta.1` | `dev` | `dev` |
| Release candidate | `0.1.0-rc.1`, then `0.1.0-rc.2` | `dev` | `dev` |
| Owner-approved public release | `0.1.0` | `main` | `stable` |

Allocate the next positive number per base version and channel only when a new preview build starts after both automated verdicts pass. Reserve it once in a persistent, concurrency-safe record before splitting into architectures. Key retries by the original build request so both architectures and retries share the same label. Record the full SHA and run identity. Serialize the entire preview for a SHA and channel, with a separate lock for numbering. When another run already holds a reservation, verify its origin and completion before a retry. The same run ID can retry under its existing label. Never reassign a label to different inputs. Test-only runs, edits, merges without packaging and local diagnostics consume no number. Using a generic test run count would produce incorrect numbers.

### Dispatch and download

For manual runs use **Actions → Flatpak Preview → Run workflow**, select `dev`, choose `dev`, `beta` or `rc` and provide the full expected commit SHA. Wait for the tests and both verified artifacts. If the branch moves, do not silently build a different commit. Verify that the checked-out SHA matches the request. The workflow must exist on the default branch before manual dispatch.

A human owner or operator can use an authenticated GitHub CLI. AI agents follow [GitHub authority rules](github.md#who-can-talk-to-github) instead: among AI agents, only the owner-authorized primary Codex coordinator may dispatch authorized previews through its installed GitHub plugin, and Antigravity is strictly read-only on GitHub. Check the existing runs first. An automatic preview belongs to its calling `tests.yml` run.

```bash
gh run list --workflow tests.yml --branch dev --limit 10 \
  --json databaseId,headSha,status,conclusion,url
gh run list --workflow flatpak-preview.yml --branch dev --limit 10 \
  --json databaseId,headSha,status,conclusion,url
```

For an explicit preview request, set `EXPECTED_SHA` to the full selected `dev` commit and `CHANNEL` to one of the three allowed values. The workflow must validate these inputs independently.

```bash
gh workflow run flatpak-preview.yml --ref dev \
  -f channel="${CHANNEL:?choose dev, beta or rc}" \
  -f expected_sha="${EXPECTED_SHA:?set the full dev commit SHA}"
```

Set `RUN_ID` and `ARTIFACT` from the matching successful run. Download the artifact for the machine under test.

```bash
gh run download "${RUN_ID:?set the Actions run ID}" \
  --name "${ARTIFACT:?set the exact artifact name}" --dir "target/artifacts/$RUN_ID/$ARTIFACT"
```

For example, `RevolutionDrive-0.1.0-rc.1-x86_64` contains these three files.

| File | Contents |
| --- | --- |
| `RevolutionDrive-0.1.0-rc.1-x86_64.flatpak` | Installable single-file bundle |
| `SHA256SUMS` | SHA-256 digest of the named bundle |
| `BUILD-INFO.txt` | Full commit SHA, base version, build label, app ID, Flatpak branch, runtime, architecture and run identity |

Use one artifact per architecture. For the primary Fedora Atomic test machine choose `x86_64`. Use `aarch64` for ARM64. Include only sanitized files and no Google credentials. Return the run URL, artifact links, version, SHA and verification results to the requester. A test artifact never changes a public update channel.

## 2. Configure packaging in this repository

Use the [GitHub guide](github.md) for branch ownership and the first development PR. Configure packaging once, then maintain it as part of Revolution Drive. Inspect existing files before creating new ones and avoid duplicate jobs.

### Build inputs

| File in the selected commit | Use |
| --- | --- |
| `Cargo.toml` and `Cargo.lock` | Read `workspace.package.version` and resolve locked dependencies. Keep application version, changelog and AppStream metadata consistent. Test filename suffixes do not change the release version. |
| `flatpak/<APP_ID>.yml` or `flatpak/<APP_ID>.yaml` | Maintain one active manifest named after the Revolution Drive application ID. Keep the desktop entry, icons, AppStream metadata, GTK application ID, D-Bus service and profile paths consistent with that ID. |
| `crates/i18n/locales/<language-tag>/main.ftl` | Embed all production catalogs from the selected commit. Generate localized desktop and AppStream values from the reviewed inputs. Keep `docs/examples/locales/` out of the build. |
| `flatpak/fusermount3-host` | Package the project's own FUSE helper and set `FUSERMOUNT_PATH` to its installed path. Update the manifest and this guide together if it moves. |
| `.github/workflows/tests.yml` | Enforce full regression and decide whether the tested `dev` commit needs an automatic preview. |
| `.github/workflows/flatpak-preview.yml` | Accept a conditional call from the tests workflow or a trusted manual request for `dev`, `beta` or `rc`. Artifacts only. |
| `.github/workflows/flatpak-release.yml` | Run the owner-authorized release from `main` using the shared build procedure and protected signing and publication. |

- Select a unique reverse-DNS ID for Revolution Drive before the first package. Reject the old application ID in both CI and local builds to avoid replacing an existing installation. Verify that tests cannot use another installation’s sync root or credentials.
- Initial runtime and SDK choices are `org.gnome.Platform//51`, `org.gnome.Sdk//51` and `org.freedesktop.Sdk.Extension.rust-stable`. Match the builder image to the local manifest. Let the builder resolve the Rust extension against the compatible Freedesktop base.
- In the manifest, take the application from the local checkout with `type: dir` and `path: ..` relative to `flatpak/`. Exclude `target`, `.git` and generated build directories. Generate `flatpak/cargo-sources.json` from this same commit's lockfile before running the builder. Reference the generated file from the manifest.
- Compile with `cargo build --release --locked --offline`. Install the GUI, CLI, FUSE helper, desktop file, icons and AppStream metadata into `/app`. The module name must match the directory in `CARGO_HOME=/run/build/<module>/cargo`. Update binary paths together when renaming a module.
- **Every build starts without Google credentials.** No client ID, secret, API key, credential JSON, password, authorization code, cookie or token may be embedded in source, resources or output, including test bundles. Remove any injection through scripts, environment variables, build arguments or CI secrets. The public Flatpak application ID identifies the package and is distinct from a Google OAuth client ID.
- Configure OAuth only after installation. Import a local desktop client JSON, enter the details manually or reuse a local profile. Store persistent login data encrypted in `$XDG_DATA_HOME/credentials/` under the user's private Flatpak home, normally `~/.var/app/<APP_ID>/data/credentials/`. Protect keys with the Secret portal and desktop keyring. The current vault uses `vault.v1`. Verify that a denied portal response prevents access even if a descriptor was opened. Do not grant direct session bus access to a host keyring. Follow [AGENTS.md](../AGENTS.md#login-data-and-local-storage) on permissions, lock failures and account removal.

### Credential checks before distribution

The input scanner restricts manifest environment maps at every level to the committed offline Cargo paths and settings. The only approved runtime variable in this manifest is the packaged FUSE helper path. Review any new key before adding it to the policy and its fixtures.

1. **Check build inputs.** Inspect source, fixtures, manifest, generated files and build scripts for embedded client values or credential injection. Run the build in a clean environment with no account files, Google credentials, host keyring or browser profile. Fail before compilation if credential inputs are required.
2. **Inspect the actual result.** Scan the staged installation, then import the final bundle into an isolated test installation and inspect the deployed files, executable, resources, metadata and attached reports. Include generated files and cached build outputs. Checking the compressed bundle as raw bytes is insufficient. Report the file and rule only. Never print a matched value.
3. **Check clean startup.** With external networking blocked, launch in a fresh disposable profile. Assert zero configured accounts, no OAuth profile and no automatic sign-in or live calls. Verify that local configuration is offered. Test the detection rules with generated inert markers in a separate disposable fixture. Never put a marker in a distributable package.
4. **Block unsafe outputs.** Do not cache, upload or publish a package with a finding or incomplete verification. Remove the cause, run the [full regression suite](tests.md) again, rebuild and verify the replacement. Keep any signing or publication authority outside the application build and test environment.

### Language checks for installed bundles

For every preview, beta, RC and stable build, test the actual installed Flatpak on both architectures before distribution. Keep external networking blocked, use isolated profiles and never sign in.

1. Compare the embedded language list with the production catalog set for this SHA. Require complete English and Polish resources even on a builder configured for one language. Confirm that the retained Spanish and Brazilian Portuguese catalogs are selectable. Reject sample catalogs and stale cached messages.
2. Launch with a fresh profile under Polish and English system locales, then an unsupported locale. Check the first sign-in screen, accessible labels, CLI help and fallback against [the selection rules](localization.md#selection-and-fallback). Confirm the profile contains no account or credential data.
3. Choose the other language without signing in. Restart, verify persistence and return to **System default**. Check launcher and AppStream localization separately against the desktop locale. An application override does not change the desktop language.
4. Check the entire accessible selector for extra or missing options. Record architecture, SHA, effective languages and results with the package report. The `catalogs` field lists the verified tags in sorted order. A missing language or failed check blocks distribution. Correct the inputs, run the full suite and verify a newly built bundle.

These checks supplement the [mandatory localization cases](tests.md#localization-tests). The routine suite validates inputs and behavior without requiring a local package.

### Shared build procedure

Implement one reviewed packaging script or local composite action in this repository. Invoke it from both package workflows. Keep version selection, dependency generation, the architecture matrix, manifest, build flags, verification and checksums consistent. Test-only jobs never need a privileged builder. The [GitHub guide](github.md#workflow-selection) specifies the three entry points.

1. **Validate the request.** For an automatic preview require successful **Full regression** on the same trusted `dev` push. Verify the caller and the [same run attempt and report](github.md#mandatory-regression-checks) before reserving a number or reusing an artifact. For a manually requested preview or an owner-authorized release execute `bash scripts/test-regression.sh` on the exact requested SHA. Require fresh **Regression Tests** and **Release Readiness** PASS before preparing sources, including for RCs. Stop on failure, BLOCKED, stale results or missing checks. Check out that SHA from a clean working tree. Keep build job permissions read-only. Derive and record the [build label](#versioning).
2. **Prepare dependencies once.** Use the verified generator described in [local diagnostics](#3-local-diagnostics) or a reviewed replacement. Produce `flatpak/cargo-sources.json` from this commit's lockfile. Share that verified input across architectures of this revision only. Regenerate after a lockfile or generator change.
3. **Build both architectures.** Use native workers for `x86_64` and `aarch64`. Initial runner choices are `ubuntu-24.04` and `ubuntu-24.04-arm` where available. For the GNOME 51 manifest use `ghcr.io/flathub-infra/flatpak-github-actions:gnome-51`. Allow privileged containers only on disposable runners for trusted code. Keep untrusted PRs outside this job. Lack of a required runner blocks the package delivery.
4. **Package.** Pin `flatpak/flatpak-github-actions/flatpak-builder` to a reviewed commit from `v6`. Set `manifest-path`, `arch`, `branch`, `bundle`, `build-bundle: true` and `upload-artifact: false`. Use Flatpak branch `dev` for previews including betas and RCs, or `stable` for releases. Reject manifest branch overrides. Key caches by architecture, runtime, manifest, generator and lockfile. Invalidate application and metadata outputs when catalog paths, contents or embedding rules change. Keep the builder state and output repository on the same filesystem.
5. **Verify before upload.** Produce the three required files per architecture. Check that the bundle is nonempty, write `SHA256SUMS` with `sha256sum` from the directory containing the single bundle using its bare filename, verify the digest, compare metadata with the intended commit and perform [all credential and clean-start checks](#credential-checks-before-distribution) and [installed language checks](#language-checks-for-installed-bundles). Use a fresh checkout to ensure the build has no second project source. Reject missing or mismatched outputs.
6. **Deliver.** Upload each verified preview through `actions/upload-artifact` with a unique name and `if-no-files-found: error`. A preview is complete only when both artifacts pass. For stable releases pass verified outputs to the [protected signing and publication stage](#5-release-and-troubleshooting). Keep package, installation, startup, FUSE and manual-login results distinct. Never publish from `dev`.

Use a separate application ID or an isolated desktop profile for testing alongside a production installation. Different Flatpak branches with the same app ID can share application data. Keep artificial profiles away from all real accounts and sync directories.

## 3. Local diagnostics

Routine development, the complete regression suite and normal CI requests require no local Flatpak Builder. Use these commands only to investigate packaging issues or reproduce a build at the owner's explicit request. Diagnostic outputs are local only. They consume no preview number, cannot substitute for an Actions artifact and must never be published or signed.

Choose a disposable Linux build environment with working Flatpak sandbox support. This procedure requires Bash, Git, tar, Python 3.11+ with venv and pip, curl, coreutils, Flatpak and flatpak-builder. The machine running the client needs `fusermount3` for Stream mode.

Run the following three blocks in the **same Bash session** from the Revolution Drive repository root. They package the committed `HEAD` in an isolated source tree. Commit intended changes on a task branch before reproducing a specific build. The output directory is unique and no installed app is changed.

### A. Select the revision and isolate the source

```bash
set -euo pipefail
ROOT="$(git rev-parse --show-toplevel)"
cd "$ROOT"
REV="$(git rev-parse HEAD)"
ARCH="$(flatpak --default-arch)"
BRANCH=dev
WORK="$(mktemp -d)"
mkdir -p "$WORK/src" "$WORK/out"
git archive --format=tar "$REV" | tar -xf - -C "$WORK/src"
cd "$WORK/src"
test -s Cargo.lock
shopt -s nullglob
manifests=(flatpak/*.yml flatpak/*.yaml)
[[ ${#manifests[@]} -eq 1 ]] || { echo "Expected one app manifest in flatpak/"; exit 1; }
MANIFEST="${manifests[0]}"
VERSION="$(python3 -c 'import tomllib; print(tomllib.load(open("Cargo.toml", "rb"))["workspace"]["package"]["version"])')"
printf 'Commit %s\nBuild directory %s\n' "$REV" "$WORK"
flatpak --version
flatpak-builder --version
```

### B. Generate the offline Cargo sources

The commit and SHA-256 below pin the Flatpak Cargo source generator. The application revision stays at `REV`. Keep the generator and checksum in sync with CI and update both after reviewing any generator upgrade. Keep downloaded tools and the virtual environment outside the source tree.

```bash
TOOLS_REV=3d6ff6697785b52ae34db8078e0ad5188a710b1f
GEN_SHA=0a2db6be87d75910facef28ab46d4d6460802e8419ab850d0caa6a364d26b380
GEN="$WORK/flatpak-cargo-generator.py"
curl --fail --silent --show-error --location \
  "https://raw.githubusercontent.com/flatpak/flatpak-builder-tools/$TOOLS_REV/cargo/flatpak-cargo-generator.py" \
  --output "$GEN"
printf '%s  %s\n' "$GEN_SHA" "$GEN" | sha256sum --check -
python3 -m venv "$WORK/venv"
PY="$WORK/venv/bin/python"
"$PY" -m pip install 'aiohttp>=3.9.5,<4' 'tomlkit>=0.13.3,<1' 'PyYAML>=6.0.2,<7'
"$PY" "$GEN" Cargo.lock -o flatpak/cargo-sources.json
test -s flatpak/cargo-sources.json
"$PY" -m json.tool flatpak/cargo-sources.json > /dev/null
APP_ID="$("$PY" - "$MANIFEST" "$BRANCH" <<'PY'
from pathlib import Path
import sys, yaml
with open(sys.argv[1], encoding="utf-8") as source:
    manifest = yaml.safe_load(source)
app = manifest.get("id") or manifest.get("app-id")
if app == "io.github.diegofaraujo.NextGDrive":
    raise SystemExit("Refusing to build under the original application's ID")
if not app or app != Path(sys.argv[1]).stem:
    raise SystemExit("Use the Revolution Drive application ID as the manifest filename")
if manifest.get("branch", sys.argv[2]) != sys.argv[2]:
    raise SystemExit("The manifest overrides the requested Flatpak branch")
print(app)
PY
)"
```

### C. Build, export and verify

Use a user-scoped Flathub remote on the build machine to resolve dependencies. Keep the Cargo build offline. The builder fetches declared sources before compilation.

```bash
FLATHUB=https://dl.flathub.org/repo/flathub.flatpakrepo
flatpak remote-add --user --if-not-exists flathub "$FLATHUB"
flatpak-builder --user --install-deps-from=flathub \
  --default-branch="$BRANCH" --state-dir="$WORK/state" \
  --repo="$WORK/repo" "$WORK/build" "$MANIFEST"
BUNDLE="RevolutionDrive-$VERSION-local-${REV:0:12}-$ARCH.flatpak"
flatpak build-bundle --arch="$ARCH" --runtime-repo="$FLATHUB" \
  "$WORK/repo" "$WORK/out/$BUNDLE" "$APP_ID" "$BRANCH"
test -s "$WORK/out/$BUNDLE"
cd "$WORK/out"
sha256sum "$BUNDLE" > SHA256SUMS
sha256sum --check SHA256SUMS
{
  printf 'commit=%s\nversion=%s\napp_id=%s\nbranch=%s\narch=%s\n' \
    "$REV" "$VERSION" "$APP_ID" "$BRANCH" "$ARCH"
  printf 'build_label=%s-local\nrun=local-diagnostic\n' "$VERSION"
  grep '^runtime=' "$WORK/build/metadata"
  flatpak --version
  flatpak-builder --version
} > BUILD-INFO.txt
printf 'Output directory %s\n' "$PWD"
```

Keep the diagnostic files private. Inspect them under the same credential and isolation rules as CI before discarding the temporary environment. Do not commit generated Cargo sources, bundles, private configuration, build directories or the generated OSTree repository.

## 4. Install and test the actual bundle

Use a disposable OS profile with no Google account or user credentials. Deny external network access to the application under test and use the same architecture as the bundle. Prepare the required runtime. In the directory for one extracted artifact, set `EXPECTED_SHA`, `EXPECTED_APP_ID`, `EXPECTED_LABEL` and `EXPECTED_BRANCH` from the intended build record independently of the files under test. Choose `dev` for previews, betas and RCs, or `stable` for an owner-approved release. Compare the recorded runtime and run identity as well.

```bash
set -euo pipefail
shopt -s nullglob
bundles=(*.flatpak)
[[ ${#bundles[@]} -eq 1 ]]
[[ -s "${bundles[0]}" ]]
sha256sum -- "${bundles[0]}" | cmp - SHA256SUMS
grep -Fx "commit=${EXPECTED_SHA:?expected commit required}" BUILD-INFO.txt
grep -Fx "app_id=${EXPECTED_APP_ID:?expected application ID required}" BUILD-INFO.txt
grep -Fx "build_label=${EXPECTED_LABEL:?expected build label required}" BUILD-INFO.txt
grep -Fx "branch=${EXPECTED_BRANCH:?expected Flatpak branch required}" BUILD-INFO.txt
grep -Fx "arch=$(flatpak --default-arch)" BUILD-INFO.txt
[[ "$EXPECTED_BRANCH" == dev || "$EXPECTED_BRANCH" == stable ]]
flatpak install --user "${bundles[0]}"
flatpak info --user --show-permissions "$EXPECTED_APP_ID//$EXPECTED_BRANCH"
flatpak run --user --branch="$EXPECTED_BRANCH" "$EXPECTED_APP_ID"
```

- Run the [installed language checks](#language-checks-for-installed-bundles). Check GUI startup, icon and version, CLI availability, tray behavior and startup without a tray. Confirm the empty profile offers local setup. Never sign in during an automated bundle check.
- Run the [file and OAuth simulations](tests.md) in the isolated test harness. Check Mirror exclusion, restart, duplicate IDs and both export policies against the fake Drive. Do not ship test credentials, a fake account or a test authentication bypass in the application.
- Exercise the FUSE helper on a suitable disposable desktop with a simulated backend. Keep the actual mount result separate from the mandatory Stream simulations. Report any unavailable hardware.
- Record run URL, SHA, bundle name, architecture, digest, installation result and remaining checks. Only a human developer may perform [real Google sign-in](tests.md#developer-only-manual-google-sign-in) on a separate machine or user profile after installing the verified bundle. Mark it pending until a developer supplies the result.

### Installed data protection checks

Use an isolated installation on each delivery architecture. The current manifest grants access to ~/RevolutionDrive and host FUSE support. Verify explicit access to any other selected archive or cache without widening sandbox grants. Lost access must preserve pending versions and the last usable cache. Verify [local storage](sqlite-recovery.md#recovery-rules) inside the sandbox under the runtime XDG data prefix, normally ~/.var/app/io.github.kasiol67.RevolutionDrive/data/revolution-drive/. Check the backing filesystem even through portal paths, aliases and bind mounts. Reject network SQLite and sidecars. Keep private pending files outside cache relocation. Verify bundled SQLite Online Backup support when enabled.

Check revoked permissions, reconnect to the wrong [archive](versioning.md), [cache relocation](storage-management.md#cache-relocation), restart and headless [incident handling](mass-change-protection.md#incident-handling). Preserve staged content and offline pins. Never broaden permissions, mount shares or supply NAS credentials. Exercise translated warnings in all shipped catalogs. Report installed FUSE, real CIFS and desktop portal observations separately from simulations. These checks are pending until an eligible bundle is tested.

### Desktop notification checks

At the separately authorized installed-build stage, test the packaged GTK application on both GNOME Wayland and KDE Plasma Wayland using synthetic profiles. Record desktop, session type, architecture, build, notification settings and tray availability for each result. A simulated backend cannot certify installed behavior.

- Verify the exported desktop entry, icon, application ID and targeted action both when running and after a cold launch where the desktop retains the notification. Confirm the right account and file or grouped Problems view. Test a stale target.
- Check normal priority, replacement, dismissal, withdrawal, system quiet mode and disabled notifications. No automatic focus change for ordinary issues. Verify persistent problems without any tray or delivery service.
- Exercise StatusNotifierItem when available, including badge precedence while syncing or paused. Keep the same actions in the main window. Verify legibility on light and dark panels at small sizes.
- Check portal access to the chosen new empty directory after restart, denial or revocation. Never fall back to the former sync root. Do not widen sandbox permissions to make a test pass. Keep packaging and distribution under the existing gates.

### Diagnostics in the installed application

When an installed check is authorized, verify all [diagnostic sections](diagnostics.md#six-sections), limited startup, recovery review and system file chooser on GNOME and KDE Plasma Wayland using disposable profiles. Verify journal placement in private persistent local app storage across updates. Exclude cache and synchronized folders. Test permission denial, cancellation, stale destinations and partial output. Do not add broad filesystem permissions for diagnostic export.

Keep journal codec and ZIP dependencies compatible with the locked offline build. Verify the existing source generation procedure, architecture support, license and input checks without embedding sample profiles or diagnostic archives in bundles. Separate simulation evidence from installed observations. This section does not request a package.

## 5. Release and troubleshooting

Only the repository owner promotes `dev` to `main`, selects the full release SHA and stable version, and authorizes `flatpak-release.yml` for that revision. Pushing a tag or merging to `main` alone never publishes anything. Confirm owner authorization, version, tag availability and the exact source SHA. Reject prerelease labels. Review all differences from the tested RC. Run the full regression suite again and use the [shared build procedure](#shared-build-procedure) with the `stable` branch.

Before any release, verify [repository protection](github.md#repository-protection). Require the branch `main` alone in `production`, with only `kasiol67` as required reviewer and no administrator bypass. Dispatch and environment approval are separate owner actions. Neither Codex nor a workflow may approve.

For the first release, produce `RevolutionDrive-0.1.0-x86_64.flatpak` and its `aarch64` counterpart. Verify both and their checksums before the protected release job signs the release checksums for both architectures, verifies the signatures and publishes the bundles, metadata, checksums and signatures. Keep signing keys and publishing credentials restricted to this job. Block publication on any mismatch, missing check, missing approval or failed signature verification. A separate signed update repository or submission to Flathub requires a separate owner decision.

| Symptom | First check |
| --- | --- |
| A routine merge produced no package | Expected when the full suite passed and no packaging input changed. Request a preview for a completed feature or testing session. |
| A packaging change produced no preview | Inspect the `tests.yml` run for the integrated SHA, regression result, changed files, merge identity and preview job. Restore the missing checks before requesting a replacement. |
| A manual preview did not start | Check the default branch workflow, selected `dev` ref, requested SHA, channel and dispatch permissions. |
| Missing crate or offline Cargo resolution fails | Regenerate sources from the exact lockfile. Confirm the JSON location, module name and Cargo home. Keep offline mode enabled. |
| SDK or Rust extension missing | Compare the manifest branch, builder image and architecture. Check the user or system Flathub remote used by that job. |
| Invalid cross-device link in a container | Check the runner overlay filesystem. Keep builder state and output repository on one writable filesystem in the disposable container. Never remove the host Flatpak installation. |
| Bundle export cannot find a ref | Compare app ID, architecture, Flatpak branch and export repository. The Git branch alone does not determine the Flatpak branch. |
| Streaming fails in the sandbox | Check host `fusermount3`, the packaged helper, `FUSERMOUNT_PATH`, host D-Bus access and descriptor forwarding. Inspect the local helper for `flatpak-spawn --host`, forwarding of `_FUSE_COMMFD` and the matching `--talk-name=org.freedesktop.Flatpak` permission. Document this broad permission and review it before distribution. |
| Generated package will not sign in | Codex checks the local profile flow, browser portal and secret store using simulations. A developer reproduces real login manually. Never send live credentials, callback URLs or tokens to a PR or test job. |

## References for maintainers

- [Flatpak GitHub Actions and supported inputs](https://github.com/flatpak/flatpak-github-actions)
- [Flatpak Builder reference](https://docs.flatpak.org/en/latest/flatpak-builder-command-reference.html) and [single-file bundles](https://docs.flatpak.org/en/latest/single-file-bundles.html)
- [GitHub workflow triggers](https://docs.github.com/en/actions/how-tos/write-workflows/choose-when-workflows-run/trigger-a-workflow) and [artifact downloads](https://docs.github.com/en/actions/how-tos/manage-workflow-runs/download-workflow-artifacts)
