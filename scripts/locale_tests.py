import os
import json
import time
import re
from pathlib import Path
import shutil
import subprocess as sp
import runtime_env
import tempfile
from inputs import LOCALES
from metadata import effective

PROBE = Path("/target/debug/examples/catalog_probe")


def diagnostic(line):
    match=re.fullmatch(r"LC01 ([a-zA-Z]{2,3}(?:-[a-zA-Z0-9]{2,8}){0,3})/main\.ftl (line [1-9][0-9]{0,6}|-?[A-Za-z][A-Za-z0-9_-]{0,100})",line)
    if not match:
        return None
    tag,location=match.groups()
    path=LOCALES/tag/"main.ftl"
    if not path.is_file():
        return None
    if not location.startswith("line "):
        # Reject arbitrary test output. Only expose a known ID from these catalogs.
        entries=path.read_text()+"\n"+(LOCALES/"en-US/main.ftl").read_text()
        if not re.search("^"+re.escape(location)+r"\s*=",entries,re.M):
            return None
    return f"LC01 {path} {location}"


def lc01_report():
    assert diagnostic("LC01 pl/main.ftl gui-deselect-title")=="LC01 crates/i18n/locales/pl/main.ftl gui-deselect-title"
    assert diagnostic("LC01 pl/main.ftl line 8")=="LC01 crates/i18n/locales/pl/main.ftl line 8"
    for line in ("LC01 ../main.ftl sample","LC01 pl/main.ftl unknown-data","LC01 pl/main.ftl gui-deselect-title user data"):
        assert diagnostic(line) is None


def _run(*args, **kwargs):
    result = sp.run(*args, **kwargs)
    runtime_env.child_status(result.returncode)
    return result


def build(cwd, valid=True):
    env = dict(os.environ, CARGO_TARGET_DIR="/target")
    if cwd != ".":
        env.update(HOME=str(cwd), CARGO_TARGET_DIR=str(Path(cwd) / "target"), XDG_CACHE_HOME=str(Path(cwd) / "cache"))
    with runtime_env.heavy_group(env) as admitted:
        result = _run(["cargo","build","--offline","--locked","-p","revolution-drive-i18n","--example","catalog_probe"],
                        cwd=cwd, capture_output=True, env=admitted, timeout=600)
    # Invalid language tags must reach a Cargo build error.
    if result.returncode != (0 if valid else 101):
        raise AssertionError("unexpected loader build status")


def probe(lang, target=PROBE):
    return sp.check_output([target],env={**os.environ,"LANG":lang,"LC_ALL":lang},text=True).splitlines()


def lc02():
    build(".")
    for lang,expected in [("pl_PL.UTF-8","pl"),("pl-PL","pl"),("es-MX","es"),("pt-PT","pt-BR"),
                          ("en-GB","en-US"),("C","en-US"),("not_a_valid_tag!!","en-US"),("zz-ZZ","en-US")]:
        assert probe(lang)[1] == effective(lang,expected), lang


def lc05_fixture():
    intervals = []

    def step(name, cwd, valid=True):
        start = time.monotonic()
        build(cwd, valid)
        intervals.append([name, valid, round(time.monotonic() - start, 6)])

    tags=sorted(p.name for p in LOCALES.iterdir())
    with tempfile.TemporaryDirectory() as tmp:
        base=Path(tmp)
        for file in ("Cargo.lock","Cargo.toml"):
            shutil.copyfile(file,base/file)
        shutil.copytree("crates",base/"crates")
        tag=next(f"pl-{n:03}" for n in range(100,999) if f"pl-{n:03}" not in tags)
        directory=base/LOCALES/tag
        shutil.copytree(LOCALES/"pl",directory)
        fixture=base/"target/debug/examples/catalog_probe"
        step("cold", base)
        assert probe(tag,fixture)[:2] == [",".join(sorted(tags+[tag])),tag]
        resource=directory/"main.ftl"
        resource.write_text(resource.read_text().replace("desktop-comment = ","desktop-comment = fixture "))
        step("mutation", base)
        assert probe(tag,fixture)[2].startswith("fixture ")
        shutil.rmtree(directory)
        step("removal", base)
        assert probe(tag,fixture)[:2]==[",".join(tags),"pl"]
        for invalid in ("PL","bad tag!"):
            directory=base/LOCALES/invalid
            shutil.copytree(LOCALES/"pl",directory)
            step("reject-" + invalid, base, False)
            shutil.rmtree(directory)
    assert not base.exists()
    assert [row[0] for row in intervals] == ["cold", "mutation", "removal", "reject-PL", "reject-bad tag!"]
    return intervals


