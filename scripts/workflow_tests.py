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
    assert not {"if","permissions","concurrency","needs"} & regression.keys()
    assert regression["steps"][-1]["uses"] == "./.github/actions/regression"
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
    for path in ("crates/adapter-fuse/src/lib.rs","crates/gui/src/main.rs","scripts/rust-baseline.txt","scripts/suite.py","README.md",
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
    steps=action["runs"]["steps"]
    if len(steps)!=3 or any("if" in step or "continue-on-error" in step for step in steps[:2]):
        raise ValueError("skipped regression")
    commands=steps[1]["run"].strip().splitlines()
    if steps[1].get("id")!="result" or steps[1].get("shell")!="bash" or commands!=[
        "set -euo pipefail", 'bash scripts/test-regression.sh | tee "$RUNNER_TEMP/regression-summary.txt"',
        'test "$(git rev-parse HEAD)" = "$GITHUB_SHA"', 'echo "tested=$GITHUB_SHA" >> "$GITHUB_OUTPUT"']:
        raise ValueError("unsafe test command")
    if action["outputs"]["tested"]["value"]!="${{ steps.result.outputs.tested }}":
        raise ValueError("unbound test result")


def ci05():
    for workflow,job,condition in (("tests","regression",None),("flatpak-release","gate",None),
                                    ("flatpak-preview","gate","github.event_name == 'workflow_dispatch'")):
        gate=load(workflow)["jobs"][job]
        regression_gate(gate,condition)
        for override in ({"if":"false"},{"continue-on-error":"true"}):
            renamed=[step|override if step.get("uses")=="./.github/actions/regression" else step for step in gate["steps"]]
            deny(regression_gate,gate|{"steps":renamed},condition)
    action=yaml.load(Path(".github/actions/regression/action.yml").read_text(),Loader=yaml.BaseLoader)
    regression_action(action)
    steps=action["runs"]["steps"]
    for override in ({"if":"false"},{"continue-on-error":"true"},{"run":steps[1]["run"].replace("pipefail","errexit")}):
        deny(regression_action,action|{"runs":{"steps":[steps[0],steps[1]|override,steps[2]]}})
    passed("success",SHA,SHA)
    for result in ("","skipped","failure","cancelled",None):
        deny(passed,result,SHA,SHA)
    deny(passed,"success",SHA[:-1]+"b",SHA)
    for name in ("flatpak-preview","flatpak-release"):
        jobs=load(name)["jobs"]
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
