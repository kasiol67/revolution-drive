"""Inside Bubblewrap only. Keep raw output inside this process."""
from concurrent.futures import ThreadPoolExecutor
from contextlib import redirect_stdout
import json
import os
from pathlib import Path
import re
import subprocess as sp
import sys
import traceback
import tempfile
import evidence
import evidence_tests
import inputs
import locale_tests
import runtime_env
import workflow_tests


def run_check(name, func, diagnostic=True):
    try:
        func()
        return True
    except (runtime_env.ResourceBlocked, runtime_env.ChildInterrupted):
        raise
    except Exception as error:
        if isinstance(error, sp.CalledProcessError):
            runtime_env.child_status(error.returncode)
        if diagnostic:
            location = traceback.extract_tb(error.__traceback__)[-1]
            print("FAIL", name, type(error).__name__, Path(location.filename).name, location.lineno, flush=True)
        return False


def unexpected_filter(line, cmd, repair=False):
    """Only the isolated bus probe and an exact repair command may filter tests."""
    if not re.search(r"\b[1-9]\d* filtered out\b", line):
        return False
    if cmd == "cargo test --locked --offline -p revolution-drive-adapter-dbus -- --ignored client_controls_the_served_host":
        return False
    return not (repair and " -- --exact " in cmd and "--workspace" not in cmd)


