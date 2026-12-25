"""Exercise the actual classifier with in-memory fixtures, separate from the case map."""
from contextlib import redirect_stdout
from copy import deepcopy
import io
import json
import os
from pathlib import Path
import sys
import tempfile
from unittest.mock import patch

import evidence as ev
import regression
from workflow_tests import deny


def check_transport():
    # Simulate a launcher that directs both streams to the same log.
    child = """
import os, sys
sys.path.insert(0, "scripts")
import evidence
os.dup2(1, 2)
with evidence.observation_channel() as channel:
    assert not os.get_inheritable(channel.fileno())
    assert os.read(0, 1) == b""
    if "complete" in sys.argv[1]:
        print("CI05 simulated diagnostic", file=sys.stderr)
        print("CI05 simulated wrapper output")
    channel.write(sys.argv[1])
sys.exit(int(sys.argv[2]))
"""
    def collect(data, code):
        return regression.observations([sys.executable, "-IB", "-c", child, data, str(code)])
    assert collect('{"complete":true}', 0) == {"complete": True}
    for data, code in (("", 0), ("{", 0), ("{}", 1)):
        deny(collect, data, code)


def inventory_history(rows, rust):
    """Both PR parents and the pre-classifier floor contribute assignment checks."""
    legacy = {key: rows[key] for key in ev.LEGACY}
    previous = next(iter(ev.LEGACY_REVISIONS - {ev.STAGE_TWO}))
    revisions = {ev.STAGE_TWO: deepcopy(legacy), previous: deepcopy(legacy),
                 "first-parent": deepcopy(rows), "second-parent": deepcopy(rows)}
    revisions[ev.STAGE_TWO]["FS01"]["tests"].append("original")
    revisions[previous]["RC02"]["tests"].append("legacy")
    revisions["first-parent"]["DB02"]["tests"].append("wal")
    revisions["second-parent"]["DS07"]["tests"].append("short-write")
    inventory = "\n".join(sorted(rust))

    def git(command, *args):
        if command == "rev-parse":
            return b"false"
        if command == "rev-list":
            assert args == ("--full-history", "HEAD", "--", ev.CASES, ev.RUST)
            return "\n".join(revisions).encode()
        if command == "ls-tree":
            return b"evidence"
        assert command == "show"
        revision, path = args[0].split(":")
        return (inventory if path == ev.RUST else json.dumps(revisions[revision])).encode()

    with patch.object(Path, "read_bytes", return_value=json.dumps(rows).encode()), \
            patch.object(Path, "read_text", return_value=inventory):
        _, losses = ev.baseline(git)
        assert set(losses) == {"FS01 lost original", "RC02 lost legacy",
                               "DB02 lost wal", "DS07 lost short-write"}
    deny(ev.inventory, json.dumps(legacy), inventory)
    deny(ev.inventory, json.dumps(legacy), inventory, "later")
    for current, revision in ((legacy, previous), (rows, "later")):
        wrong = current.copy()
        wrong["XX01"] = wrong.pop("FS01")
        deny(ev.inventory, json.dumps(wrong), inventory, revision)
    for prefix in ("VE", "MC", "DB", "DS"):
        missing = rows.copy()
        missing.pop(prefix + "01")
        deny(ev.inventory, json.dumps(missing), inventory)


