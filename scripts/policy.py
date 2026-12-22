"""Gate trusted requests independently of the matrix and builder."""
import hashlib
import json
import os
from pathlib import Path
import re
import subprocess as sp
import sys
import tomllib

REPO = "kasiol67/revolution-drive"
ARCHES = ("x86_64", "aarch64")
VERSION = tomllib.loads(Path("Cargo.toml").read_text())["workspace"]["package"]["version"]


def require(condition, gate):
    if not condition:
        raise ValueError(gate)


def packaging(paths):
    if not paths:
        return True
    for p in paths:
        if p.startswith(("docs/", ".codex/", "crates/i18n/tests/", "crates/i18n/examples/")) or p in {
            "scripts/rust-baseline.txt", "scripts/test-regression.sh", "scripts/regression.py", "scripts/suite.py",
            "scripts/cases.json", "scripts/workflow_tests.py", "scripts/locale_tests.py", ".github/actions/regression/action.yml"
        }:
            continue
        if p.startswith(("flatpak/", "packaging/", "data/", ".github/", "crates/i18n/", "scripts/")):
            return True
        if Path(p).name in ("Cargo.toml", "Cargo.lock", "rust-toolchain", "rust-toolchain.toml", "build.rs"):
            return True
        if p.startswith(("crates/adapter-fuse/", ".cargo/")):
            return True
        if not p.endswith((".rs", ".md")):
            return True
    return False


def changed(before, after):
    if not re.fullmatch("[0-9a-f]{40}|[0-9a-f]{64}", before) or not int(before, 16):
        return None
    diff = sp.run(["git", "diff", "--no-renames", "--name-only", "-z", before, after, "--"], capture_output=True)
    if diff.returncode:
        return None
    return list(filter(None, os.fsdecode(diff.stdout).split("\0")))


def request(repo, event, ref, sha, expected, channel, actor, version, tag_free=True):
    require(repo == REPO, "repository")
    require(re.fullmatch(r"[a-f0-9]{40}|[a-f0-9]{64}", sha) and sha == expected, "source SHA")
    if channel == "stable":
        require(event == "workflow_dispatch" and ref == "refs/heads/main", "release ref")
        require(actor == REPO.split("/")[0], "owner")
        require(version == VERSION and re.fullmatch(r"(0|[1-9]\d*)\.(0|[1-9]\d*)\.(0|[1-9]\d*)", version), "version")
        require(tag_free, "tag unavailable")
    else:
        require(ref == "refs/heads/dev" and event in ("push", "workflow_dispatch"), "preview ref")
        require(channel in ("dev", "beta", "rc") and (event != "push" or channel == "dev"), "channel")


def passed(result, tested, expected):
    require(result == "success", "regression")
    require(tested == expected and bool(expected), "stale regression")


def label(records, version, channel, sha):
    seen = {}
    for entry in records:
        if entry["version"] == version and entry["channel"] == channel:
            require(entry["number"] == len(seen) + 1 and entry["sha"] not in seen, "inconsistent ledger")
            seen[entry["sha"]] = entry["number"]
    return seen.get(sha, len(seen) + 1), sha in seen


def check_set(root, version, sha, branch):
    require(branch in ("dev","stable"), "branch")
    require(version == VERSION if branch == "stable" else re.fullmatch(re.escape(VERSION) + r"-(dev|beta|rc)\.[1-9]\d*",version), "build label")
    for arch in ARCHES:
        folder = root / arch
        filename = f"RevolutionDrive-{version}-{arch}.flatpak"
        require({p.name for p in folder.iterdir()} == {filename, "SHA256SUMS", "BUILD-INFO.txt"}, "artifact files")
        bundle = folder / filename
        require(bundle.stat().st_size and not any(p.is_symlink() for p in folder.iterdir()), "bundle")
        with bundle.open("rb") as stream:
            digest = hashlib.file_digest(stream, "sha256").hexdigest()
        require((folder/"SHA256SUMS").read_text() == f"{digest}  {filename}\n", "checksum")
        info = dict(line.split("=", 1) for line in (folder/"BUILD-INFO.txt").read_text().splitlines())
        for key, value in dict(commit=sha, arch=arch, branch=branch, build_label=version, credentials="clean",
                               app_id="io.github.kasiol67.RevolutionDrive",runtime="org.gnome.Platform//51",
                               startup="passed", installation="passed", languages="passed").items():
            require(info.get(key) == value, key)


