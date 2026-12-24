"""Non-networking checks shared by regression and packaging."""
from pathlib import Path
import ast
import json
import shlex
import re
import sys
import tomllib
import xml.etree.ElementTree as ET
import yaml
import tempfile
from metadata import generate

APP = "io.github.kasiol67.RevolutionDrive"
MANIFEST = Path(f"flatpak/{APP}.yml")
LOCALES = Path("crates/i18n/locales")
WORKFLOWS = Path(".github/workflows")
RULES = {
    "client": rb"[0-9]{6,}-[A-Za-z0-9_-]+\.apps\.googleusercontent\.com",
    "secret": rb"GOCSPX-[a-zA-Z0-9_-]{10,}",
    "token": rb"\b(?:ya29\.|1//|AIza)[a-zA-Z0-9._-]{20,}",
    "key": rb"-----BEGIN (?:RSA |EC |OPENSSH )?PRIVATE KEY-----",
    "injection": rb"(?:env!|option_env!|env::var)\s*\(\s*\"[A-Z_]*(?:CLIENT_ID|CLIENT_SECRET|ACCESS_TOKEN|REFRESH_TOKEN|API_KEY)",
    "build-variable": rb"(?i)(?:secrets\.|--build-arg\s+|--env=|\bexport\s+)[\w]*(?:oauth|google|client_secret|client_id|refresh_token|access_token)",
    "credential-json": rb'(?i)"(?:client_id|client_secret|api_key|refresh_token|access_token|password|private_key)"\s*:\s*"[^"]{8,}"',
}
PROFILE = {"accounts.toml", "oauth-client.json", "credentials.json", "state.sqlite3",
           "drive-index.sqlite3", "cookies.sqlite", ".env", "credentials", "vault.v1",
           "installation.json", "recovery.json", "choices.json", "pending-choices.json", "versions.sqlite3",
           "diagnostics.json", "diagnostics.zip", "archive.json"}


def scan(root):
    for path in root.rglob("*"):
        if (path.name in PROFILE or (path.is_dir() and path.name == "journal")
                or re.fullmatch(r"[0-9]{20}\.(bin|prepare|aborted|branch)", path.name)
                or re.fullmatch(r"(state|drive-index|versions)\.sqlite3-(wal|shm|journal)", path.name)):
            raise ValueError(f"{path}: profile")
        if path.is_symlink():
            if not path.resolve().is_relative_to(root.resolve()):
                raise ValueError(f"{path}: link outside installation")
            continue
        if not path.is_file():
            continue
        with path.open("rb") as stream:
            carry = b""
            while chunk := stream.read(1024 * 1024):
                data = carry + chunk
                for rule, pattern in RULES.items():
                    if re.search(pattern, data):
                        raise ValueError(f"{path}: {rule}")
                carry = data[-1024:]


def metadata(base,catalogs=LOCALES):
    desktop = (base / (APP + ".desktop")).read_text()
    xml = ET.parse(base / (APP + ".metainfo.xml"))
    if xml.findtext("id") != APP or f"Icon={APP}\n" not in desktop or "Exec=revolution-drive-gui\n" not in desktop:
        raise ValueError("identity")
    if xml.find("releases/release").attrib["version"] != tomllib.loads(Path("Cargo.toml").read_text())["workspace"]["package"]["version"]:
        raise ValueError("AppStream version")
    for ftl in catalogs.glob("*/main.ftl"):
        locale = ftl.parent.name
        suffix = "" if locale == "en-US" else f"[{locale.replace('-', '_')}]"
        msg = re.search(r"^desktop-comment = (.+)$", ftl.read_text(), re.M)
        if not msg or f"Comment{suffix}={msg[1]}\n" not in desktop:
            raise ValueError("launcher " + locale)
        expected = None if locale == "en-US" else locale.replace("-", "_")
        texts = {node.get("{http://www.w3.org/XML/1998/namespace}lang"): node.text for node in xml.findall("summary")}
        paragraph = re.search(r"^desktop-description = (.+)$", ftl.read_text(), re.M)
        body = {node.get("{http://www.w3.org/XML/1998/namespace}lang"): node.text for node in xml.findall("description/p")}
        if not paragraph or body.get(expected) != paragraph[1]:
            raise ValueError("AppStream description " + locale)
        if texts.get(expected) != msg[1]:
            raise ValueError("AppStream " + locale)