def verdicts(run_check):
    check_transport()
    local = dict(RD_LOCAL_INCREMENTAL="1", RD_TARGET="/tmp/test", RD_REPORT="/tmp/report")
    assert regression.local_options(local) == (True, True)
    assert regression.local_options({}) == (False, False)
    assert regression.local_options(dict(RD_LOCAL_INCREMENTAL="1")) == (False, False)
    assert regression.local_options(dict(RD_TARGET="/tmp/test", RD_REPORT="/tmp/report")) == (False, True)
    for key in ("CI", "GITHUB_ACTIONS", "RD_HOSTED_BOOTSTRAP"):
        assert regression.local_options(local | {key: "1"}) == (False, False)
    source = dict(sha="a"*64, head="b"*64, run="42", attempt="1", digest="c"*64,
                  repository="fixture", ref="refs/pull/1/merge", event="pull_request")
    rows = {key: {"tests": [f"probe.{key}"]} for key in ev.REQUIRED}
    rows["FS02"]["gap"] = "untested duplicate event"
    rows["GD02"] = {"tests": [], "gap": "unimplemented export"}
    rust = {ev.BUS, "unit/first", "unit/second"}
    inventory_history(rows, rust)
    expected = rows, rust
    floor = expected, []
    passed = sorted(rust | {name for row in rows.values() for name in row["tests"]})
    observed = dict(passed=passed, failed=[], ignored=sorted(ev.IGNORES),
                    commands=sorted(ev.commands()), errors=[], blocked=[])

    def verify(obs, inventory, regression, release, code, cause):
        document = ev.report(source, obs, inventory)
        data = json.dumps(document)
        result = ev.verify(data, source, inventory, code)["verdict"]
        assert (result["regression"], result["release"], result["reason"]) == (regression, release, cause)
        brief = ev.summary(document, brief=True)
        assert f"Regression Tests {regression}" in brief and f"Release Readiness {release}" in brief
        if regression != "PASS":
            assert ev.summary(document) == brief
        elif cause == "coverage":
            assert "untested duplicate event" in ev.summary(document)
            assert "untested duplicate event" not in brief and "RD_REPORT" in brief
        assert data == json.dumps(document)
        return data

    data = verify(observed, floor, "PASS", "BLOCKED", 2, "coverage")
    for field in source:
        deny(ev.verify, data, source | {field: "different"}, floor, 2)
    deny(ev.verify, data, source, floor, 0)
    for invalid in ("", "{}", data[:-1], data.replace('"schema":', '"schema": 1, "schema":'),
                    data.replace('"BLOCKED"', '"PASS"'), data.replace('"ignored"', '"skip"'),
                    data.replace('"unit/first"', '"unit/second"')):
        deny(ev.verify, invalid, source, floor, 2)

    # Exercise a failing assertion through the same check wrapper as the real suite.
    def broken():
        assert False, "synthetic regression"

    assert not run_check("probe.FS02", broken, diagnostic=False)
    subset = [name for name in passed if name != "probe.FS02"]
    failed = observed | dict(passed=subset, failed=["probe.FS02"])
    result = verify(failed, floor, "FAIL", "FAIL", 1, "failure")
    assert ev.parse(result)["verdict"]["cases"]["FS02"]["status"] == "FAIL"
    for change in (dict(passed=subset), dict(passed=subset+["unrelated"]),
                   dict(ignored=["unexpected"]), dict(blocked=["missing tool"]),
                   dict(commands=observed["commands"][1:])):
        verify(observed | change, floor, "BLOCKED", "BLOCKED", 2, "incomplete")

    # A case reference must not hide a missing Rust inventory entry.
    incomplete = deepcopy(expected)
    incomplete[0]["FS01"]["tests"].append("unit/first")
    incomplete[1].remove("unit/first")
    verify(observed, (incomplete, []), "BLOCKED", "BLOCKED", 2, "incomplete")

    for fault in ("pass", "partial", "swap", "remove", "promote"):
        candidate = deepcopy(expected)
        cases, tests = candidate
        if fault == "pass":
            cases["FS01"]["gap"] = cases["FS02"].pop("gap")
        elif fault == "partial":
            cases["GD02"]["tests"], cases["FS02"]["tests"] = cases["FS02"]["tests"], []
        elif fault == "swap":
            a, b = cases["FS01"], cases["FS02"]
            a["tests"], b["tests"] = b["tests"], a["tests"]
        elif fault == "remove":
            tests.remove("unit/second")
            tests.add("unit/replacement")
        else:
            cases["FS02"].pop("gap")
        issues = ev.losses(candidate, expected)
        assert issues
        verify(observed, (candidate, issues), "FAIL", "FAIL", 1, "failure")

    # Reusing a passing check elsewhere cannot certify a new implementation.
    for borrowed in ("probe.FS01", "unit/first"):
        reassigned = deepcopy(expected)
        for key in ("GD02", "FS02"):
            reassigned[0][key].pop("gap")
            reassigned[0][key]["tests"].append(borrowed)
        issues = ev.losses(reassigned, expected)
        assert {problem.split()[0] for problem in issues} == {"GD02", "FS02"}
        verify(observed, (reassigned, issues), "FAIL", "FAIL", 1, "failure")

    full = deepcopy(expected)
    for key in ("GD02", "FS02"):
        full[0][key].pop("gap")
        full[0][key]["tests"].append("extra." + key)
    assert not ev.losses(full, expected) and ev.losses(expected, full)
    complete = observed | dict(passed=passed+["extra.GD02", "extra.FS02"])
    verify(complete, (full, []), "PASS", "PASS", 0, "complete")
    check_actions(observed, floor, failed, complete, (full, []))


