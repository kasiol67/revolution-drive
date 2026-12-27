"""Offline policy tests. No credentials, dispatch, delivery, or network."""
import hashlib
import zipfile
import shutil
from metadata import generate
import os
import json
import policy
from pathlib import Path
import tempfile
import subprocess as sp
from unittest.mock import patch
import yaml

from inputs import WORKFLOWS, MANIFEST, LOCALES, APP, metadata, scan
from policy import REPO, ARCHES, VERSION, changed, packaging, request, passed, check_set, label

SHA = "a" * 64
DEV = "refs/heads/dev"
MAIN = "refs/heads/main"
OWNER = "kasiol67"


def load(name):
    return yaml.load((WORKFLOWS / f"{name}.yml").read_text(), Loader=yaml.BaseLoader)


def deny(call, *args):
    try:
        call(*args)
    except (ValueError, FileNotFoundError):
        return
    raise AssertionError("gate accepted forbidden input")


def ci01():
    test = load("tests")
    assert set(test["on"]) == {"pull_request","push"}
    assert set(test["on"]["pull_request"]) == {"types"}
    assert {"opened","reopened","synchronize"} <= set(test["on"]["pull_request"]["types"])
    assert test["on"]["push"] == {"branches":["dev"]}
    assert test["permissions"] == {"contents":"read"} and "concurrency" not in test
    regression = test["jobs"]["regression"]
    assert regression["name"] == "Full regression"
    for branch in ("dev", "main"):
        spec = json.loads(Path("docs/github", branch + ".json").read_text())
        assert spec["branch"] == branch and spec["protected"] is True
        assert spec["automation_may_bypass"] is False
        assert spec["public_bypass_actor_visibility"] == "unknown"
        for safeguard in ("require_pull_request", "require_resolved_conversations",
                          "restrict_deletions", "block_force_pushes", "require_up_to_date"):
            assert spec[safeguard] is True
        assert spec["required_check"] == {"context": regression["name"], "integration_id": 15368}
        if branch == "main":
            assert spec["restrict_updates"] is True and spec["promotion_owner"] == OWNER
    jobs = test["jobs"]
    tests, readiness = jobs["tests"], jobs["readiness"]
    assert tests["name"] == "Regression Tests" and readiness["name"] == "Release Readiness"
    assert not {"if","permissions","concurrency","needs"} & tests.keys()
    assert readiness["needs"] == "tests" and set(regression["needs"]) == {"tests", "readiness"}
    for job in (readiness, regression):
        assert job["if"] == "always()" and not {"permissions", "concurrency"} & job.keys()
    for job, step in ((tests, "run"), (readiness, "verify"), (regression, "aggregate")):
        assert job["outputs"] == {k: "${{ steps." + step + ".outputs." + k + " }}" for k in ("tested", "receipt")}
        assert "continue-on-error" not in job
        assert all(not {"if", "continue-on-error"} & item.keys() for item in job["steps"])
    assert "needs.tests.result == 'success'" in readiness["steps"][0]["run"]
    assert readiness["steps"][-1]["run"] == "python3 -IB scripts/regression.py readiness"
    assert readiness["steps"][-1]["env"]["RECEIPT"] == "${{ needs.tests.outputs.receipt }}"
    assert jobs["impact"]["needs"] == "regression"
    assert set(jobs["preview"]["needs"]) == {"regression", "impact"}
    assert jobs["preview"]["with"] == dict(channel="dev", expected_sha="${{ needs.regression.outputs.tested }}",
                                            receipt="${{ needs.regression.outputs.receipt }}")
    assert sum(step.get("uses") == "./.github/actions/regression"
               for job in jobs.values() for step in job.get("steps", [])) == 1
    assert "continue-on-error" not in (WORKFLOWS/"tests.yml").read_text()
    body = Path(".github/actions/regression/action.yml").read_text()
    assert "bash scripts/test-regression.sh" in body and "secrets." not in body
    for name in ("impact","preview"):
        condition = test["jobs"][name]["if"]
        for condition_part in ["github.event_name == 'push'", "github.ref == 'refs/heads/dev'",
                               "github.repository == 'kasiol67/revolution-drive'", "needs.regression.result == 'success'",
                               "needs.regression.outputs.tested == github.sha"]:
            assert condition_part in condition
    for file in ("docs/requirements.md","crates/domain/tests/change.rs",str(MANIFEST)):
        deny(request, REPO, "pull_request", DEV, SHA, SHA, "dev", OWNER, VERSION)
        assert not packaging([file]) or file == str(MANIFEST)