def manifest_environment(value):
    """Check all build scopes including module and per-architecture overrides."""
    if isinstance(value,dict):
        for key,child in value.items():
            if key=="env":
                if not isinstance(child,dict) or not set(child)<= {"CARGO_HOME","CARGO_NET_OFFLINE"}:
                    raise ValueError("unapproved manifest environment key")
                if child.get("CARGO_HOME","/run/build/revolution-drive/cargo")!="/run/build/revolution-drive/cargo" or child.get("CARGO_NET_OFFLINE","true")!="true":
                    raise ValueError("unapproved manifest environment value")
            manifest_environment(child)
    elif isinstance(value,list):
        for child in value:
            manifest_environment(child)
    elif isinstance(value,str) and value.startswith("--env=") and value!="--env=FUSERMOUNT_PATH=/app/bin/fusermount3-host":
        raise ValueError("unapproved manifest runtime variable")


def workflow_environment(document, source):
    """Allow only reviewed variables and scope signing material to publication."""
    approved={
        "BEFORE":{"github.event.before"},"CHANNEL":{"stable","inputs.channel"},
        "EXPECTED":{"inputs.expected_sha"},"BRANCH":{"stable","dev","inputs.branch"},
        "VERSION":{"inputs.version"},"LABEL":{"inputs.label","inputs.version","needs.reserve.outputs.label"},
        "ARCH":{"inputs.arch"},"RESULT":{"needs.gate.result"},"TESTED":{"needs.gate.outputs.tested"},
        "RUSTUP_TOOLCHAIN":{"1.93.1"},"RD_HOSTED_BOOTSTRAP":{"1"},"RD_RUNNER_TYPE":{"runner.environment"}
    }
    def visit(value,path):
        if isinstance(value,dict):
            for key,child in value.items():
                if key=="env":
                    if not isinstance(child,dict):
                        raise ValueError("invalid environment")
                    allowed=approved.copy()
                    if source=="action.yml" and path==("runs","steps") and value.get("id")=="result":
                        allowed["GATE"]={"inputs.gate"}
                    if source=="tests.yml" and path==("jobs","readiness","steps"):
                        allowed["RECEIPT"]={"needs.tests.outputs.receipt"}
                    if source=="tests.yml" and path==("jobs","regression","steps"):
                        allowed.update(TEST_RESULT={"needs.tests.result"}, RELEASE_RESULT={"needs.readiness.result"},
                                       TEST_SHA={"needs.tests.outputs.tested"}, RELEASE_SHA={"needs.readiness.outputs.tested"},
                                       RECEIPT={"needs.tests.outputs.receipt"}, RELEASE_RECEIPT={"needs.readiness.outputs.receipt"})
                    if source=="flatpak-preview.yml" and path==("jobs","gate","steps"):
                        if value.get("id")=="automatic":
                            allowed["RECEIPT"]={"inputs.receipt"}
                        if value.get("id")=="confirm":
                            allowed.update(TESTED={"steps.manual.outputs.tested || steps.automatic.outputs.tested"},
                                           RECEIPT={"steps.manual.outputs.receipt || steps.automatic.outputs.receipt"})
                    if source=="flatpak-release.yml" and path==("jobs","gate","steps"):
                        allowed.update(TESTED={"steps.suite.outputs.tested"}, RECEIPT={"steps.suite.outputs.receipt"})
                    if source=="flatpak-release.yml" and path[:3]==("jobs","publish","steps") and value.get("run")=="bash scripts/publish.sh":
                        allowed.update(GH_TOKEN={"github.token"},SIGNING_KEY={"secrets.RELEASE_SIGNING_KEY"},
                                       FINGERPRINT={"vars.RELEASE_SIGNING_FINGERPRINT"})
                    if source=="flatpak-preview.yml" and path[:3]==("jobs","reserve","steps") and value.get("id")=="request":
                        allowed["GH_TOKEN"]={"github.token"}
                    for name,expression in child.items():
                        if not isinstance(expression,str) or expression.removeprefix("${{ ").removesuffix(" }}") not in allowed.get(name,set()):
                            raise ValueError("unapproved workflow environment")
                else:
                    visit(child,(*path,key))
        elif isinstance(value,list):
            for child in value:
                visit(child,path)
        elif isinstance(value,str) and re.search(r"(?i)\bsecrets\s*[.\[]",value):
            raise ValueError("secret outside protected environment")
    visit(document,())