def lc05(worker=None):
    intervals = lc05_fixture() if worker is None else worker.result()
    start = time.monotonic()
    build(".")
    intervals.append(["final-main", True, round(time.monotonic() - start, 6)])
    if os.environ.get("RD_LOCAL_TIMINGS") == "1":
        print("RD_LC05_JSON " + json.dumps(intervals), flush=True)


def reject_volatile():
    """The ordinary binary must refuse a new installation on volatile storage."""
    with tempfile.TemporaryDirectory() as tmp:
        env = dict(os.environ, HOME=tmp, XDG_DATA_HOME=tmp + "/data", XDG_CONFIG_HOME=tmp + "/config", LANG="en_US.UTF-8", LC_ALL="en_US.UTF-8")
        result = _run(["/target/debug/revolution-drive", "initialize"], env=env, timeout=15, capture_output=True)
        expected = re.search(r"^recovery-blocked = (.+)$", (LOCALES/"en-US"/"main.ftl").read_text(), re.M)[1]
        assert result.returncode == 1 and expected.encode() in result.stderr
        assert not list(Path(tmp).rglob("*.sqlite3"))


def _finish_gui(gui, timeout):
    # Observe any external signal before sending our own cleanup signal.
    if runtime_env.child_status(gui.poll()) is None:
        gui.terminate()
        gui.wait(timeout=timeout)


def startup():
    cli = "/target/debug/revolution-drive"
    probe = _run([cli,"account","list"],timeout=15,capture_output=True)
    assert probe.returncode == 1 and not list(Path.home().rglob("*.sqlite3"))
    _run([cli,"initialize"],check=True,timeout=15,capture_output=True)
    assert _run([cli,"initialize"],timeout=15,capture_output=True).returncode == 1
    import json
    assert _run([cli,"backup"],timeout=15,capture_output=True).returncode == 2
    assert not list(Path.home().rglob("backups/manual/*"))
    report = json.loads(sp.check_output([cli,"diagnostics"],timeout=15))
    assert report["state_verified"] and report["backups_verified"] >= 1
    assert list(Path.home().rglob("backups/hourly/*.json"))
    for locale, default in (("en_US.UTF-8","en-US"),("pl_PL.UTF-8","pl")):
        catalog=LOCALES/effective(locale,default)/"main.ftl"
        expected=re.search(r"^cli-account-list-empty = (.+)$",catalog.read_text(),re.M)[1]
        env = dict(os.environ, LANG=locale, LC_ALL=locale)
        out=sp.check_output(["/target/debug/revolution-drive","account","list"],env=env,text=True,timeout=10)
        assert expected in out
        service = Path("data/io.github.kasiol67.RevolutionDrive.service").read_text()
        assert "DBusActivatable=true" in Path("data/io.github.kasiol67.RevolutionDrive.desktop").read_text()
        assert "Exec=/app/bin/revolution-drive-gui --gapplication-service" in service
        gui=sp.Popen(["/target/debug/revolution-drive-gui"]+(["--gapplication-service"] if default=="pl" else []),env=env,stdout=sp.DEVNULL,stderr=sp.DEVNULL)
        try:
            _run(["gdbus","wait","--session","--timeout","15","io.github.kasiol67.RevolutionDrive"],
                   check=True,timeout=20,capture_output=True)
            result=sp.check_output(["gdbus","call","--session","--dest","io.github.kasiol67.RevolutionDrive",
                                    "--object-path","/io/github/kasiol67/RevolutionDrive",
                                    "--method","org.freedesktop.DBus.Peer.Ping"],timeout=10)
            assert result.strip()==b"()" and runtime_env.child_status(gui.poll()) is None
            client=["gdbus","call","--session","--dest","io.github.kasiol67.RevolutionDrive",
                    "--object-path","/io/github/kasiol67/RevolutionDrive","--method"]
            actions=sp.check_output(client+["org.gtk.Actions.List"],timeout=10)
            assert b"open-problem" in actions and b"protection" in actions and b"backup" not in actions
            for _ in range(2):
                result=sp.check_output(client+["org.gtk.Actions.Activate","open-problem","[<'invalid'>]","{}"],timeout=10)
                assert result.strip()==b"()" and runtime_env.child_status(gui.poll()) is None
            if default=="pl":
                assert _run(["gdbus","call","--session","--dest","org.freedesktop.DBus",
                               "--object-path","/org/freedesktop/DBus","--method","org.freedesktop.DBus.NameHasOwner",
                               "io.github.kasiol67.RevolutionDrive.Sync"],capture_output=True,timeout=10).stdout.strip()==b"(false,)"
            assert not any(Path.home().rglob("accounts.toml"))
            assert not any(Path.home().rglob("credentials"))
        finally:
            _finish_gui(gui, 10)


