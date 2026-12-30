"""Freeze the work tree and run the complete suite in a disposable Linux namespace."""
import hashlib
import json
import os
from pathlib import Path
import shutil
import resource
import threading
import stat
import subprocess as sp
import sys
import tempfile
import time

sys.path.insert(0, str(Path(__file__).resolve().parent))
import evidence
import runtime_env

ROOT = Path.cwd()
SEED = 673103
_LAST_RUN_META = {}


def git(*args):
    return sp.check_output(["git", *args])


def fingerprint(snapshot=None):
    digest = hashlib.sha256()
    # Index and current files are distinct inputs. Include deletions and file modes.
    digest.update(git("ls-files", "-s", "-z"))
    for name in sorted(set(git("ls-files", "-co", "--exclude-standard", "-z").split(b"\0")) - {b""}):
        path = ROOT / os.fsdecode(name)
        digest.update(name + b"\0")
        if path.resolve() != path:
            raise ValueError("symlink in test inputs")
        if not path.exists():
            digest.update(b"deleted")
            continue
        mode = path.stat().st_mode
        if not stat.S_ISREG(mode):
            raise ValueError("non-regular input")
        data, _ = runtime_env.read_regular_nofollow(path)
        digest.update(str(mode & 0o111).encode() + hashlib.sha256(data).digest())
        if snapshot:
            dest = snapshot / path.relative_to(ROOT)
            dest.parent.mkdir(parents=True, exist_ok=True)
            dest.write_bytes(data)
            dest.chmod(0o755 if mode & 0o111 else 0o644)
    return digest.hexdigest()


def identity(sha, digest):
    result = dict(sha=sha, head=sha, digest=digest, seed=SEED)
    env = os.environ
    if env.get("GITHUB_ACTIONS") != "true":
        return result
    require = evidence.require
    require(sha == env["GITHUB_SHA"] and not git("status", "--porcelain", "-uall"),
            "dirty or different Actions checkout")
    event = env["GITHUB_EVENT_NAME"]
    ref = env["GITHUB_REF"]
    payload = json.loads(Path(env["GITHUB_EVENT_PATH"]).read_bytes())
    if event == "pull_request":
        pr = payload["pull_request"]
        headers = git("cat-file", "-p", "HEAD").split(b"\n\n", 1)[0]
        parents = [line.split()[1].decode() for line in headers.splitlines() if line.startswith(b"parent ")]
        require(ref == f"refs/pull/{pr['number']}/merge" and parents == [pr["base"]["sha"], pr["head"]["sha"]],
                "wrong PR merge parents")
        result["head"] = pr["head"]["sha"]
    elif event == "push":
        require(ref == "refs/heads/dev" and sha == payload["after"], "wrong push revision")
    else:
        require(event == "workflow_dispatch" and ref in ("refs/heads/dev", "refs/heads/main")
                and sha == payload["inputs"]["expected_sha"], "wrong manual revision")
    return dict(result, event=event, ref=ref, repository=env["GITHUB_REPOSITORY"],
                run=env["GITHUB_RUN_ID"], attempt=env["GITHUB_RUN_ATTEMPT"],
                workflow=env["GITHUB_WORKFLOW_REF"])


def local_options(env):
    # Local acceleration is opt-in and disabled in CI.
    if env.get("GITHUB_ACTIONS") or env.get("CI") or env.get("RD_HOSTED_BOOTSTRAP") == "1":
        return False, False
    return bool(env.get("RD_TARGET") and env.get("RD_LOCAL_INCREMENTAL") == "1"), bool(env.get("RD_REPORT"))


def run(work, *, partial=None, repair=None):
    target = Path(os.environ.get("RD_TARGET", work / "target")).absolute()
    if os.environ.get("RD_HOSTED_BOOTSTRAP") == "1" and "RD_TARGET" in os.environ:
        raise ValueError("hosted bootstrap requires disposable GitHub runner storage")
    with runtime_env.locked_target(target, ROOT):
        return _run_locked(work, partial=partial, repair=repair)