def check_workflow_files(root):
    directory = root / WORKFLOWS
    definitions = {p for p in directory.iterdir() if p.suffix.lower() in {".yaml", ".yml"}}
    # A local composite action may live anywhere in the repository.
    # Regression operates on a Git inventory snapshot. Build outputs live
    # outside it. A directory name like "target" cannot exempt tracked inputs.
    actions = {p for p in root.rglob("*") if p.name.lower() in {"action.yml", "action.yaml"}}
    for path in sorted(definitions | actions):
        workflow_environment(yaml.load(path.read_text(), Loader=yaml.BaseLoader), path.name)
    if {p.name for p in definitions} != {"tests.yml", "flatpak-preview.yml", "flatpak-release.yml"}:
        raise ValueError("unexpected workflow inventory")


def workflows():
    check_workflow_files(Path("."))
    injected={"env":{"GOOGLE_CLIENT_"+"SECRET":"${{ secrets.BUILD_VALUE }}"}}
    with tempfile.TemporaryDirectory() as tmp:
        root = Path(tmp)
        (root / WORKFLOWS).mkdir(parents=True)
        for name in ("tests", "flatpak-preview", "flatpak-release"):
            (root / WORKFLOWS / f"{name}.yml").write_text("{}")
        check_workflow_files(root)
        for suffix in ("yaml", "yml"):
            for name in (WORKFLOWS / f"extra.{suffix}", Path(f".github/actions/a/b/action.{suffix}"),
                         Path(f".github/actions/target/action.{suffix}"), Path(f"tools/target/action.{suffix}"),
                         Path(f"target/action.{suffix}"),
                         Path(f"tools/a/action.{suffix}")):
                path = root / name
                path.parent.mkdir(parents=True, exist_ok=True)
                path.write_text(yaml.safe_dump(injected))
                try:
                    check_workflow_files(root)
                except ValueError as error:
                    assert str(error) == "unapproved workflow environment"
                else:
                    raise AssertionError("undetected workflow injection")
                path.unlink()
        for name in ("credentials.json", "vault.v1"):
            profile = root / ".github/actions/target" / name
            profile.write_text("{}")
            try:
                scan(root)
            except ValueError as error:
                assert str(error) == f"{profile}: profile"
            else:
                raise AssertionError("unscanned nested profile")
            profile.unlink()
    for document in (injected,{"jobs":{"build":injected}},{"runs":{"steps":[injected]}},
                     {"env":{"LABEL":"${{ secrets.BUILD_VALUE }}"}}):
        try:
            workflow_environment(document,"action.yml")
        except ValueError:
            continue
        raise AssertionError("workflow injection accepted")


def package():
    workflows()
    manifest = yaml.safe_load(MANIFEST.read_text())
    manifest_environment(manifest)
    invalid={"env":{"GOOGLE_CLIENT_"+"SECRET":"inert"}}
    for fixture in ({"build-options":invalid},{"modules":[{"build-options":invalid}]},
                    {"build-options":{"arch":{"aarch64":invalid}}},{"finish-args":["--env="+"UNAPPROVED=inert"]}):
        try:
            manifest_environment(fixture)
        except ValueError:
            continue
        raise AssertionError("unapproved environment accepted")
    assert manifest["id"] == APP and manifest["command"] == "revolution-drive-gui"
    assert "branch" not in manifest and "finish-args" in manifest
    assert "--filesystem=home" not in manifest["finish-args"]
    assert manifest["runtime-version"] == "51"
    module, = manifest["modules"]
    assert manifest["build-options"]["env"]["CARGO_HOME"] == "/run/build/" + module["name"] + "/cargo"
    assert "cargo build --release --locked --offline" in module["build-commands"]
    assert module["sources"][0]["path"] == ".." and "docs" in module["sources"][0]["skip"]
    assert "cargo-sources.json" in module["sources"]
    assert Path("flatpak/fusermount3-host").stat().st_mode & 0o111
    for component in ("gui/src/main", "adapter-keyring/src/lib", "adapter-dbus/src/lib"):
        assert APP in Path("crates", component + ".rs").read_text()
    for root in ("crates", "data", "flatpak", "packaging", ".github"):
        for file in Path(root).rglob("*"):
            if file.is_file() and b"NextGDrive" in file.read_bytes():
                raise ValueError(f"{file}: obsolete identity")
    scan(Path("."))
    with tempfile.TemporaryDirectory() as tmp:
        generate(Path(tmp))
        metadata(Path(tmp))
    assert "python3 scripts/metadata.py data" in module["build-commands"]


