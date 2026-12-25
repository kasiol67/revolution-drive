"""Inside Bubblewrap only. Keep raw output inside this process."""
from contextlib import redirect_stdout
import json
import os
from pathlib import Path
import re
import subprocess as sp
import sys
import time
import traceback
import evidence
import evidence_tests
import inputs
import locale_tests
import workflow_tests


def run_check(name, func, diagnostic=True):
    try:
        func()
        return True
    except Exception as error:
        if diagnostic:
            location = traceback.extract_tb(error.__traceback__)[-1]
            print("FAIL", name, type(error).__name__, Path(location.filename).name, location.lineno, flush=True)
        return False


def execute():
    if not os.environ.get("DISPLAY") or not os.environ.get("DBUS_SESSION_BUS_ADDRESS") or not __debug__:
        return 2
    executed, failed, ignored = set(), set(), set()
    commands, errors, blocked = [], [], set()

    def observations():
        return dict(passed=sorted(executed), failed=sorted(failed), ignored=sorted(ignored),
                    commands=commands, errors=errors, blocked=sorted(blocked))

    def elapsed(name, start):
        seconds = time.monotonic() - start
        if os.environ.get("RD_LOCAL_TIMINGS") == "1" and (name.startswith("cargo ") or seconds >= 1):
            print(f"Timing {seconds:.3f}s | {name}", flush=True)

    def command(cmd, rust=False):
        start = time.monotonic()
        result = sp.run(cmd.split(), stdout=sp.PIPE, stderr=sp.STDOUT, text=True, errors="replace", timeout=1800)
        elapsed(cmd, start)
        if rust and os.environ.get("RD_LOCAL_TIMINGS") == "1":
            duration = re.search(r"^ +Finished `test` profile [^\n]* target\(s\) in ((?:[0-9]+m )?[0-9]+(?:\.[0-9]+)?s)$",
                                 result.stdout, re.MULTILINE)
            if duration:
                print(f"Cargo test build (included above) | {duration[1]}", flush=True)
        if result.returncode:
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
                if re.search(r"[1-9]\d* filtered out",line) and "--ignored" not in cmd:
                    blocked.add("filtered workspace tests")
            if rerun:
                if seen != {evidence.BUS} or evidence.BUS not in ignored:
                    blocked.add("missing isolated D-Bus rerun")
                ignored.difference_update(seen & (executed | failed))
            elif ignored != evidence.IGNORES | {evidence.BUS}:
                blocked.add("unexpected workspace ignores")
        print("FAIL" if result.returncode else "OK",cmd,flush=True)

    def check(name, func):
        start = time.monotonic()
        if run_check(name, func):
            executed.add(name)
        else:
            failed.add(name)
        elapsed(name, start)

    check("inputs.package",inputs.package)
    check("inputs.docs",inputs.docs)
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
    check("locale_tests.lc01_report",locale_tests.lc01_report)
    check("locale_tests.startup",locale_tests.startup)
    check("locale_tests.recovery",locale_tests.recovery)
    check("locale_tests.authentication",locale_tests.authentication)
    check("locale_tests.lc02",locale_tests.lc02)
    check("locale_tests.lc05",locale_tests.lc05)
    return observations()


if __name__ == "__main__":
    with evidence.observation_channel() as channel, redirect_stdout(sys.stderr):
        result = execute()
        if not isinstance(result, dict):
            sys.exit(2)
        json.dump(result, channel)