def approval(history):
    require(any(entry.get("user",{}).get("login") == "kasiol67" and entry.get("state") == "approved"
                and any(env.get("name") == "production" for env in entry.get("environments",[]))
                for entry in history), "owner approval")


def output(**values):
    with open(os.environ["GITHUB_OUTPUT"], "a") as out:
        for key, value in values.items():
            print(f"{key}={value}", file=out)


def gh(*args, body=None):
    raw = sp.check_output(["gh", "api", f"repos/{REPO}/" + args[0], *args[1:]],
                          input=json.dumps(body).encode() if body else None)
    return json.loads(raw)


def reserve(channel, sha):
    # Serialized by the preview workflow. Deployment records require no contents write.
    environment = "preview-build-ledger"
    pages = gh(f"deployments?environment={environment}&per_page=100", "--paginate", "--slurp")
    records = [d["payload"] for page in pages for d in page if d["task"] == "reserve_preview"]
    records.sort(key=lambda r:r["number"])
    number, prior = label(records, VERSION, channel, sha)
    name = f"{VERSION}-{channel}.{number}"
    if not prior:
        record = dict(version=VERSION, channel=channel, sha=sha, number=number, run=os.environ["GITHUB_RUN_ID"])
        result = gh("deployments", "--input", "-", body=dict(ref=sha, task="reserve_preview",
            auto_merge=False, required_contexts=[], environment=environment, production_environment=False, payload=record))
        require(result.get("sha") == sha and result.get("payload") == record, "reservation")
    else:
        pages = gh(f"actions/runs?branch=dev&head_sha={sha}&status=success&per_page=100","--paginate","--slurp")
        for run in (run for page in pages for run in page["workflow_runs"]):
            if run["path"] not in [".github/workflows/tests.yml", ".github/workflows/flatpak-preview.yml"]:
                continue
            artifacts = gh(f"actions/runs/{run['id']}/artifacts?per_page=100")["artifacts"]
            names = {a["name"] for a in artifacts if not a["expired"]}
            if all(f"RevolutionDrive-{name}-{arch}" in names for arch in ARCHES):
                print("Verified pair already available", run["html_url"])
                return output(label=name, reuse="true")
    output(label=name, reuse="false")


if __name__ == "__main__":
    env = os.environ
    sha = env["GITHUB_SHA"]
    require(sp.check_output(["git","rev-parse","HEAD"], text=True).strip() == sha, "checkout")
    mode = sys.argv[1]
    if mode == "approval":
        approval(json.load(sys.stdin))
    elif mode == "impact":
        paths = changed(env.get("BEFORE",""), sha)
        if not paths:
            print("Unknown or empty push range, requesting a preview after regression")
        output(build=str(packaging(paths)).lower())
    elif mode == "pair":
        check_set(Path("pair"), env["LABEL"], sha, env["BRANCH"])
    else:
        channel = env["CHANNEL"]
        request(env["GITHUB_REPOSITORY"], env["GITHUB_EVENT_NAME"], env["GITHUB_REF"], sha,
                env["EXPECTED"], channel, env["GITHUB_ACTOR"], env.get("VERSION",""))
        if channel == "stable":
            require(env["GITHUB_TRIGGERING_ACTOR"] == "kasiol67", "rerun actor")
            tags = sp.check_output(["git","ls-remote","--tags","origin",f"refs/tags/v{VERSION}"])
            require(not tags, "tag already exists")
        if mode == "reserve":
            passed(env["RESULT"], env["TESTED"], sha)
            reserve(channel,sha)
        else:
            require(mode == "validate", "unknown mode")