def execute():
    if not os.environ.get("DISPLAY") or not os.environ.get("DBUS_SESSION_BUS_ADDRESS") or not __debug__:
        return 2
    executed, failed, ignored = set(), set(), set()
    commands, errors, blocked = [], [], set()
    timings = runtime_env.IntervalTracker()
    emit_timings = os.environ.get("RD_LOCAL_TIMINGS") == "1"

    if emit_timings:
        limits = {name: os.environ.get(name) for name in ("RUST_TEST_THREADS", "CARGO_BUILD_JOBS", "CARGO_INCREMENTAL", "RD_NESTED_WORKERS")}
        print("RD_SANDBOX_JSON " + json.dumps(limits, sort_keys=True), flush=True)

    def observations():
        if emit_timings:
            summary = timings.to_summary()
            print("RD_TIMINGS_JSON " + json.dumps(summary, sort_keys=True, separators=(",", ":")), flush=True)
        return dict(passed=sorted(executed), failed=sorted(failed), ignored=sorted(ignored),
                    commands=commands, errors=errors, blocked=sorted(blocked))

    def elapsed(name, start, *, kind="step", parent=None, measured=True, meta=None):
        end = timings.now()
        entry = timings.record(name, start, end, kind=kind, parent=parent, measured=measured, meta=meta)
        if emit_timings and (name.startswith("cargo ") or entry["duration_s"] >= 1):
            print(f"Timing {entry['duration_s']:.3f}s | {name}", flush=True)

    def command(cmd, rust=False):
        start = timings.now()
        env = os.environ.copy()
        with tempfile.TemporaryDirectory(prefix="rd-volume-") as metrics:
            if rust and emit_timings:
                env["RD_VOLUME_METRICS"] = metrics
            from contextlib import nullcontext
            gate = runtime_env.heavy_group(env) if cmd.startswith("cargo ") else nullcontext(env)
            with gate as admitted:
                result = sp.run(cmd.split(), stdout=sp.PIPE, stderr=sp.STDOUT, text=True, errors="replace",
                                timeout=1800, env=admitted)
            if rust and emit_timings:
                samples = {}
                for path in Path(metrics).iterdir():
                    data, _ = runtime_env.read_regular_nofollow(path, 96)
                    label, ns = data.decode("ascii").split()
                    if label not in ("private_home", "child_start", "volume_child", "sqlite_init",
                                     "sqlite_copy_pair", "sqlite_fresh_pair") or not ns.isdecimal():
                        raise ValueError("invalid private fixture sample")
                    samples.setdefault(label, []).append(int(ns))
                if samples:
                    print("RD_VOLUME_JSON " + json.dumps({k: sorted(v) for k, v in samples.items()}), flush=True)
        elapsed(cmd, start, kind="command")
        if rust and emit_timings:
            duration = re.search(r"^ +Finished `test` profile [^\n]* target\(s\) in ((?:([0-9]+)m )?([0-9]+(?:\.[0-9]+)?)s)$",
                                 result.stdout, re.MULTILINE)
            if duration:
                mins = int(duration[2]) if duration[2] else 0
                secs = float(duration[3])
                build_s = mins * 60.0 + secs
                timings.record(cmd + "#cargo_build", start, start + build_s, kind="cargo_build", parent=cmd, measured=True)
                print(f"Cargo test build (included above) | {duration[1]}", flush=True)
        if runtime_env.child_status(result.returncode):
            errors.append(cmd)
            # Do not expose provider output, test messages, values or diff contents.
            for line in result.stdout.splitlines():
                if detail := locale_tests.diagnostic(line):
                    print(detail,flush=True)
                if re.match(r"^\s*--> crates/[\w./-]+\.rs:\d+:\d+$", line):
                    print(line.strip())
                if re.match(r"^error\[E\d+\]", line):
                    print(line.split(":")[0])
        else:
            commands.append(cmd)
        if rust:
            rerun = "--ignored" in cmd
            seen = set()
            target = None
            for line in result.stdout.splitlines():
                match = re.search(r"Running (?:unittests |tests/).*?\(/target/debug/deps/(.+)-[0-9a-f]+\)",line)
                if match:
                    target = match[1]
                match = re.match(r"test ([\w:]+) \.\.\. (ok|FAILED|ignored)",line)
                if match and target:
                    name = f"{target}/{match[1]}"
                    if name in seen:
                        blocked.add("duplicate Rust result")
                    seen.add(name)
                    {"ok":executed,"FAILED":failed,"ignored":ignored}[match[2]].add(name)
                if unexpected_filter(line, cmd, bool(os.environ.get("RD_REPAIR"))):
                    blocked.add("filtered workspace tests")
            if rerun:
                if seen != {evidence.BUS} or evidence.BUS not in ignored:
                    blocked.add("missing isolated D-Bus rerun")
                ignored.difference_update(seen & (executed | failed))
            elif os.environ.get("RD_PARTIAL"):
                if ignored:
                    blocked.add("unexpected partial ignores")
            elif ignored != evidence.IGNORES | {evidence.BUS}:
                blocked.add("unexpected workspace ignores")
        print("FAIL" if result.returncode else "OK",cmd,flush=True)

    def check(name, func):
        start = timings.now()
        if run_check(name, func):
            executed.add(name)
        else:
            failed.add(name)
        elapsed(name, start, kind="check")

    def stages():
        check("inputs.package",inputs.package)
        check("inputs.docs",inputs.docs)
        partial = os.environ.get("RD_PARTIAL")
        if partial:
            if partial == "QUICK" or "inputs.package" in failed:
                return observations()
            if partial != "TARGETED":
                raise ValueError("unapproved scope")
            import test_plan
            commands_to_run = test_plan.GUI_COMMANDS
            repaired = os.environ.get("RD_REPAIR")
            gui = True
            if repaired:
                spec = json.loads(repaired)
                _, commands_to_run = test_plan.repair_scope(**spec)
                gui = spec["gui"]
            for cmd in commands_to_run:
                if gui and cmd == test_plan.GUI_COMMANDS[-1]:
                    # Building isolated fixtures replaces the ordinary executable.
                    check("locale_tests.reject_volatile", locale_tests.reject_volatile)
                command(cmd, rust=cmd.startswith("cargo test "))
                if gui and cmd == test_plan.GUI_COMMANDS[-1]:
                    check("locale_tests.startup", locale_tests.startup)
            return observations()
        for path in sorted(Path("scripts").glob("*.sh")):
            command("bash -n " + str(path))
        for path in sorted(Path("packaging").glob("*.sh")):
            command("bash -n " + str(path))
        command("sh -n flatpak/fusermount3-host")
        command(f"desktop-file-validate data/{inputs.APP}.desktop")
        command(f"appstreamcli validate --no-net data/{inputs.APP}.metainfo.xml")
        command("glib-compile-resources --sourcedir=data --generate-dependencies data/resources.gresource.xml")
        for number in range(1,9):
            name = f"ci{number:02}"
            check("workflow_tests."+name,getattr(workflow_tests,name))
        check("workflow_tests.lc08",workflow_tests.lc08)
        check("evidence_tests.verdicts", lambda: evidence_tests.verdicts(run_check))
        if "inputs.package" in failed:
            # Never build sources containing credential material.
            try:
                inputs.scan(Path("."))
            except ValueError:
                print("FAIL unsafe build inputs")
                return observations()
        command("cargo fmt --all -- --check")
        command("cargo clippy --workspace --all-targets --locked --offline -- -D warnings")
        command("cargo test --workspace --locked --offline --no-fail-fast", True)
        command("cargo test --locked --offline -p revolution-drive-adapter-dbus -- --ignored client_controls_the_served_host", True)
        command("cargo build --workspace --locked --offline")
        check("locale_tests.reject_volatile",locale_tests.reject_volatile)
        command("cargo build --workspace --locked --offline --features revolution-drive-composition/isolated-fixtures")
        with ThreadPoolExecutor(max_workers=1) as pool:
            # Only the disposable LC05 workspace may overlap independent checks.
            worker = pool.submit(locale_tests.lc05_fixture) if os.environ.get("RD_NESTED_WORKERS") == "2" else None
            check("locale_tests.lc01_report",locale_tests.lc01_report)
            check("locale_tests.startup",locale_tests.startup)
            check("locale_tests.recovery",locale_tests.recovery)
            check("locale_tests.authentication",locale_tests.authentication)
            check("locale_tests.lc02",locale_tests.lc02)
            check("locale_tests.lc05", lambda: locale_tests.lc05(worker))
        return observations()

    try:
        return stages()
    except runtime_env.ChildInterrupted as error:
        blocked.add(str(error))
        return observations()
    except runtime_env.ResourceBlocked:
        blocked.add("resource admission blocked")
        return observations()


if __name__ == "__main__":
    with evidence.observation_channel() as channel, redirect_stdout(sys.stderr):
        result = execute()
        if not isinstance(result, dict):
            sys.exit(2)
        json.dump(result, channel)