def authentication():
    """Exercise the packaged CLI parser with no browser or live secret service."""
    import json
    import pty
    import secrets
    import select
    import termios
    import time
    cli = "/target/debug/revolution-drive"
    for locale, tag in (("en_US.UTF-8", "en-US"), ("pl_PL.UTF-8", "pl")):
        catalog = (LOCALES / tag / "main.ftl").read_text()
        def message(name):
            return re.search("^" + name + " = (.+)$", catalog, re.M)[1].encode()

        with tempfile.TemporaryDirectory() as tmp:
            home = Path(tmp)
            env = dict(os.environ, HOME=tmp, LANG=locale, LC_ALL=locale,
                       XDG_DATA_HOME=tmp + "/data", XDG_CONFIG_HOME=tmp + "/config",
                       XDG_CACHE_HOME=tmp + "/cache", DBUS_SESSION_BUS_ADDRESS="unix:path="+tmp+"/absent")
            source = home / "input"
            markers = [secrets.token_hex(24).encode() for _ in range(2)]
            def clean(data):
                assert all(value not in data for value in markers)

            def run(*args, ok=False):
                result = _run([cli, *args], env=env, stdin=sp.DEVNULL,
                                stdout=sp.PIPE, stderr=sp.PIPE, timeout=15)
                clean(result.stdout + result.stderr)
                assert (result.returncode == 0) == ok
                return result.stdout + result.stderr

            run("initialize", ok=True)
            assert message("error-oauth-client-missing") in run("account", "profiles", ok=True)
            assert not list(home.rglob("credentials"))
            for legacy in ("--remove-local", "--keep-local"):
                assert message("gui-deselect-body") in run("sync", "deselect", "a@example.invalid", "docs", legacy)
            source.write_bytes(markers[0])
            assert message("error-oauth-input") in run("account", "import", source)
            content = json.dumps({"installed": dict(zip(("client_id", "client_secret"),
                                                         [m.decode() for m in markers]))}).encode()
            source.write_bytes(content)
            assert message("gui-keyring-body") in run("account", "import", source)
            assert source.read_bytes() == content
            master, slave = pty.openpty()
            try:
                with sp.Popen([cli, "account", "import"], env=env, stdin=slave,
                              stdout=sp.PIPE, stderr=sp.PIPE) as child:
                    try:
                        output = b""
                        for key, value in zip(("gui-oauth-client-id", "gui-oauth-client-secret"), markers):
                            output += _wait_prompt(child, child.stderr.fileno(), message(key), markers[0], timeout=10)
                            clean(output)
                            assert not termios.tcgetattr(slave)[3] & termios.ECHO
                            os.write(master, value + b"\n")
                        out, err = child.communicate(timeout=10)
                        runtime_env.child_status(child.returncode)
                        clean(output + out + err)
                        assert message("oauth-input-guidance") in output and b"+" not in output
                        assert message("gui-keyring-body") in err and child.returncode != 0
                        assert not select.select([master], [], [], 0)[0]
                    finally:
                        if runtime_env.child_status(child.poll()) is None:
                            child.kill()
            finally:
                os.close(master)
                os.close(slave)
            for root in (home, home / "data/revolution-drive/credentials"):
                assert message("error-invalid-sync-root").split(b"{")[0].strip() in run("config", "sync-root", root)
            assert not list(home.rglob("accounts.toml"))
            assert not list(home.rglob("vault.v1"))
            assert not list(home.rglob("settings.toml"))
            for entry in home.rglob("*"):
                if entry.is_file() and entry != source:
                    clean(entry.read_bytes())


