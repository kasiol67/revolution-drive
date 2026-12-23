"""Inside Bubblewrap only. Keep raw output inside this process."""
import json
import os
from pathlib import Path
import re
import subprocess as sp
import sys
import traceback
import inputs
import locale_tests
import workflow_tests


def execute():
    if not os.environ.get("DISPLAY") or not os.environ.get("DBUS_SESSION_BUS_ADDRESS") or not __debug__:
        return 2
    cases = json.loads(Path("scripts/cases.json").read_text())
    ids = re.findall(r"^\| ([A-Z]{2}\d{2}) \|", Path("docs/tests.md").read_text(), re.M)
    required = {f"{prefix}{number:02}" for prefix, total in dict(FS=9,TR=5,EX=5,CF=3,GD=5,RC=3,AU=6,UI=2,ST=2,PK=1,DC=1,LC=8,CI=8).items()
                for number in range(1,total+1)}
    failures, blocked, executed, ignored, failed_tests = [], [], set(), set(), set()
    if set(cases) != required or sorted(ids) != sorted(required):
        blocked.append("case map differs from required inventory")
    baseline = set(Path("scripts/rust-baseline.txt").read_text().splitlines())

    def command(cmd, rust=False):
        result = sp.run(cmd.split(), stdout=sp.PIPE, stderr=sp.STDOUT, text=True, errors="replace", timeout=1800)
        if result.returncode:
            failures.append(cmd)
            # Do not expose provider output, test messages, values or diff contents.
            for line in result.stdout.splitlines():
                if detail := locale_tests.diagnostic(line):
                    print(detail,flush=True)
                if re.match(r"^\s*--> crates/[\w./-]+\.rs:\d+:\d+$", line):
                    print(line.strip())
                if re.match(r"^error\[E\d+\]", line):
                    print(line.split(":")[0])
        if rust:
            target = None
            for line in result.stdout.splitlines():
                match = re.search(r"Running (?:unittests |tests/).*?\(/target/debug/deps/(.+)-[0-9a-f]+\)",line)
                if match:
                    target = match[1]
                match = re.match(r"test ([\w:]+) \.\.\. (ok|FAILED|ignored)",line)
                if match and target:
                    name = f"{target}/{match[1]}"
                    {"ok":executed,"FAILED":failed_tests,"ignored":ignored}[match[2]].add(name)
                if re.search(r"[1-9]\d* filtered out",line) and "--ignored" not in cmd:
                    blocked.append("filtered workspace tests")
        print("FAIL" if result.returncode else "OK",cmd,flush=True)

    def check(name, func):
        try:
            func()
            executed.add(name)
        except Exception as error:
            location = traceback.extract_tb(error.__traceback__)[-1]
            print("FAIL",name,type(error).__name__,Path(location.filename).name,location.lineno,flush=True)
            failures.append(name)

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
    if "inputs.package" in failures:
        # Never build sources containing credential material.
        try:
            inputs.scan(Path("."))
        except ValueError:
            print("FAIL unsafe build inputs")
            return 1
    command("cargo fmt --all -- --check")
    command("cargo clippy --workspace --all-targets --locked --offline -- -D warnings")
    command("cargo test --workspace --locked --offline --no-fail-fast", True)
    command("cargo test --locked --offline -p revolution-drive-adapter-dbus -- --ignored client_controls_the_served_host", True)
    command("cargo build --workspace --locked --offline")
    ignored -= executed
    classified = {"revolution_drive_adapter_fuse/tests::mounts_reads_and_unmounts",
                  "revolution_drive_adapter_keyring/tests::stores_loads_and_deletes_token"}
    if ignored != classified:
        blocked.append("unexpected ignore inventory")
    if baseline-executed:
        blocked.append(f"absent baseline tests={len(baseline-executed)}")
    if failed_tests:
        failures.extend(sorted(failed_tests))
    rust = sum("/" in name for name in executed)
    print(f"Rust passed={rust} failed={len(failed_tests)} ignored={len(ignored)} missing={len(baseline-executed-failed_tests)}")
    check("locale_tests.lc01_report",locale_tests.lc01_report)
    check("locale_tests.startup",locale_tests.startup)
    check("locale_tests.authentication",locale_tests.authentication)
    check("locale_tests.lc02",locale_tests.lc02)
    check("locale_tests.lc05",locale_tests.lc05)
    counts = dict(PASS=0, FAIL=0, PARTIAL=0, MISSING=0)
    for case in sorted(required):
        row=cases.get(case,{})
        names=set(row.get("tests",[]))
        missing=names-executed
        status = ("FAIL" if names.intersection(failures) else "MISSING" if not names or missing
                  else "PARTIAL" if row.get("gap") else "PASS")
        counts[status]+=1
        print(case,status," ".join(sorted(names & executed)),flush=True)
        if missing:
            blocked.append(f"{case} missing={len(missing)}")
    print("Cases",len(required),counts, "Locales",sorted(p.name for p in inputs.LOCALES.iterdir()))
    print("Failure groups",failures,"Incomplete checks",blocked)
    print("FUSE and desktop Secret Service: pending. Google sign-in: manual only. Bundle: not requested.")
    if failures or counts["FAIL"]:
        print("FAIL")
        return 1
    if blocked or counts["PARTIAL"] or counts["MISSING"]:
        print("BLOCKED")
        return 2
    print("PASS")
    return 0


if __name__ == "__main__":
    sys.exit(execute())