def _run_locked(work, *, partial, repair):
    snapshot = work / "src"
    head = git("rev-parse", "HEAD").decode().strip()
    digest = fingerprint(snapshot)
    source = identity(head, digest)
    print(f"branch={git('branch','--show-current').decode().strip()} base={head} digest={digest} seed={SEED}", flush=True)
    cargo = Path(os.environ.get("CARGO_HOME", Path.home() / ".cargo")).absolute()
    registry = runtime_env.validate_cargo_home(cargo)
    hosted = os.environ.get("RD_HOSTED_BOOTSTRAP") == "1"
    target = Path(os.environ.get("RD_TARGET", work / "target")).absolute()
    incremental, timing = local_options(os.environ)
    cache_meta = {
        "schema": 1,
        "rust_version": runtime_env.cargo_toolchain_version(ROOT),
        "incremental": bool(incremental),
        "profile": "hosted" if hosted else "local",
    }
    _, cache_class = runtime_env.ensure_test_target(
        target,
        repo_root=ROOT,
        require_under_tmp=True,
        cache_meta=cache_meta,
    )
    telemetry = runtime_env.collect_telemetry(target)
    prev_oom: dict[str, int] = {}
    oom_path: Path | None = None
    if not hosted and not os.environ.get("GITHUB_ACTIONS") and not os.environ.get("CI"):
        state_home = Path(os.environ.get("XDG_STATE_HOME", str(Path.home() / ".local/state")))
        oom_path = state_home / "revolution-drive-dev" / "timings" / "oom-state.json"
        if Path("/tmp") not in oom_path.parents and not oom_path.is_relative_to(ROOT):
            try:
                prev_oom = runtime_env.load_previous_oom_events(oom_path)
            except (OSError, ValueError):
                prev_oom = {}
    admission = runtime_env.evaluate_admission(telemetry, previous_oom_events=prev_oom or None)
    if oom_path is not None and runtime_env.complete_events(telemetry.get("memory_events")):
        try:
            runtime_env.save_oom_events(oom_path, telemetry["memory_events"], repo_root=ROOT)
        except (OSError, ValueError):
            pass
    if not hosted and not admission["allow"]:
        raise ValueError("resource admission blocked: " + ", ".join(admission["reasons"]))
    concurrency = runtime_env.resolve_local_concurrency(os.environ, admission, hosted=hosted)
    # Hosted Ubuntu restricts network setup in unprivileged user namespaces.
    # Limit privileged setup to Bubblewrap, never a project script or build tool.
    if hosted:
        if os.environ.get("RD_RUNNER_TYPE") != "github-hosted" or "RD_TARGET" in os.environ:
            raise ValueError("hosted bootstrap requires disposable GitHub runner storage")
        # Mapped users must be able to traverse the temporary parent. Allow
        # traversal without directory listing on this single-use runner only.
        runtime_env.reject_escaping_symlinks(registry)
        work.chmod(0o711)
        copy=work/"registry"
        shutil.copytree(registry,copy,symlinks=True)
        registry=copy
        for tree in (registry,snapshot):
            tree.chmod(0o755)
            for path in tree.rglob("*"):
                if not path.is_symlink():
                    path.chmod(0o755 if path.is_dir() or path.stat().st_mode & 0o111 else 0o644)
        args=["sudo","-n","/usr/bin/bwrap","--unshare-all","--uid","1001","--gid","1001","--cap-drop","ALL"]
    else:
        args=["bwrap","--unshare-all"]
    args += ["--die-with-parent", "--new-session", "--clearenv",
            "--ro-bind", "/usr", "/usr", "--symlink", "usr/bin", "/bin",
            "--symlink", "usr/lib", "/lib", "--symlink", "usr/lib64", "/lib64",
            "--proc", "/proc", "--dev", "/dev", "--tmpfs", "/tmp", "--tmpfs", "/run",
            "--dir", "/home/test", "--dir", "/run/test", "--chdir", "/src"]
    uid,gid = (1001,1001) if hosted else (os.getuid(),os.getgid())
    system_files={"passwd":f"test:x:{uid}:{gid}:Isolated test:/home/test:/bin/bash\n",
              "group":f"test:x:{gid}:\n", "hosts":"127.0.0.1 localhost\n::1 localhost\n",
              "machine-id":"1234567890abcdef1234567890abcdef\n"}
    for entry,contents in system_files.items():
        path=work/entry
        path.write_text(contents)
        path.chmod(0o644)
        args += ["--ro-bind",str(path),"/etc/"+entry]
    for entry in ("ld.so.cache", "fonts", "dbus-1", "alternatives", "xdg"):
        path = "/etc/" + entry
        args += ["--ro-bind-try", path, path]
    for path, dest in [(snapshot, "/src"), (registry, "/cargo/registry")]:
        args += ["--ro-bind", str(path), dest]
    args += ["--tmpfs","/target"] if hosted else ["--bind", str(target), "/target"]
    tools = "/usr/bin:/bin"
    if shutil.which("rustup") and not str(Path(shutil.which("rustc")).resolve()).startswith("/usr/"):
        sysroot = sp.check_output(["rustc", "--print", "sysroot"], text=True).strip()
        if hosted:
            runtime_env.reject_escaping_symlinks(Path(sysroot))
            rust=work/"rust"
            shutil.copytree(sysroot,rust,symlinks=True)
            rust.chmod(0o755)
            for path in rust.rglob("*"):
                if not path.is_symlink():
                    path.chmod(0o755 if path.is_dir() or path.stat().st_mode & 0o111 else 0o644)
            sysroot=str(rust)
        args += ["--ro-bind", sysroot, "/rust"]
        tools = "/rust/bin:" + tools
    incremental = incremental and (target.stat().st_mode & 0o077) == 0
    _LAST_RUN_META.clear()
    _LAST_RUN_META.update(runtime_env.run_metadata(
        ROOT, target, partial or "FULL", admission, concurrency, incremental=incremental,
        hosted=hosted, cache=cache_class))
    _LAST_RUN_META["timing_enabled"] = timing
    if timing:
        print(
            f"Local build | persistent target={bool(os.environ.get('RD_TARGET'))} | incremental={incremental}"
            f" | cache={cache_class} | tier={admission['tier']} | cpus={admission['caps']['effective_cpus']}"
            f" | build_jobs={concurrency['build_jobs']} | test_threads={concurrency['test_threads']}"
            f" | tmpfs_virtual={admission['caps']['tmpfs_exceeds_memory']}",
            flush=True,
        )
        args += ["--setenv", "RD_LOCAL_TIMINGS", "1"]
    env = dict(PATH=tools, HOME="/home/test", CARGO_HOME="/cargo", CARGO_TARGET_DIR="/target",
               CARGO_NET_OFFLINE="true", CARGO_BUILD_JOBS=str(concurrency["build_jobs"]), CARGO_PROFILE_DEV_DEBUG="0",
               CARGO_INCREMENTAL="1" if incremental else "0", XDG_RUNTIME_DIR="/run/test", XDG_DATA_HOME="/home/test/data",
               XDG_CACHE_HOME="/home/test/cache", XDG_CONFIG_HOME="/home/test/config",
               LANG="C.UTF-8", GTK_A11Y="none", GSK_RENDERER="cairo", RD_SEED=str(SEED),
               PYTHONDONTWRITEBYTECODE="1")
    if not hosted and admission["tier"] == "normal" and concurrency["nested_workers"] == 2:
        env["RD_NESTED_WORKERS"] = "2"
    else:
        env["RD_NESTED_WORKERS"] = "1"
    if not hosted and concurrency["test_threads"] > 0:
        env["RUST_TEST_THREADS"] = str(concurrency["test_threads"])
    if partial is not None:
        evidence.require(not hosted and partial in ("QUICK", "TARGETED"), "unsupported partial scope")
        env["RD_PARTIAL"] = partial
        if repair is not None:
            evidence.require(partial == "TARGETED", "invalid repair scope")
            env["RD_REPAIR"] = json.dumps(repair, sort_keys=True)
    for key, value in env.items():
        args += ["--setenv", key, value]
    if hosted:
        args += ["--setenv","RD_HOSTED","1"]
    if not hosted:
        # A dedicated read-only directory contains only bounded numeric limits.
        limits = work / "admission"
        limits.mkdir(mode=0o700)
        args += ["--ro-bind", str(limits), "/run/rd-admission"]
    args += ["/bin/bash", "-ec", """
        if [ "${RD_HOSTED:-}" = 1 ]; then
            test "$(id -u)" = 1001
            grep -Eq '^CapEff:[[:space:]]+0+$' /proc/self/status
            grep -Eq '^NoNewPrivs:[[:space:]]+1$' /proc/self/status
        fi
        test "$(awk -F: 'NR>2{print $1}' /proc/net/dev | xargs)" = lo
        chmod 700 /run/test
        mkdir -m700 "$XDG_DATA_HOME" "$XDG_CONFIG_HOME" "$XDG_CACHE_HOME"
        exec dbus-run-session -- xvfb-run -a python3 -B scripts/suite.py
    """]
    if hosted:
        return source, observations(args)
    stop = threading.Event()
    samples = []
    denied = threading.Event()
    initial_events = telemetry["memory_events"]

    def refresh():
        try:
            stamp = time.monotonic_ns()
            current = runtime_env.collect_telemetry(target)
            value = current["memory_current_bytes"]
            if value is not None:
                samples.append(value)
            caps = runtime_env.group_limits(current, initial_events, concurrency)
            if not caps[0]:
                denied.set()
            row = (stamp, *((0, 0, 0) if denied.is_set() else caps))
            staging = limits / "update"
            staging.write_bytes(json.dumps(row).encode())
            staging.replace(limits / "limits")
        except (OSError, KeyError, TypeError, ValueError):
            denied.set()

    def sample():
        while not stop.wait(0.25):
            refresh()

    refresh()
    evidence.require(not denied.is_set(), "resource admission blocked before sandbox")
    sampler = threading.Thread(target=sample, daemon=True)
    sampler.start()
    start = time.monotonic()
    try:
        observed = observations(args)
    finally:
        stop.set()
        sampler.join()
    refresh()
    if denied.is_set():
        observed["blocked"] = sorted(set(observed["blocked"]) | {"resource admission blocked"})
    if not timing:
        return source, observed
    peak = resource.getrusage(resource.RUSAGE_CHILDREN).ru_maxrss
    _LAST_RUN_META.update(max_child_rss_kib=peak, sampled_cgroup_peak_bytes=max(samples, default=None),
                          memory_samples=len(samples), sandbox_elapsed_s=round(time.monotonic()-start, 4))
    print("RD_RESOURCES_JSON " + json.dumps(_LAST_RUN_META, sort_keys=True), flush=True)
    return source, observed