def ci02():
    assert not packaging([])
    for path in ("crates/adapter-fuse/src/lib.rs","crates/gui/src/main.rs","scripts/rust-baseline.txt","scripts/suite.py",
                 "scripts/evidence.py","scripts/evidence_tests.py","README.md",
                 ".github/PULL_REQUEST_TEMPLATE.md",".github/ISSUE_TEMPLATE/bug.md","docs/examples/locales/pl/main.ftl"):
        assert not packaging([path])
    assert load("tests")["jobs"]["preview"]["with"]["channel"] == "dev"


def ci03():
    with tempfile.TemporaryDirectory() as tmp:
        def git(*args):
            return sp.check_output(["git","-C",tmp,"-c","user.name=Test","-c","user.email=test@example.invalid",*args])
        git("init","-q")
        path = Path(tmp)/"Cargo.lock"
        path.write_text("test")
        git("add",".")
        git("commit","-qm","initial")
        base=git("rev-parse","HEAD").decode().strip()
        path.rename(Path(tmp)/"notes.md")
        git("add","-A")
        git("commit","-qm","rename")
        (Path(tmp)/"notes.md").write_text("next")
        git("commit","-qam","prose")
        head=git("rev-parse","HEAD").decode().strip()
        original=sp.run
        with patch("policy.sp.run", lambda *a,**kw: original(*a,cwd=tmp,**kw)):
            assert packaging(changed(base,head))
            assert packaging(changed("f"*len(base),head))
    for path in ("scripts/metadata.py","flatpak/fusermount3-host","Cargo.lock","crates/gui/Cargo.toml",
                 "scripts/verify-flatpak.sh","rust-toolchain.toml",str(MANIFEST)):
        assert packaging(["README.md",path])
    assert packaging(None)
    assert "needs.impact.outputs.build == 'true'" in load("tests")["jobs"]["preview"]["if"]


def ci04():
    workflow = load("flatpak-preview")
    assert set(workflow["on"]) == {"workflow_call","workflow_dispatch"}
    assert "contents: write" not in (WORKFLOWS/"flatpak-preview.yml").read_text()
    assert workflow["jobs"]["reserve"]["needs"] == "gate"
    assert any(step.get("uses") == "./.github/actions/regression" and "workflow_dispatch" in step["if"]
               for step in workflow["jobs"]["gate"]["steps"])
    assert workflow["on"]["workflow_call"]["inputs"]["receipt"]["required"] == "true"
    gate = workflow["jobs"]["gate"]
    assert "github.event.after == github.sha" in gate["if"] and "github.workflow == 'Regression'" in gate["if"]
    by_id = {s["id"]: s for s in gate["steps"] if "id" in s}
    auto = by_id["automatic"]
    assert auto["if"] == "github.event_name == 'push'"
    assert auto["env"] == {"RECEIPT": "${{ inputs.receipt }}"}
    assert ".github/workflows/tests.yml@refs/heads/dev" in auto["run"]
    assert auto["run"].strip().endswith("python3 -IB scripts/regression.py readiness")
    assert by_id["confirm"] == gate["steps"][-1]
    assert set(workflow["jobs"]["sources"]["needs"]) == {"gate", "reserve"}
    assert set(workflow["jobs"]["build"]["needs"]) == {"gate", "reserve", "sources"}
    for channel in ("dev","rc","beta"):
        request(REPO, "workflow_dispatch", DEV,SHA,SHA,channel,OWNER,VERSION)
        for ref,expected,bad in [(MAIN,SHA,channel),(DEV,SHA[:40],channel),(DEV,SHA,"test")]:
            deny(request,REPO,"workflow_dispatch",ref,SHA,expected,bad,OWNER,VERSION)
    deny(request,REPO,"push",DEV,SHA,SHA,"beta",OWNER,VERSION)
    deny(request,"other/repo","push",DEV,SHA,SHA,"dev",OWNER,VERSION)


def regression_gate(job,condition=None):
    if "continue-on-error" in job:
        raise ValueError("job failure propagation")
    calls=[step for step in job["steps"] if step.get("uses")=="./.github/actions/regression"]
    if len(calls)!=1 or calls[0].get("if")!=condition or "continue-on-error" in calls[0]:
        raise ValueError("required regression step")


