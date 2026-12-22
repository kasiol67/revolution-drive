"""Offline policy tests. No credentials, dispatch, delivery, or network."""
import hashlib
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
    for path in ("crates/gui/src/main.rs","scripts/rust-baseline.txt","scripts/suite.py","README.md","docs/examples/locales/pl/main.ftl"):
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
    for path in ("flatpak/fusermount3-host","Cargo.lock","crates/gui/Cargo.toml",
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


def ci05():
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
    assert jobs["publish"]["environment"] == "production"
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
    for change in (dict(user={"login":"automation"}),dict(state="rejected"),dict(environments=[])):
        deny(policy.approval,[approval | change])
    simulate_publication()


def ci07():
    assert load("flatpak-preview")["jobs"]["reserve"]["concurrency"]["group"] == "preview-build-ledger"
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
            info.write_text(f"app_id={APP}\ncommit={SHA}\nruntime=org.gnome.Platform//51\narch={arch}\nbranch=stable\nbuild_label={VERSION}\ncredentials=clean\ninstallation=passed\nstartup=passed\nlanguages=passed\n")
            if arch==ARCHES[0]:
                deny(check_set,root,VERSION,SHA,"stable")
        check_set(root,VERSION,SHA,"stable")
        deny(check_set,root,VERSION,SHA,"dev")
        deny(check_set,root,VERSION,"b"*64,"stable")
        valid=info.read_text()
        for field in ("startup","credentials","languages"):
            info.write_text(valid.replace(field+"=",field+"=failed"))
            deny(check_set,root,VERSION,SHA,"stable")
        info.write_text(valid)
        (folder/name).write_bytes(b"corrupt")
        deny(check_set,root,VERSION,SHA,"stable")
        (folder/name).write_bytes(b"AIza" + b"x"*32)
        deny(scan,root)


def lc08():
    metadata()
    ci01()
    for path in (LOCALES/"pl/main.ftl",LOCALES/"fr/main.ftl"):
        assert packaging([str(path)])
    assert not packaging(["docs/examples/locales/pl/main.ftl"])
    with tempfile.TemporaryDirectory() as tmp:
        base=Path(tmp)
        for ext in (".desktop",".metainfo.xml"):
            for name in (APP+".desktop", APP+".metainfo.xml"):
                text=(Path("data")/name).read_text()
                if name.endswith(ext):
                    text=text.replace("Klient Dysku Google","obsolete")
                (base/name).write_text(text)
            deny(metadata,base)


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