def observations(args):
    # sudo closes extra FDs. Pass only an unlinked, empty file on stdin.
    # Launchers may merge stdout and stderr. Neither carries machine evidence.
    with tempfile.TemporaryFile(dir="/tmp") as channel:
        result = sp.run(args, timeout=3600, stdin=channel)
        evidence.require(result.returncode == 0, "namespace or process failure")
        evidence.require(0 < os.fstat(channel.fileno()).st_size <= 4 * 1024 * 1024,
                         "missing or oversized execution evidence")
        channel.seek(0)
        return evidence.parse(channel.read())


def record_timing(elapsed_s, readiness, digest):
    if (not _LAST_RUN_META.get("timing_enabled") or _LAST_RUN_META.get("workload_kind") not in ("FULL", "TARGETED")
            or os.environ.get("GITHUB_ACTIONS") or os.environ.get("CI")):
        return
    state_home = Path(os.environ.get("XDG_STATE_HOME", str(Path.home() / ".local/state")))
    path = Path(os.environ.get("RD_TIMING_HISTORY", state_home / "revolution-drive-dev/timings/history.json")).absolute()
    if Path("/tmp") in path.parents or path.is_relative_to(ROOT):
        return
    sample = dict(elapsed_s=round(elapsed_s, 3), regression="PASS", release=readiness, digest=digest,
                  timestamp_utc=time.strftime("%Y-%m-%dT%H:%M:%SZ", time.gmtime()),
                  warmup=_LAST_RUN_META["cache_class"] == "cold")
    meta = dict(_LAST_RUN_META)
    for k in ("sandbox_elapsed_s", "max_child_rss_kib", "sampled_cgroup_peak_bytes", "memory_samples"):
        sample[k] = meta.pop(k, None)
    try:
        result = runtime_env.update_timing_history(path, meta, sample, repo_root=ROOT)
        if result["warning"]:
            print("Timing warning | slowdown_detected", json.dumps(result["warning"], sort_keys=True), flush=True)
    except (OSError, ValueError) as exc:
        print(f"Timing warning | history_update_failed {type(exc).__name__}", flush=True)