def regression_action(action):
    all_steps = action["runs"]["steps"]
    validate_cache_policy(all_steps)
    steps = [all_steps[0], *all_steps[-2:]]
    if any("if" in step or "continue-on-error" in step for step in steps[:2]):
        raise ValueError("skipped regression")
    commands=steps[1]["run"].strip().splitlines()
    if steps[1].get("id")!="result" or steps[1].get("shell")!="bash" or commands!=[
        "set -euo pipefail", 'export RD_REPORT="$RUNNER_TEMP/regression.json"', 'test ! -e "$RD_REPORT"',
        "if bash scripts/test-regression.sh; then", "  code=0", "else", "  code=$?", "fi",
        'python3 -IB scripts/regression.py "$GATE" "$code"']:
        raise ValueError("unsafe test command")
    if action["inputs"]["gate"]["default"] != "release" or steps[1]["env"]["GATE"] != "${{ inputs.gate }}":
        raise ValueError("unsafe default")
    if steps[2].get("if") != "always()" or steps[2]["with"].get("if-no-files-found") != "error":
        raise ValueError("missing report upload")
    for key in ("tested", "receipt"):
        if action["outputs"][key]["value"] != "${{ steps.result.outputs." + key + " }}":
            raise ValueError("unbound test result")


def simulate_gates():
    # Run the actual shell assertions in the isolated suite with synthetic job outputs.
    jobs = load("tests")["jobs"]
    aggregate, = jobs["regression"]["steps"]
    assert set(aggregate) == {"id", "shell", "env", "run"}
    assert aggregate["id"] == "aggregate" and aggregate["shell"] == "bash"
    assert set(aggregate["env"]) == {"TEST_RESULT", "RELEASE_RESULT", "TEST_SHA", "RELEASE_SHA",
                                      "RECEIPT", "RELEASE_RECEIPT"}
    preview = load("flatpak-preview")["jobs"]["gate"]["steps"][-1]
    release = load("flatpak-release")["jobs"]["gate"]["steps"]
    index = next(i for i, step in enumerate(release) if step.get("id") == "suite")
    assert release[index+2]["run"] == "bash scripts/cargo-sources.sh"
    receipt = "42.3." + "a"*64 + ".0"
    good = dict(GITHUB_RUN_ID="42", GITHUB_RUN_ATTEMPT="3", GITHUB_SHA=SHA, RECEIPT=receipt,
                RELEASE_RECEIPT=receipt, TEST_RESULT="success", RELEASE_RESULT="success",
                TEST_SHA=SHA, RELEASE_SHA=SHA, TESTED=SHA)
    with tempfile.TemporaryDirectory() as tmp:
        output = Path(tmp)/"outputs"
        def simulate(step, **changes):
            output.write_text("")
            env = dict(good, GITHUB_OUTPUT=str(output), GITHUB_STEP_SUMMARY=tmp+"/summary") | changes
            result = sp.run(["bash", "-ec", step["run"]], env=env, capture_output=True, timeout=5)
            if changes:
                assert result.returncode != 0 and not output.read_text()
            else:
                assert result.returncode == 0
                if step != release[index+1]:
                    assert output.read_text() == f"tested={SHA}\nreceipt={receipt}\n"

        for step in (aggregate, preview, release[index+1]):
            assert "if" not in step and "continue-on-error" not in step
            simulate(step)
            for stale in ("", "42.3.x.0", receipt[:-1]+"2", "41"+receipt[2:], receipt.replace(".3.", ".2.")):
                simulate(step, RECEIPT=stale, RELEASE_RECEIPT=stale)
            for key in (("TEST_SHA", "RELEASE_SHA") if step == aggregate else ("TESTED",)):
                simulate(step, **{key: "b"*64})
        for key in ("TEST_RESULT", "RELEASE_RESULT"):
            for status in ("failure", "cancelled", "skipped", ""):
                simulate(aggregate, **{key: status})
        simulate(aggregate, RELEASE_RECEIPT=receipt.replace("a", "b"))


def validate_cache_policy(steps):
    """Check actual dependency transport, including the complete publication conditions."""
    import dependency_cache as cache
    from inputs import CACHE_FETCH, CACHE_SETTINGS
    pin = "55cc8345863c7cc4c66a329aec7e433d2d1c52a9"
    if (len(steps) != 7 or cache.APPROVED_SHA != pin or CACHE_SETTINGS["RD_CACHE_PIN"] != pin
            or CACHE_SETTINGS["RD_DEPENDENCY_POLICY"] != cache.POLICY):
        raise ValueError("unapproved cache revision")
    prepare, restore, fetch, save_dev, save_pr = steps[:5]
    if (set(prepare) != {"id", "shell", "env", "run"} or prepare["id"] != "dependencies"
            or prepare["shell"] != "bash" or prepare["env"] != CACHE_SETTINGS
            or prepare["run"].strip().splitlines()[-1] != "python3 -IB scripts/dependency_cache.py plan"
            or fetch != dict(id="fetch", shell="bash", env=CACHE_FETCH, run=(
                "set -euo pipefail\npython3 -IB scripts/dependency_cache.py restore\n"
                "RUSTUP_TOOLCHAIN=1.93.1 cargo fetch --locked\npython3 -IB scripts/dependency_cache.py stage\n"))):
        raise ValueError("unsafe dependency preparation")
    dev_only = ("github.repository == 'kasiol67/revolution-drive' && github.event_name == 'push' && "
                "github.ref == 'refs/heads/dev' && ")
    for step, name, output in ((restore, "restore", "dependencies.outputs.key"),
                               (save_dev, "save_dev", "fetch.outputs.dev"),
                               (save_pr, "save_pr", "fetch.outputs.pull_request")):
        write = name != "restore"
        key = "${{ steps." + output + " }}"
        expected = {"id": name, "if": (dev_only if write else "") + "steps." + output + " != ''",
                    "uses": "actions/cache/" + ("save" if write else "restore") + "@" + pin,
                    "with": {"key": key, "path": "${{ runner.temp }}/locked-crates-v1/" + key}}
        if step != expected:
            raise ValueError("unapproved cache transport")