def _wait_prompt(proc, master, phrase, private, timeout=15):
    """Distinguish a terminated interactive child from missing or invalid prompts."""
    import errno
    import select
    deadline = time.monotonic() + timeout
    output = bytearray()
    while phrase not in output:
        status = runtime_env.child_status(proc.poll())
        assert status is None and time.monotonic() < deadline, "review exited early or prompt timed out"
        if not select.select([master], [], [], 0.1)[0]:
            continue
        try:
            chunk = os.read(master, 4096)
        except OSError as exc:
            if exc.errno != errno.EIO:
                runtime_env.child_status(proc.poll())
                raise
            chunk = b""
        if not chunk:
            # PTY closure can race with the preceding poll. Observe the actual
            # exit before the caller performs any timeout cleanup.
            runtime_env.child_status(proc.wait(timeout=max(0, deadline - time.monotonic())))
            raise AssertionError("review closed its terminal before the prompt")
        output.extend(chunk)
    assert private not in output
    return bytes(output)


def _paused_entry():
    """Only this isolated entry point uses the session wrapper signal convention."""
    try:
        paused_actions()
    except runtime_env.ChildInterrupted as exc:
        raise SystemExit(128 + exc.signum) from None
    except sp.CalledProcessError as exc:
        if exc.returncode < 0:
            raise SystemExit(128 - exc.returncode) from None
        raise


def _paused_session(isolated):
    import signal
    proc = _run(["dbus-run-session", "--", "python3", "-B", "-c",
                 "import locale_tests; locale_tests._paused_entry()"], env=isolated, timeout=40)
    if 128 < proc.returncode < 128 + signal.NSIG:
        runtime_env.child_status(128 - proc.returncode)
    proc.check_returncode()