def collect():
    # A setup or cleanup error and a coverage gap can both return 2. Never
    # expose usable evidence until the namespace and its storage are gone.
    # Selection is scoped to this launch, including a failed setup or an injected runner.
    _LAST_RUN_META.clear()
    _LAST_RUN_META["engine"] = "classic"
    t_start = time.monotonic()
    with tempfile.TemporaryDirectory(prefix="rd-tests-", dir="/tmp") as tmp:
        source, observed = run(Path(tmp))
    elapsed_s = time.monotonic() - t_start
    floor = evidence.baseline(git)
    evidence.require(identity(git("rev-parse", "HEAD").decode().strip(), fingerprint()) == source,
                     "source changed during run")
    document = evidence.report(source, observed, floor)
    data = json.dumps(document, sort_keys=True, indent=2).encode()
    code = document["verdict"]["code"]
    verified = evidence.verify(data, source, floor, code)
    destination = os.environ.get("RD_REPORT")
    if destination:
        path = Path(destination).absolute()
        evidence.require(not path.is_relative_to(ROOT),
                         "keep reports outside the checkout without symlinks")
        runtime_env.atomic_write_private(path, data, allow_replace=False, mode=0o600)
    if verified["verdict"]["regression"] == "PASS":
        record_timing(elapsed_s, verified["verdict"]["release"], source["digest"])
    print(evidence.summary(verified, brief=local_options(os.environ)[1]), flush=True)
    return code