def cache_fixture(action):
    import dependency_cache as cache
    steps = action["runs"]["steps"]
    env = steps[0]["env"]
    for index, override in ((1, {"uses": "actions/cache/restore@v6"}),
                            (1, {"with": steps[1]["with"] | {"restore-keys": "locked-"}}),
                            (2, {"if": "false"}), (3, {"if": "true"}), (4, {"if": "true"}),
                            (4, {"with": steps[3]["with"]}),
                            (3, {"with": steps[3]["with"] | {"path": "~/.cargo/registry"}})):
        deny(validate_cache_policy, steps[:index] + [steps[index] | override] + steps[index+1:])
    deny(cache.hosted, "restore", env | {"RD_CACHE_PIN": "unreviewed"})
    with tempfile.TemporaryDirectory() as tmp:
        root = Path(tmp)
        store = root / "store"
        store.mkdir()
        registry = root / "registry"
        source = registry / cache.INDEX
        source.mkdir(parents=True)
        name = "fixture-0.1.0.crate"
        data = b"private disposable package"
        (source / name).write_bytes(data)
        (source / "unlisted").write_bytes(b"exclude")
        lock = (f'[[package]]\nname="fixture"\nversion="0.1.0"\nsource="{cache.ORIGIN}"\n'
                f'checksum="{hashlib.sha256(data).hexdigest()}"\n').encode()
        context = dict(system="Linux", arch="X64", toolchain=env["RUSTUP_TOOLCHAIN"],
                       domain="dev", policy=env["RD_DEPENDENCY_POLICY"])
        dev = dict(store=store, context=context, event="push", ref=DEV)
        pr = dict(store=store, context=context | {"domain": "pull_request"}, event="pull_request", ref="refs/pull/1/merge")
        def restore(spec, raw=lock):
            return cache.exchange("restore", raw, registry=registry, **spec)
        assert restore(dev) == "miss"
        assert cache.exchange("stage", lock, registry=registry, **dev) == "staged"
        saved = store / cache.key(lock, **context)
        assert os.listdir(saved) == [name]
        shutil.rmtree(source)
        assert restore(dev, lock + b"\n") == restore(pr) == "miss"
        deny(lambda: cache.exchange("stage", lock, registry=registry, **pr))
        deny(lambda: restore(dev | {"context": context | {"toolchain": "unknown"}}))
        assert restore(dev) == "hit" and (source / name).read_bytes() == data
        shutil.rmtree(source)
        (saved / name).write_bytes(b"damaged")
        assert restore(dev) == "cold" and not source.exists()
        (saved / name).unlink()
        (saved / name).symlink_to(root / "missing")
        assert restore(dev) == "cold" and not source.exists()
        assert cache.archives(Path("Cargo.lock").read_bytes())

        locked = root / "Cargo.lock"
        locked.write_bytes(lock)
        runner = root / "runner"
        cargo = root / "cargo"
        registry = cargo / "registry/cache" / cache.INDEX
        transport = runner / cache.POLICY
        settings = env | dict(GITHUB_REPOSITORY="kasiol67/revolution-drive", RUNNER_OS="Linux", RUNNER_ARCH="X64",
                              RUNNER_TEMP=str(runner), CARGO_HOME=str(cargo))
        push = settings | dict(GITHUB_EVENT_NAME="push", GITHUB_REF=DEV)
        pull = settings | dict(GITHUB_EVENT_NAME="pull_request", GITHUB_REF="refs/pull/1/merge", GITHUB_BASE_REF="dev")

        def hosted(mode, values):
            return cache.hosted(mode, values, locked)

        for other in (push | {"GITHUB_REF": MAIN}, pull | {"GITHUB_BASE_REF": "main"},
                      push | {"GITHUB_REPOSITORY": "other/repo"}, push | {"GITHUB_EVENT_NAME": "workflow_dispatch"}):
            assert not hosted("plan", other) and not hosted("stage", other)
        primary = hosted("plan", push)["key"]
        public = hosted("plan", pull)["key"]
        assert primary != public and primary == cache.key(lock, **context)
        assert public == cache.key(lock, **pr["context"])
        locked.write_bytes(lock + b"\n")
        assert hosted("plan", pull)["key"] != public
        assert not hosted("stage", push | {"RD_PLANNED_KEY": primary})
        locked.write_bytes(lock)
        for setting in ({"RUNNER_OS": "other"}, {"RUNNER_ARCH": "other"}):
            assert hosted("plan", pull | setting)["key"] != public
        deny(hosted, "plan", pull | {"RUSTUP_TOOLCHAIN": "other"})
        push["RD_PLANNED_KEY"], pull["RD_PLANNED_KEY"] = primary, public
        assert not hosted("restore", pull)
        registry.mkdir()
        (registry / name).write_bytes(data)
        (registry / "unlisted").write_bytes(data)
        assert not hosted("stage", pull)
        assert hosted("stage", push) == {"dev": primary, "pull_request": public}
        assert all(os.listdir(transport / lane) == [name] for lane in (primary, public))
        shutil.rmtree(registry)
        for values, expected in ((push, primary), (pull, public)):
            values.update(RD_EXACT_HIT="true", RD_MATCHED_KEY=expected)
            assert not hosted("restore", values | {"RD_EXACT_HIT": "false"})
            assert not hosted("restore", values | {"RD_MATCHED_KEY": expected + "-other"})
            assert not hosted("restore", pull | {"RD_PLANNED_KEY": primary, "RD_MATCHED_KEY": primary})
            assert not registry.exists()
            assert hosted("restore", values) == {"imported": "hit"}
            assert (registry / name).read_bytes() == data
            if expected == primary:
                shutil.rmtree(transport / public)
                assert hosted("stage", push) == {"pull_request": public}
            shutil.rmtree(registry)
        (transport / public / name).write_bytes(b"corrupt")
        assert hosted("restore", pull) == {"imported": "cold"} and not registry.exists()
        assert not hosted("stage", pull)
        (transport / public / name).write_bytes(data)
        with patch.object(cache.os, "rename", side_effect=OSError):
            assert hosted("restore", pull) == {"imported": "cold"} and not registry.exists()
        assert hosted("restore", pull) == {"imported": "hit"}
        assert not hosted("stage", push)