def recovery():
    """Drive the production command parser on a private, empty account set."""
    import json
    import pty
    cli = "/target/debug/revolution-drive"
    with tempfile.TemporaryDirectory() as tmp:
        home = Path(tmp)
        env = dict(os.environ, HOME=tmp, LANG="en_US.UTF-8", LC_ALL="en_US.UTF-8",
                   XDG_DATA_HOME=tmp + "/data", XDG_CONFIG_HOME=tmp + "/config",
                   XDG_CACHE_HOME=tmp + "/cache", DBUS_SESSION_BUS_ADDRESS="unix:path="+tmp+"/absent")
        def run(*args, expected=0, data=b""):
            result = _run([cli,*args], env=env, input=data, capture_output=True, timeout=15)
            assert result.returncode == expected, args[0]
            assert tmp.encode() not in result.stdout + result.stderr
            return result.stdout

        run("initialize")
        run("backup", expected=2)
        assert not list(home.rglob("backups/manual/*"))
        profile = home / "data/revolution-drive"
        db = profile / "state.sqlite3"
        marker = profile / "recovery.json"
        report = json.loads(run("diagnostics"))
        assert report["state_verified"] and report["journal_verified"] and not report["recovery"]
        assert report["until_utc"] - report["from_utc"] == 86400
        assert report["partial"] and report["events"] == {}
        # Exercise the real status command on a legacy incident with no alarm proof.
        installation = profile / "installation.json"
        clean = installation.read_bytes()
        held = json.loads(clean)
        held.update(incident="private-incident", mass_paused=True, observations=[["private-item", 4, 1]])
        installation.write_text(json.dumps(held))
        prior = installation.read_bytes()
        for language, tag in [("pl_PL", "pl"), ("es_ES", "es"), ("pt_BR", "pt-BR"), ("en_US", "en-US")]:
            env["LC_ALL"] = env["LANG"] = language + ".UTF-8"
            catalog = Path("crates/i18n/locales", tag, "main.ftl").read_text().splitlines()
            expected = [next(line.split(" = ", 1)[1] for line in catalog if line.startswith(key + " = "))
                        for key in ("mass-unavailable",)]
            assert run("status").decode().splitlines() == expected
            assert installation.read_bytes() == prior
        installation.write_bytes(clean)
        db.write_bytes(b"synthetic-damage")
        run("account", "list", expected=1)
        assert marker.exists()
        initial = marker.read_bytes()
        isolated = dict(env, PYTHONPATH=str(Path("scripts").resolve()), PYTHONDONTWRITEBYTECODE="1")
        isolated.pop("DBUS_SESSION_BUS_ADDRESS")
        _paused_session(isolated)
        assert marker.read_bytes() == initial
        for _ in range(2):
            limited = json.loads(run("diagnostics"))
            assert limited["recovery"] and not limited["state_verified"]
            run("journal")
            run("review", "--approve", expected=2)
            run("sync", "run", expected=1)
            run("daemon", expected=1)
            assert marker.read_bytes() == initial
            assert db.read_bytes() == b"synthetic-damage"
        run("redetect")
        assert len(list((profile / "recovery/damaged").iterdir())) == 1
        assert b"Keep paused" in run("review", data=b"REVIEW\nAPPROVE\n")
        assert marker.exists() and db.read_bytes() == b"synthetic-damage"
        master, slave = pty.openpty()
        try:
            proc = sp.Popen([cli, "review"], env=env, stdin=slave, stdout=slave, stderr=slave)
            try:
                _wait_prompt(proc, master, b"Type REVIEW", tmp.encode())
                os.write(master, b"REVIEW\n")
                _wait_prompt(proc, master, b"Type APPROVE", tmp.encode())
                assert marker.exists() and db.read_bytes() == b"synthetic-damage"
                os.write(master, b"APPROVE\n")
                assert runtime_env.child_status(proc.wait(timeout=15)) == 0
            finally:
                if runtime_env.child_status(proc.poll()) is None:
                    proc.kill()
                    proc.wait(timeout=5)
        finally:
            os.close(slave)
            os.close(master)
        assert not marker.exists() and db.read_bytes().startswith(b"SQLite format 3")
        assert json.loads(run("diagnostics"))["state_verified"]
        assert not list(home.rglob("credentials"))


def paused_actions():
    app = "io.github.kasiol67.RevolutionDrive"
    gui = sp.Popen(["/target/debug/revolution-drive-gui","--gapplication-service"],
                   stdout=sp.DEVNULL,stderr=sp.DEVNULL)
    try:
        _run(["gdbus","wait","--session","--timeout","15",app],check=True,timeout=20,capture_output=True)
        client = ["gdbus","call","--session","--dest",app,"--object-path",
                  "/io/github/kasiol67/RevolutionDrive","--method"]
        names = sp.check_output(client+["org.gtk.Actions.List"],timeout=5)
        assert all(retired not in names for retired in (b"'backup'", b"'create-backup'", b"'delete-backup'", b"'schedule-backup'"))
        for action,args in [("diagnostics","[]"),("protection","[]"),("open-problem","[<'invalid'>]"),("problems","[]")]:
            assert action.encode() in names
            result = sp.check_output(client+["org.gtk.Actions.Activate",action,args,"{}"],timeout=5)
            assert result.strip()==b"()" and runtime_env.child_status(gui.poll()) is None
        assert sp.check_output(["gdbus","call","--session","--dest","org.freedesktop.DBus",
                                "--object-path","/org/freedesktop/DBus","--method",
                                "org.freedesktop.DBus.NameHasOwner",app+".Sync"],timeout=5).strip()==b"(false,)"
    finally:
        _finish_gui(gui, 5)