def test_instructions(text):
    """Compare the documented command lines to the actual runner without executing Markdown."""
    blocks=re.findall(r"^`{3}(?:sh|bash|shell)\n(.*?)^`{3}$",text,re.M|re.S)
    if len(blocks)!=3:
        raise ValueError("unexpected command blocks")
    action=Path(".github/actions/regression/action.yml").read_text()
    runner=ast.parse(Path("scripts/suite.py").read_text())
    commands={call.args[0].value for call in ast.walk(runner)
              if isinstance(call,ast.Call) and isinstance(call.func,ast.Name)
              and call.func.id=="command" and call.args and isinstance(call.args[0],ast.Constant)}
    entry="bash scripts/test-regression.sh"
    script=Path("scripts/test-regression.sh")
    if not script.is_file() or entry not in action or blocks[0].strip()!=entry:
        raise ValueError("entry point")
    setup=blocks[1].strip().splitlines()
    install=shlex.split(setup[0])
    apt=shlex.split(next(line for line in action.splitlines() if "apt-get install" in line))
    if install[:3]!=["sudo","apt-get","install"] or set(install[3:])!=set(apt[5:])|{"build-essential"}:
        raise ValueError("prerequisites")
    if len(setup)!=6 or setup[1] not in action or not setup[1].startswith("rustup toolchain install "):
        raise ValueError("toolchain")
    version=shlex.split(setup[1])[3]
    if setup[2:]!=[f"export RUSTUP_TOOLCHAIN={version}",'export CARGO_HOME="$(mktemp -d)"',
                   "cargo fetch --locked",entry] or f"RUSTUP_TOOLCHAIN={version} cargo fetch --locked" not in action:
        raise ValueError("preparation")
    offline=blocks[2].strip().splitlines()
    inline=re.findall(r"`([^`\n]+)`",text)
    inline=[line for line in inline if " " in line and line!="NOT REQUESTED"]
    if len(offline)!=3 or len(inline)!=1 or not set(offline+inline)<=commands:
        raise ValueError("regression command")
    if not all("--offline" in cmd for cmd in offline+inline if not cmd.startswith("cargo fmt ")):
        raise ValueError("online command")
    ids=re.findall(r"^\| ([A-Z]{2}\d{2}) \|",text,re.M)
    cases=json.loads(Path("scripts/cases.json").read_text())
    if sorted(ids)!=sorted(cases) or any(not row.get("tests") and not row.get("gap") for row in cases.values()):
        raise ValueError("test map")


def protection_sources():
    import tomllib
    agents = Path("AGENTS.md")
    rules = agents.read_text()
    config = tomllib.loads(Path(".codex/config.toml").read_text())
    assert agents.stat().st_size <= config["project_doc_max_bytes"]
    sources, mandatory = rules.split("\n## Mandatory Rules\n")
    roles = {p.stem: tomllib.loads(p.read_text()) for p in Path(".codex/agents").glob("*.toml")}
    assert set(roles) == set("impact_analysis contract_review database filesystem sync_engine "
                             "google_drive_api gui security integration_tests flatpak github_ci".split())
    for name in ("versioning", "mass-change-protection", "sqlite-recovery", "storage-management",
                 "operation-journal", "diagnostics", "recovery-tests"):
        path = f"docs/{name}.md"
        assert Path(path).is_file()
        assert all(f"]({path})" in section for section in (sources, mandatory))
        for role, definition in roles.items():
            assert definition["name"] == role and path in definition["developer_instructions"]


def docs():
    protection_sources()
    for path in [*Path(".").glob("*.md"), *Path("docs").rglob("*.md")]:
        for link in re.findall(r"\]\(([^)]+)\)", path.read_text()):
            target = link.split("#")[0]
            if target and "://" not in target and not (path.parent / target).is_file():
                raise ValueError(f"{path}: broken link")
    manual=Path("docs/tests.md").read_text()
    test_instructions(manual)
    for command in ("cargo fmt --all -- --check","cargo fetch --locked","bash scripts/test-regression.sh"):
        try:
            test_instructions(manual.replace(command,"missing-command --bogus"))
        except ValueError:
            continue
        raise AssertionError("invalid test instruction accepted")
    for name in ("tests", "flatpak-preview", "flatpak-release"):
        assert (WORKFLOWS / f"{name}.yml").is_file()
    for path in ("CHANGELOG.md", "docs/architecture.md", "docs/database.md", "scripts/test-regression.sh"):
        assert Path(path).stat().st_size


if __name__ == "__main__":
    if WORKFLOWS.is_dir():
        workflows()
    if MANIFEST.is_file():
        manifest_environment(yaml.safe_load(MANIFEST.read_text()))
    for directory in sys.argv[1:]:
        assert Path(directory).is_dir()
        scan(Path(directory))