def ci05():
    simulate_gates()
    # Keep policy calls isolated and prohibit the combined auto-save action.
    for wf_name in ("flatpak-preview", "flatpak-release", "tests"):
        wf_text = (WORKFLOWS / f"{wf_name}.yml").read_text()
        assert "python3 scripts/policy.py" not in wf_text, f"unisolated policy.py call in {wf_name}.yml"
    action_text = Path(".github/actions/regression/action.yml").read_text()
    assert "actions/cache@" not in action_text, "combined cache would permit an implicit save"
    artifact = "regression-${{ github.run_id }}-${{ github.run_attempt }}"
    for workflow,job,condition in (("tests","tests",None),("flatpak-release","gate",None),
                                    ("flatpak-preview","gate","github.event_name == 'workflow_dispatch'")):
        gate=load(workflow)["jobs"][job]
        regression_gate(gate,condition)
        assert gate["steps"][0]["with"] == {"persist-credentials": "false", "fetch-depth": "0"}
        for step in gate["steps"]:
            assert "continue-on-error" not in step
            if step.get("uses") == "./.github/actions/regression":
                assert step.get("with", {}) == ({"gate":"regression"} if workflow == "tests" else {})
        for override in ({"if":"false"},{"continue-on-error":"true"}):
            renamed=[step|override if step.get("uses")=="./.github/actions/regression" else step for step in gate["steps"]]
            deny(regression_gate,gate|{"steps":renamed},condition)
    action=yaml.load(Path(".github/actions/regression/action.yml").read_text(),Loader=yaml.BaseLoader)
    regression_action(action)
    cache_fixture(action)
    prefix = action["runs"]["steps"][:-3]
    steps = action["runs"]["steps"][-3:]
    assert steps[2]["with"]["name"] == artifact and steps[2]["with"]["path"] == "${{ runner.temp }}/regression.json"
    assert steps[2]["uses"].startswith("actions/upload-artifact@") and "continue-on-error" not in steps[2]
    for workflow, job in (("tests", "readiness"), ("flatpak-preview", "gate")):
        download, = [s for s in load(workflow)["jobs"][job]["steps"]
                     if s.get("uses", "").startswith("actions/download-artifact@")]
        assert download["with"] == {"name": artifact, "path": "${{ runner.temp }}"}
    for override in ({"if":"false"},{"continue-on-error":"true"},{"run":steps[1]["run"].replace("pipefail","errexit")},
                     {"run":steps[1]["run"].replace("code=$?", "code=0")}):
        deny(regression_action,action|{"runs":{"steps":[*prefix,steps[0],steps[1]|override,steps[2]]}})
    passed("success",SHA,SHA)
    for result in ("","skipped","failure","cancelled",None):
        deny(passed,result,SHA,SHA)
    deny(passed,"success",SHA[:-1]+"b",SHA)
    for name in ("flatpak-preview","flatpak-release"):
        jobs=load(name)["jobs"]
        protected = ("reserve", "sources", "build") if name == "flatpak-preview" else ("build", "publish")
        for key in protected:
            assert "gate" in jobs[key]["needs"]
            for part in ("needs.gate.result == 'success'", "needs.gate.outputs.tested == github.sha",
                         "startsWith(needs.gate.outputs.receipt, format('{0}.{1}.', github.run_id, github.run_attempt))",
                         "endsWith(needs.gate.outputs.receipt, '.0')"):
                assert part in jobs[key]["if"]
        assert "build" in jobs["verify"]["needs"]
        assert jobs["build"]["steps"][-1]["uses"] == "./.github/actions/package"
        assert {m["arch"] for m in jobs["build"]["strategy"]["matrix"]["include"]} == set(ARCHES)
        assert "permissions" not in jobs["build"]


