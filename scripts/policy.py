"""Gate trusted requests independently of the matrix and builder."""
import hashlib
import tempfile
import zipfile
import shutil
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
    if paths is None:
        return True
    for p in paths:
        if p.startswith(".github/") and p.lower().endswith(".md"):
            continue
        if p.startswith(("docs/", ".codex/", "crates/i18n/tests/", "crates/i18n/examples/")) or p in {
            "scripts/rust-baseline.txt", "scripts/test-regression.sh", "scripts/regression.py", "scripts/suite.py",
            "scripts/evidence.py", "scripts/evidence_tests.py", "scripts/runtime_env.py",
            "scripts/test_plan.py", "scripts/test_cycle.py", "scripts/test-impact.json", "scripts/task_ops.py", "scripts/ci_wait.py", "scripts/dependency_cache.py",
            "scripts/cases.json", "scripts/workflow_tests.py", "scripts/locale_tests.py", ".github/actions/regression/action.yml"
        }:
            continue
        if p.startswith(("flatpak/", "packaging/", "data/", ".github/", "crates/i18n/", "scripts/")):
            return True
        if Path(p).name in ("Cargo.toml", "Cargo.lock", "rust-toolchain", "rust-toolchain.toml", "build.rs"):
            return True
        if p.startswith(".cargo/"):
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


def provenance(run_id):
    require(str(run_id).isdigit(), "run id")
    tags=",".join(sorted(p.parent.name for p in Path("crates/i18n/locales").glob("*/main.ftl")))
    return dict(catalogs=tags,base_version=VERSION,run=f"https://github.com/{REPO}/actions/runs/{run_id}",
                lock=hashlib.sha256(Path("Cargo.lock").read_bytes()).hexdigest(),
                manifest=hashlib.sha256(Path("flatpak/io.github.kasiol67.RevolutionDrive.yml").read_bytes()).hexdigest())


def check_set(root, version, sha, branch, run_id):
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
        rows = (folder/"BUILD-INFO.txt").read_text().splitlines()
        info = dict(line.split("=", 1) for line in rows)
        require(len(info)==len(rows),"ambiguous metadata")
        for key, value in dict(commit=sha, arch=arch, branch=branch, build_label=version, credentials="clean",
                               app_id="io.github.kasiol67.RevolutionDrive",runtime="org.gnome.Platform//51",
                               startup="passed", installation="passed", languages="passed", **provenance(run_id)).items():
            require(info.get(key) == value, key)


def approval(history):
    decisions = [entry for entry in history
                 if any(env.get("name") == "production" for env in entry.get("environments",[]))]
    require(len(decisions) == 1 and decisions[0].get("user",{}).get("login") == "kasiol67"
            and decisions[0].get("state") == "approved", "owner approval")


def output(**values):
    with open(os.environ["GITHUB_OUTPUT"], "a") as out:
        for key, value in values.items():
            print(f"{key}={value}", file=out)


def gh(*args, body=None):
    raw = sp.check_output(["gh", "api", f"repos/{REPO}/" + args[0], *args[1:]],
                          input=json.dumps(body).encode() if body else None)
    return json.loads(raw)


def download_archive(artifact, dest):
    require(isinstance(artifact["id"],int), "artifact id")
    with dest.open("wb") as stream:
        sp.run(["gh","api",f"repos/{REPO}/actions/artifacts/{artifact['id']}/zip"], stdout=stream,check=True)


def preview_source(run, sha):
    events = {(".github/workflows/tests.yml","push"),
              (".github/workflows/flatpak-preview.yml","workflow_dispatch")}
    return ((run.get("path"), run.get("event")) in events and run.get("head_sha") == sha
            and run.get("head_branch") == "dev" and (run.get("head_repository") or {}).get("full_name") == REPO)


def verified_reuse(run, name, sha):
    if not preview_source(run, sha) or run.get("conclusion") != "success":
        return False
    artifacts = gh(f"actions/runs/{run['id']}/artifacts?per_page=100")["artifacts"]
    with tempfile.TemporaryDirectory() as tmp:
        root=Path(tmp)
        for arch in ARCHES:
            stem=f"RevolutionDrive-{name}-{arch}"
            matches=[a for a in artifacts if not a["expired"] and a["name"]==stem]
            if not matches:
                return False
            require(len(matches)==1, "ambiguous artifacts")
            artifact=matches[0]
            archive=root/(arch+".zip")
            download_archive(artifact,archive)
            with archive.open("rb") as stream:
                require("sha256:"+hashlib.file_digest(stream,"sha256").hexdigest()==artifact["digest"], "archive digest")
            folder=root/arch
            folder.mkdir()
            with zipfile.ZipFile(archive) as bundle:
                expected={stem+".flatpak","BUILD-INFO.txt","SHA256SUMS"}
                require(len(bundle.namelist())==3 and set(bundle.namelist())==expected, "archive contents")
                for filename in expected:
                    with bundle.open(filename) as src, (folder/filename).open("xb") as dst:
                        shutil.copyfileobj(src,dst)
        check_set(root,name,sha,"dev",run["id"])
    return True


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
        entry, = [r for r in records if r["version"] == VERSION and r["channel"] == channel and r["sha"] == sha]
        owner = str(entry.get("run"))
        require(re.fullmatch(r"[1-9][0-9]*", owner), "invalid preview reservation owner")
        # A GitHub rerun keeps its run ID. For a different request verify
        # the previous owner directly even if the successful-run list lags.
        if owner != os.environ["GITHUB_RUN_ID"]:
            previous = gh("actions/runs/" + owner)
            require(isinstance(previous, dict) and str(previous.get("id")) == owner
                    and previous.get("status") == "completed" and preview_source(previous, sha),
                    "preview owner is active or unverified")
            if verified_reuse(previous, name, sha):
                print("Verified pair already available", previous["html_url"])
                return output(label=name, reuse="true")
        pages = gh(f"actions/runs?branch=dev&head_sha={sha}&status=success&per_page=100","--paginate","--slurp")
        for run in (run for page in pages for run in page["workflow_runs"]):
            if verified_reuse(run,name,sha):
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
        if paths is None:
            print("Unknown push range, requesting a preview after regression")
        output(build=str(packaging(paths)).lower())
    elif mode == "pair":
        check_set(Path("pair"), env["LABEL"], sha, env["BRANCH"], env["GITHUB_RUN_ID"])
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
