import os
import re
from pathlib import Path
import shutil
import subprocess as sp
import tempfile
from inputs import LOCALES

PROBE = Path("/target/debug/examples/catalog_probe")


def build(cwd, valid=True):
    result = sp.run(["cargo","build","--offline","--locked","-p","revolution-drive-i18n","--example","catalog_probe"],
                    cwd=cwd,capture_output=True,env={**os.environ,'CARGO_TARGET_DIR':str(Path(cwd)/'target') if cwd!='.' else '/target'})
    if (result.returncode == 0) != valid:
        raise AssertionError("unexpected loader build status")


def probe(lang, target=PROBE):
    return sp.check_output([target],env={**os.environ,"LANG":lang,"LC_ALL":lang},text=True).splitlines()


def effective(lang,default):
    tag=lang.split(".")[0].replace("_","-")
    base=tag.split("-")[0]
    tags=sorted(p.name for p in LOCALES.iterdir())
    return next((value for value in [tag,base,default] if value in tags),default)


def lc02():
    build(".")
    for lang,expected in [("pl_PL.UTF-8","pl"),("pl-PL","pl"),("es-MX","es"),("pt-PT","pt-BR"),
                          ("en-GB","en-US"),("C","en-US"),("not_a_valid_tag!!","en-US"),("zz-ZZ","en-US")]:
        assert probe(lang)[1] == effective(lang,expected), lang


def lc05():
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
        build(base)
        assert probe(tag,fixture)[:2] == [",".join(sorted(tags+[tag])),tag]
        resource=directory/"main.ftl"
        resource.write_text(resource.read_text().replace("desktop-comment = ","desktop-comment = fixture "))
        build(base)
        assert probe(tag,fixture)[2].startswith("fixture ")
        shutil.rmtree(directory)
        build(base)
        assert probe(tag,fixture)[:2]==[",".join(tags),"pl"]
        for invalid in ("PL","bad tag!"):
            directory=base/LOCALES/invalid
            shutil.copytree(LOCALES/"pl",directory)
            build(base,False)
            shutil.rmtree(directory)
    build(".")


def startup():
    for locale, default in (("en_US.UTF-8","en-US"),("pl_PL.UTF-8","pl")):
        catalog=LOCALES/effective(locale,default)/"main.ftl"
        expected=re.search(r"^cli-account-list-empty = (.+)$",catalog.read_text(),re.M)[1]
        env = dict(os.environ, LANG=locale, LC_ALL=locale)
        out=sp.check_output(["/target/debug/revolution-drive","account","list"],env=env,text=True,timeout=10)
        assert expected in out
        gui=sp.Popen(["/target/debug/revolution-drive-gui"],env=env,stdout=sp.DEVNULL,stderr=sp.DEVNULL)
        try:
            sp.run(["gdbus","wait","--session","--timeout","15","io.github.kasiol67.RevolutionDrive"],
                   check=True,timeout=20,capture_output=True)
            result=sp.check_output(["gdbus","call","--session","--dest","io.github.kasiol67.RevolutionDrive",
                                    "--object-path","/io/github/kasiol67/RevolutionDrive",
                                    "--method","org.freedesktop.DBus.Peer.Ping"],timeout=10)
            assert result.strip()==b"()" and gui.poll() is None
            assert not any(Path.home().rglob("accounts.toml"))
            assert not any(Path.home().rglob("credentials"))
        finally:
            gui.terminate()
            gui.wait(timeout=10)