def ci06():
    workflow = load("flatpak-release")
    assert set(workflow["on"]) == {"workflow_dispatch"}
    jobs = workflow["jobs"]
    assert jobs["build"]["needs"] == "gate"
    assert any(step.get("uses") == "./.github/actions/regression" for step in jobs["gate"]["steps"])
    production = json.loads(Path("docs/github/production.json").read_text())
    assert jobs["publish"]["environment"] == production["environment"] == "production"
    assert production["reviewers"] == [OWNER] and production["can_admins_bypass"] is False
    assert production["prevent_self_review"] is False
    assert production["deployment_policies"] == [{"type": "branch", "name": "main"}]
    for phase in ("gate", "publish"):
        condition = jobs[phase]["if"]
        assert f"github.ref == '{MAIN}'" in condition
        assert all(f"github.{key} == '{OWNER}'" in condition for key in ("actor", "triggering_actor"))
    assert set(jobs["publish"]["needs"]) == {"gate","build","verify"}
    assert jobs["publish"]["permissions"]["contents"] == "write"
    assert jobs["build"]["steps"][-1]["with"]["branch"] == "stable"
    script = Path("scripts/publish.sh").read_text()
    assert script.index("/approvals") < script.index("--detach-sign") < script.index("--verify") < script.index("gh release create")
    for event, actor, version, free in [("push",OWNER,VERSION,True),("workflow_dispatch",OWNER,VERSION+"-rc.2",True),
                                        ("workflow_dispatch","bot",VERSION,True),("workflow_dispatch",OWNER,VERSION,False)]:
        deny(request,REPO,event,MAIN,SHA,SHA,"stable",actor,version,free)
    request(REPO,"workflow_dispatch",MAIN,SHA,SHA,"stable",OWNER,VERSION)
    approval = dict(user={"login":OWNER},state="approved",environments=[{"name":"production"}])
    policy.approval([approval])
    deny(policy.approval,[approval,approval | {"state":"rejected"}])
    for change in (dict(user={"login":"automation"}),dict(state="rejected"),dict(environments=[])):
        deny(policy.approval,[approval | change])
    simulate_publication()


def fixture_origin():
    return "".join(f"{key}={value}\n" for key,value in policy.provenance(1).items())