def check(mode, code=None):
    """Reconstruct the verdict from this checkout, never from a console summary."""
    env = os.environ
    sha = git("rev-parse", "HEAD").decode().strip()
    source = identity(sha, fingerprint())
    evidence.require("run" in source and mode in ("regression", "release", "readiness"), "invalid gate")
    data = (Path(env["RUNNER_TEMP"]) / "regression.json").read_bytes()
    if mode == "readiness":
        code = int(env["RECEIPT"].split(".")[-1])
    document = evidence.verify(data, source, evidence.baseline(git), code)
    receipt = f"{source['run']}.{source['attempt']}.{hashlib.sha256(data).hexdigest()}.{code}"
    if mode == "readiness":
        evidence.require(receipt == env["RECEIPT"], "wrong regression report")
    summary = evidence.summary(document)
    if mode == "readiness":
        print(summary)
    with open(env["GITHUB_STEP_SUMMARY"], "a") as out:
        print(summary, file=out)
    verdict = document["verdict"]
    if verdict["regression" if mode == "regression" else "release"] != "PASS":
        return 1
    with open(env["GITHUB_OUTPUT"], "a") as out:
        print(f"tested={sha}\nreceipt={receipt}", file=out)
    return 0


if __name__ == "__main__":
    start = time.time()
    print("start", time.strftime("%Y-%m-%dT%H:%M:%SZ", time.gmtime()), os.uname().machine, flush=True)
    try:
        if len(sys.argv) > 1:
            rc = check(sys.argv[1], int(sys.argv[2]) if len(sys.argv) == 3 else None)
        else:
            rc = collect()
    except (OSError, ValueError, KeyError, TypeError, sp.SubprocessError) as error:
        detail = str(error) if type(error) is ValueError else type(error).__name__
        print("Regression Tests BLOCKED · Release Readiness BLOCKED · setup or evidence error", detail)
        rc = 2
    print("duration", round(time.time() - start, 1), "seconds", "status", rc)
    sys.exit(rc)