def check_actions(gaps, floor, failed, complete, full):
    """Replace Git and Actions metadata, keeping the real report consumer."""
    sha, head, base = "a"*64, "b"*64, "c"*64
    digest = "d"*64
    def git(*args):
        if args == ("rev-parse", "HEAD"):
            return sha.encode()
        if args[0] == "status":
            return b""
        assert args == ("cat-file", "-p", "HEAD")
        return f"parent {base}\nparent {head}\n\n".encode()

    with tempfile.TemporaryDirectory() as tmp, redirect_stdout(io.StringIO()):
        root = Path(tmp)
        output = root / "output"
        report = root / "regression.json"
        event = root / "event"
        event.write_text(json.dumps(dict(pull_request=dict(number=1, base=dict(sha=base), head=dict(sha=head)))))
        env = dict(GITHUB_ACTIONS="true", GITHUB_SHA=sha, GITHUB_REF="refs/pull/1/merge",
                   GITHUB_EVENT_NAME="pull_request", GITHUB_EVENT_PATH=str(event), GITHUB_REPOSITORY="fixture",
                   GITHUB_RUN_ID="42", GITHUB_RUN_ATTEMPT="3", GITHUB_WORKFLOW_REF="fixture/tests",
                   RUNNER_TEMP=tmp, GITHUB_OUTPUT=str(output), GITHUB_STEP_SUMMARY=tmp+"/summary")
        with patch.dict(os.environ, env), patch.object(regression, "git", git), \
                patch.object(regression, "fingerprint", return_value=digest), \
                patch.object(ev, "baseline", return_value=floor) as baseline:
            check = regression.check
            source = regression.identity(sha, digest)
            assert source["head"] == head and source["sha"] == sha
            deny(regression.identity, head, digest)
            deny(check, "regression", 2)
            with patch.dict(os.environ, RD_REPORT=str(report)), \
                    patch.object(regression, "run", return_value=(source, gaps)), \
                    patch.object(tempfile, "TemporaryDirectory") as workspace:
                workspace.return_value.__enter__.return_value = tmp
                workspace.return_value.__exit__.side_effect = OSError("cleanup error")
                try:
                    regression.collect()
                except OSError:
                    assert not report.exists()
                else:
                    raise AssertionError("cleanup error ignored")
                workspace.return_value.__exit__.side_effect = None
                assert regression.collect() == 2
                assert ev.parse(report.read_bytes())["verdict"]["reason"] == "coverage"
            report.write_text("{")
            deny(check, "regression", 2)
            for obs, code in ((failed, 1), (gaps | dict(blocked=["missing tool"]), 2)):
                report.write_text(json.dumps(ev.report(source, obs, floor)))
                assert check("regression", code) != 0 and check("release", code) != 0
            assert not output.exists()
            for obs, expected, code in ((gaps, floor, 2), (complete, full, 0)):
                baseline.return_value = expected
                report.write_text(json.dumps(ev.report(source, obs, expected)))
                assert check("regression", code) == 0
                os.environ["RECEIPT"] = output.read_text().split("receipt=")[-1].strip()
                assert check("readiness") == check("release", code) == (1 if code else 0)
                with patch.dict(os.environ, GITHUB_RUN_ATTEMPT="4"):
                    deny(check, "readiness")
                with patch.object(regression, "fingerprint", return_value="e"*64):
                    deny(check, "regression", code)
                report.write_text(report.read_text()+" ")
                deny(check, "readiness")