def ci07():
    workflow = load("flatpak-preview")
    assert workflow["concurrency"] == {"group": "flatpak-preview-${{ github.sha }}-${{ inputs.channel }}", "queue": "max"}
    assert workflow["jobs"]["reserve"]["concurrency"] == {"group": "preview-build-ledger", "queue": "max"}
    records=[]
    for channel,sha,expected in [("dev",SHA,1),("dev",SHA,1),("rc",SHA,1),("dev","b"*64,2)]:
        number, reused = label(records,VERSION,channel,sha)
        assert number == expected
        if not reused:
            records.append(dict(version=VERSION,channel=channel,sha=sha,number=number))
        for _ in ARCHES:
            assert label(records,VERSION,channel,sha) == (expected,True)
    assert len(records)==3
    with tempfile.TemporaryDirectory() as temp:
        output = Path(temp)/"outputs"
        ledger=[]
        def fixture(route, *args, body=None):
            if route.startswith("deployments?"):
                return [ledger]
            if route == "deployments":
                ledger.append(body)
                return {"sha":body["ref"],"payload":body["payload"]}
            if route.startswith("actions/runs?"):
                return [{"workflow_runs":[]}]
            raise AssertionError("unexpected ledger operation")
        with patch("policy.gh",fixture),patch.dict(os.environ,GITHUB_OUTPUT=str(output),GITHUB_RUN_ID="1"):
            for channel,sha in (("dev",SHA),("dev",SHA),("dev","b"*64),("rc",SHA)):
                policy.reserve(channel,sha)
        assert [line for line in output.read_text().splitlines() if line.startswith("label=")] == [
            "label="+VERSION+"-"+i for i in ("dev.1","dev.1","dev.2","rc.1")]
        assert len(ledger)==3
        run=dict(id=1,path=".github/workflows/tests.yml",event="push",head_sha=SHA,
                 head_branch="dev",head_repository=dict(full_name=REPO),conclusion="success")
        name=VERSION+"-dev.1"
        prior = run | {"conclusion": "failure", "status": "completed"}
        def retry(route, *args, body=None):
            if route == "actions/runs/1":
                return previous
            return fixture(route, *args, body=body)
        before = output.read_text()
        with patch("policy.gh",retry),patch.dict(os.environ,GITHUB_OUTPUT=str(output),GITHUB_RUN_ID="2"):
            for previous in ({}, None, prior | {"id": 3}, prior | {"status": "queued"},
                             prior | {"status": "in_progress"}, prior | {"event": "pull_request"},
                             prior | {"head_branch": "main"}, prior | {"head_sha": "b"*64},
                             prior | {"head_repository": {"full_name":"another/repository"}}):
                deny(policy.reserve, "dev", SHA)
            assert output.read_text() == before and len(ledger) == 3
            previous = prior
            policy.reserve("dev", SHA)
            assert output.read_text() == before + f"label={name}\nreuse=false\n"
            assert len(ledger) == 3
        assert not policy.verified_reuse(run|{"event":"pull_request"},name,SHA)
        assert not policy.verified_reuse(run|{"head_sha":"c"*64},name,SHA)
        for status in ("passed","failed"):
            artifacts=[]
            for arch in ARCHES:
                stem=f"RevolutionDrive-{name}-{arch}"
                file=Path(temp)/(arch+".zip")
                with zipfile.ZipFile(file,"w") as z:
                    z.writestr(stem+".flatpak",b"fixture")
                    z.writestr("SHA256SUMS",hashlib.sha256(b"fixture").hexdigest()+"  "+stem+".flatpak\n")
                    z.writestr("BUILD-INFO.txt",fixture_origin()+f"app_id={APP}\ncommit={SHA}\nruntime=org.gnome.Platform//51\narch={arch}\nbranch=dev\nbuild_label={name}\ncredentials=clean\ninstallation=passed\nstartup={status}\nlanguages=passed\n")
                artifacts.append(dict(name=stem,expired=False,file=file,digest="sha256:"+hashlib.sha256(file.read_bytes()).hexdigest()))
            with patch("policy.gh",return_value=dict(artifacts=artifacts)), patch("policy.download_archive",lambda a,d:shutil.copyfile(a["file"],d)):
                if status=="passed":
                    assert policy.verified_reuse(run,name,SHA)
                    artifacts[0]["digest"]="wrong"
                deny(policy.verified_reuse,run,name,SHA)


def ci08():
    with tempfile.TemporaryDirectory() as tmp:
        root=Path(tmp)
        for arch in ARCHES:
            folder=root/arch
            folder.mkdir()
            name=f"RevolutionDrive-{VERSION}-{arch}.flatpak"
            (folder/name).write_bytes(b"fixture")
            (folder/"SHA256SUMS").write_text(hashlib.sha256(b"fixture").hexdigest()+"  "+name+"\n")
            info=folder/"BUILD-INFO.txt"
            info.write_text(fixture_origin()+f"app_id={APP}\ncommit={SHA}\nruntime=org.gnome.Platform//51\narch={arch}\nbranch=stable\nbuild_label={VERSION}\ncredentials=clean\ninstallation=passed\nstartup=passed\nlanguages=passed\n")
            if arch==ARCHES[0]:
                deny(check_set,root,VERSION,SHA,"stable",1)
        check_set(root,VERSION,SHA,"stable",1)
        deny(check_set,root,VERSION,SHA,"dev",1)
        deny(check_set,root,VERSION,"b"*64,"stable",1)
        valid=info.read_text()
        for field in ("startup","credentials","languages","run","lock","manifest","base_version","catalogs"):
            info.write_text("\n".join(line for line in valid.splitlines() if not line.startswith(field+"=")))
            deny(check_set,root,VERSION,SHA,"stable",1)
            info.write_text(valid.replace(field+"=",field+"=failed"))
            deny(check_set,root,VERSION,SHA,"stable",1)
        info.write_text(valid)
        (folder/name).write_bytes(b"corrupt")
        deny(check_set,root,VERSION,SHA,"stable",1)
        (folder/name).write_bytes(b"AIza" + b"x"*32)
        deny(scan,root)


def lc08():
    ci01()
    for path in (LOCALES/"pl/main.ftl",LOCALES/"fr/main.ftl"):
        assert packaging([str(path)])
    assert not packaging(["docs/examples/locales/pl/main.ftl"])
    with tempfile.TemporaryDirectory() as tmp:
        base=Path(tmp)
        catalogs=base/"catalogs"
        shutil.copytree(LOCALES,catalogs)
        shutil.copytree(LOCALES/"en-US",catalogs/"de",dirs_exist_ok=True)
        generate(base,catalogs)
        metadata(base,catalogs)
        for ext in (".desktop",".metainfo.xml"):
            generate(base,catalogs)
            for name in (APP+".desktop", APP+".metainfo.xml"):
                text=(base/name).read_text()
                if name.endswith(ext):
                    text=text.replace("Comment[pl]=", "Comment[pl]=obsolete ").replace('<p xml:lang="pl">', '<p xml:lang="pl">obsolete ')
                (base/name).write_text(text)
            deny(metadata,base,catalogs)


def simulate_publication():
    """Execute the actual gate with command doubles in the disconnected test namespace."""
    script=Path("scripts/publish.sh").resolve()
    for fault in ("approval","sign","verify","tag-query","tag-mismatch","none"):
        with tempfile.TemporaryDirectory() as tmp:
            root=Path(tmp)
            (root/"scripts").mkdir()
            (root/"scripts/policy.py").write_text(Path("scripts/policy.py").read_text())
            (root/"Cargo.toml").write_text(Path("Cargo.toml").read_text())
            for arch in ARCHES:
                folder=root/"pair"/arch
                folder.mkdir(parents=True)
                (folder/"BUILD-INFO.txt").write_text("fixture")
                (folder/"test.flatpak").write_bytes(b"fixture")
                (folder/"SHA256SUMS").write_text(hashlib.sha256(b"fixture").hexdigest()+"  test.flatpak\n")
            doubles={
                "git":'if [ "$1" = rev-parse ]; then echo "$EXPECTED"; elif [ "$FAULT" = tag-query ]; then exit 1; fi',
                "gpgconf":"exit 0",
                "gh":"""case "$*" in
                    */approvals) if [ "$FAULT" = approval ]; then echo '[]'; else echo '[{"user":{"login":"kasiol67"},"state":"approved","environments":[{"name":"production"}]}]'; fi ;;
                    *commits/main*) echo "$EXPECTED" ;;
                    *git/refs*) echo reserved >> events ;;
                    *git/ref/tags*) if [ "$FAULT" = tag-mismatch ]; then echo wrong; else echo "$EXPECTED"; fi ;;
                    release*) echo "$2" >> events ;;
                    *) exit 1 ;;
                esac""",
                "gpg":"""case "$*" in
                    *--import*) cat >/dev/null ;;
                    *--list-secret-keys*) echo fpr:::::::::fixture ;;
                    *--detach-sign*) [ "$FAULT" != sign ] && echo signed >> events ;;
                    *--verify*) [ "$FAULT" != verify ] && echo verified >> events ;;
                    *) exit 1 ;;
                esac""",
            }
            for name,body in doubles.items():
                binary=root/name
                binary.write_text("#!/bin/sh\n"+body+"\n")
                binary.chmod(0o700)
            event=root/"events"
            event.touch()
            env=dict(PATH=tmp+":/usr/bin:/bin",FAULT=fault,SIGNING_KEY=f"synthetic-{os.getpid()}",
                     FINGERPRINT="fixture",EXPECTED=SHA,GITHUB_SHA=SHA,GITHUB_REF=MAIN,GITHUB_ACTOR=OWNER,
                     GITHUB_TRIGGERING_ACTOR=OWNER,GITHUB_REPOSITORY=REPO,GITHUB_EVENT_NAME="workflow_dispatch",
                     GITHUB_RUN_ID="1",BRANCH="stable",VERSION=VERSION,LABEL=VERSION)
            result=sp.run(["bash",script],env=env,cwd=tmp,capture_output=True,timeout=10)
            events=event.read_text().splitlines()
            if fault=="none":
                assert result.returncode==0 and events==["signed","verified","signed","verified","reserved","create","edit"]
            else:
                assert result.returncode!=0 and "create" not in events and "edit" not in events
                if fault=="approval":
                    assert not events
