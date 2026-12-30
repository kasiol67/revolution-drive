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
# Some recovery files have no extension or credential-like contents.
# Check the path relative to the scanned tree as well as standalone names.
PROFILE_TREES = {"destination-space", "recovery", "displaced", "displaced-metadata",
                 "staging", "blocks-v2", "locks", "migration", "retention"}
PROFILE = {"manual-pause.json", "projection-repair.json", "approved.json",
           "unverified.json", "pre-recovery.json", "successor.json", "settings.toml",
           "drive-schedule.pending.json", "generation-policy", "notices.json",
           "backups", "journal-head.json", "drive-schedule.json", "space-pressure.json", "maintenance.json", "retirement.json", "daily-rollback.json", "revolution-drive-capacity", "protection-usage.json", "accounts.toml", "oauth-client.json", "credentials.json", "state.sqlite3",
           "drive-index.sqlite3", "cookies.sqlite", ".env", "credentials", "vault.v1",
           "installation.json", "recovery.json", "choices.json", "pending-choices.json", "versions.sqlite3",
           "diagnostics.json", "diagnostics.zip", "archive.json"}


def scan(root):
    for path in root.rglob("*"):
        private_tree = PROFILE_TREES.intersection((root.name, *path.relative_to(root).parts[:-1]))
        if (path.name in PROFILE or (path.is_dir() and path.name == "journal")
                or (private_tree and (path.is_symlink() or not path.is_dir()))
                or path.name.endswith(".revolution-drive-part")
                or path.name.startswith(".revolution-drive-move-")
                or re.fullmatch(r"(generate-)?[0-9a-f]{64}", path.name)
                or re.fullmatch(r"stream-folder-[a-zA-Z0-9_-]+\.lock", path.name)
                or re.fullmatch(r"([0-9a-f]+-[0-9]+|~[0-9a-f]*)\.(json|data|undo)", path.name)
                or re.fullmatch(r"(incomplete-[0-9]+\.json|settings-[0-9]+\.toml)", path.name)
                or re.fullmatch(r"[0-9]+\.(failure|critical|copy(-[0-9]+)?|replay|success|json)", path.name)
                or re.fullmatch(r"[0-9]{20}\.(bin|prepare|aborted|branch)", path.name)
                or path.name.endswith((".sqlite3", ".sqlite3-wal", ".sqlite3-shm", ".sqlite3-journal"))):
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


REGRESSION_ACTION = ".github/actions/regression/action.yml"
CACHE_SETTINGS = dict(RD_DEPENDENCY_POLICY="locked-crates-v1", RD_CACHE_PIN="55cc8345863c7cc4c66a329aec7e433d2d1c52a9",
                      RUSTUP_TOOLCHAIN="1.93.1")
CACHE_FETCH = dict(CACHE_SETTINGS, RD_PLANNED_KEY="${{ steps.dependencies.outputs.key }}",
                   RD_EXACT_HIT="${{ steps.restore.outputs.cache-hit }}",
                   RD_MATCHED_KEY="${{ steps.restore.outputs.cache-matched-key }}")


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
                    if source == REGRESSION_ACTION and path == ("runs", "steps"):
                        step = value.get("id")
                        if step in ("dependencies", "fetch"):
                            if child != (CACHE_SETTINGS if step == "dependencies" else CACHE_FETCH):
                                raise ValueError("unapproved cache settings")
                            continue
                        if step == "result":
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
        workflow_environment(yaml.load(path.read_text(), Loader=yaml.BaseLoader),
                             path.relative_to(root).as_posix() if path in actions else path.name)
    if {p.name for p in definitions} != {"tests.yml", "flatpak-preview.yml", "flatpak-release.yml"}:
        raise ValueError("unexpected workflow inventory")


def workflows():
    check_workflow_files(Path("."))
    settings = CACHE_SETTINGS
    for step, env in (("result", settings), ("dependencies", settings | {"RD_CACHE_PIN": "enabled"}),
                      ("fetch", settings), ("fetch", CACHE_FETCH | {"RD_MATCHED_KEY": "other"}),
                      ("dependencies", settings | {"RD_DEPENDENCY_POLICY": "unknown"})):
        try:
            workflow_environment({"runs": {"steps": [{"id": step, "env": env}]}}, REGRESSION_ACTION)
        except ValueError:
            continue
        raise AssertionError("unapproved dependency settings accepted")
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
        trials = [f"{folder}/trial-Az90xx.sqlite3{suffix}"
                  for folder in ("migration", "retention")
                  for suffix in ("", "-wal", "-shm", "-journal")]
        for name in ("drive-schedule.pending.json", "notices.json", "locks/generation-policy",
                     "replacement.sqlite3", "pre-recovery.sqlite3", "interrupted-0001.sqlite3",
                     "activation-0001.sqlite3-wal", *trials, "credentials.json", "vault.v1", "backups", "journal-head.json", "drive-schedule.json", "space-pressure.json", "maintenance.json", "retirement.json", "daily-rollback.json", "revolution-drive-capacity", "protection-usage.json"):
            profile = root / ".github/actions/target" / name
            profile.parent.mkdir(parents=True, exist_ok=True)
            profile.write_text("{}")
            try:
                scan(root)
            except ValueError as error:
                assert str(error) == f"{profile}: profile"
            else:
                raise AssertionError("unscanned nested profile")
            profile.unlink()
        # Exercise content with no recognizable structure or credentials.
        # These paths must also be rejected when exported without a database.
        detached = [f"{key}.{suffix}" for key in ("19fa11b03cd4ae52-123", "~706c")
                    for suffix in ("data", "json", "undo")]
        for name in (*detached, "." + "b" * 64 + ".revolution-drive-part",
                     ".rd-short.revolution-drive-part", ".revolution-drive-move-synthetic",
                     "a" * 64, "generate-" + "0" * 64,
                     "stream-folder-synthetic.lock", "destination-space/7.json", "recovery/displaced/" + "a" * 64,
                     "recovery/displaced-metadata/" + "b" * 64,
                     "displaced-metadata/" + "c" * 64, "displaced/" + "d" * 64,
                     "recovery/damaged/old/evidence", "staging/synthetic/upload.data",
                     "blocks-v2/synthetic/part/version/1", "manual-pause.json",
                     "projection-repair.json", "approved.json", "pre-recovery.json",
                     "unverified.json", "successor.json", "incomplete-42.json",
                     "3.failure", "4.copy-1", "5.critical", "7.replay", "6.copy",
                     "123456789012345678901234567890.json", "123456789012345678901234567890.success",
                     "settings.toml", "settings-" + "0" * 32 + ".toml",
                     "incomplete-" + "0" * 32 + ".json", "locks/generate-" + "1" * 64):
            with tempfile.TemporaryDirectory(dir=root / ".github/actions/target") as fixture:
                profile = Path(fixture) / "nested" / name
                profile.parent.mkdir(parents=True, exist_ok=True)
                profile.write_bytes(b"inert")
                try:
                    scan(root)
                except ValueError as error:
                    assert str(error) == f"{profile}: profile"
                else:
                    raise AssertionError("unscanned profile evidence")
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


ROLE_NAMES = frozenset(
    "impact_analysis sync_engine google_drive_api database filesystem gui "
    "build_release integration_tests security contract_review".split()
)
PROTECTED_GUIDES = (
    "versioning", "mass-change-protection", "sqlite-recovery", "storage-management",
    "operation-journal", "diagnostics", "recovery-tests", "conflict-resolution",
)
# Limit this check to instructions. A model identifier can itself contain a version.
TASK_REFERENCE = re.compile(
    r"\b(?:phase|stage|milestone|release|version|etap)\s+v?\d|\bT\d+\b|"
    r"\bv?\d+\.\d+\.\d+\b|\bPR\s*#?\d+\b|\b[0-9a-f]{40}(?:[0-9a-f]{24})?\b",
    re.IGNORECASE,
)


def _check_publication_authority(rules, roles, workflow, gemini=None, review_guide=None, github_guide=None):
    """Validate Variant A: only the primary Codex coordinator may commit/publish among AI agents."""
    mandatory = rules.split("\n## Mandatory Rules\n")[1]
    sources = rules.split("\n## Sources of Truth\n")[1].split("\n## Mandatory Rules\n")[0]
    if "](docs/github.md#commit-and-github-publication-authority)" not in sources and "#commit-and-github-publication-authority)" not in sources:
        raise ValueError("AGENTS.md Sources of Truth must link commit-and-github-publication-authority")
    required_phrase = (
        "Among AI agents, only the owner-authorized primary Codex coordinator may create project commits, "
        "publish changes to GitHub, create or update pull requests, or align local branch history with GitHub."
    )
    if required_phrase not in mandatory:
        raise ValueError("AGENTS.md Mandatory Rules missing primary Codex publication authority rule")
    if "Only the coordinator may perform authorized remote writes" in rules:
        raise ValueError("AGENTS.md retains obsolete coordinator write clause")
    if "primary Codex coordinator" not in workflow or "strictly read-only on GitHub" not in workflow:
        raise ValueError("docs/agent-workflow.md must enforce Codex-only publication and read-only Antigravity")
    if gemini is not None:
        if "strictly read-only on GitHub" not in gemini or "primary Codex coordinator" not in gemini:
            raise ValueError("GEMINI.md must enforce read-only GitHub and handoff to primary Codex coordinator")
        if "docs/github.md#who-can-talk-to-github" not in gemini:
            raise ValueError("GEMINI.md must link docs/github.md#who-can-talk-to-github")
        if re.search(r"separate\s+owner\s+grant|required\s+for\s+writes|default\s+to\s+read-only", gemini, re.I):
            raise ValueError("GEMINI.md retains obsolete write grant wording")
    if review_guide is not None:
        if "primary Codex coordinator" not in review_guide or "strictly read-only on GitHub" not in review_guide:
            raise ValueError("docs/agent-reviews.md must enforce Codex-only publication and read-only Antigravity")
    if github_guide is not None:
        if not github_guide.strip():
            raise ValueError("missing docs/github.md")
        if re.search(r"separate\s+owner\s+grant.{0,80}writes?|required\s+for\s+writes|default\s+to\s+read-only", github_guide, re.I):
            raise ValueError("docs/github.md retains obsolete Antigravity write wording")
        rows = {}
        for line in github_guide.splitlines():
            for client in ("Codex", "Antigravity", "Subagents"):
                if line.startswith(f"| {client} |"):
                    if client in rows:
                        raise ValueError(f"duplicate {client} row in docs/github.md")
                    rows[client] = line
        if set(rows) != {"Codex", "Antigravity", "Subagents"}:
            raise ValueError("docs/github.md must define Codex, Antigravity and Subagents rows")
        for needle in ("primary Codex coordinator", "project commits", "publish", "PR", "align"):
            if needle.lower() not in rows["Codex"].lower():
                raise ValueError(f"docs/github.md Codex row missing {needle}")
        for needle in ("strictly read-only", "project commits", "PR", "publication", "history"):
            if needle.lower() not in rows["Antigravity"].lower():
                raise ValueError(f"docs/github.md Antigravity row missing {needle}")
        for needle in ("fetch", "staging", "commits", "PR", "alignment", "publication"):
            if needle.lower() not in rows["Subagents"].lower():
                raise ValueError(f"docs/github.md Subagents row missing {needle}")
    for role, definition in roles.items():
        ins = definition["developer_instructions"]
        for needle in (
            "No delegation",
            "staging",
            "project commits",
            "fetch",
            "PR creation or updates",
            "branch history alignment",
            "publication",
            "primary Codex coordinator",
            "authorized reads",
        ):
            if needle not in ins:
                raise ValueError(f"{role} missing publication authority clause: {needle}")


def _check_continuity(sources):
    rules = sources["AGENTS.md"]
    if rules.count("### Continuous repair and owner control") != 1 or not all(
            text in rules for text in ("every 15 minutes", "third failure", "third request", "explicit STOP",
                                       "forecasts by default", "original checkout", "single-use authority")):
        raise ValueError("missing standing owner policy")
    for path in ("GEMINI.md", "docs/agent-workflow.md", "docs/agent-safeguards.md", "docs/agent-reviews.md",
                 "docs/test-selection.md", "docs/test-operations.md", "docs/test-publication.md"):
        if "AGENTS.md#continuous-repair-and-owner-control" not in sources[path]:
            raise ValueError(f"missing continuous repair reference in {path}")
    for source in sources.values():
        if re.search(r"third unsuccessful fix|three consecutive failures block|within the attempt limit", source, re.I):
            raise ValueError("obsolete automatic attempt limit")


def _check_budget_policy(sources):
    import task_ops
    rules = sources["AGENTS.md"]
    heading = "### Owner decisions on budget extensions"
    if rules.splitlines().count(heading) != 1:
        raise ValueError("missing owner policy")
    body = rules.split(heading, 1)[1].split("\n##", 1)[0]
    positions = [body.find(f"{i}. **“{label}”**") for i, label in enumerate(task_ops.OWNER_CHOICES, 1)]
    if min(positions) < 0 or sorted(positions) != positions or "currently unavailable" in body.lower():
        raise ValueError("invalid owner options")
    for term in ("Praca została wstrzymana", "Verify the checkpoint before asking", "plain Polish",
                 "Preparing an audit archive never replaces the funding choices",
                 "Wybierz sposób kontynuowania pracy", "interactive buttons", "custom amount", "remaining duration",
                 "exact additions and resulting limits", "50%", "SIZE_LIMITS", "warn before selection",
                 "Silence", "no second confirmation", "Resume automatically", "cannot expand functionality"):
        if term not in body:
            raise ValueError(f"missing owner requirement {term}")
    for path in ("GEMINI.md", "docs/agent-workflow.md", "docs/test-operations.md"):
        if "AGENTS.md#owner-decisions-on-budget-extensions" not in sources[path]:
            raise ValueError(f"missing budget policy link in {path}")
    for path in ("AGENTS.md", "GEMINI.md", "docs/localization.md", "docs/agent-safeguards.md"):
        if not all(term in sources[path] for term in ("Polish", "English")):
            raise ValueError(f"missing language guidance in {path}")
    ops = sources["docs/test-operations.md"]
    if "distributes starts only" in ops or not all(t in ops for t in
            ("offer_sha256", "assign-grant", "active_seconds", "local_test_seconds", "PAUSE_ONLY", "minimum_deltas")):
        raise ValueError("incomplete budget lifecycle")
    table = ops.partition("### Fixed default extension\n")[2].split("\n##", 1)[0]
    for size, base in task_ops.SIZE_LIMITS.items():
        delta = task_ops.default_extension(size)
        standard = [size, base["max_units"], int(base["active_minutes"]), int(base["local_test_minutes"]),
                    base["local_starts"], base["full_starts"]]
        values = [size, int(delta["active_seconds"]/60), int(delta["local_test_seconds"]/60),
                  delta["local_starts"], delta["full_starts"]]
        for source, row in ((ops.split("### Fixed default extension")[0], standard), (table, values)):
            if [s for s in source.splitlines() if s.startswith(f"| {size} |")] != ["| " + " | ".join(map(str, row)) + " |"]:
                raise ValueError(f"wrong documented budget for {size}")


def _check_repair_policy(sources):
    """Catch missing routes and known obsolete tester assignments in DC01."""
    for name in ("AGENTS.md", "GEMINI.md", "docs/agent-workflow.md", "docs/tests.md"):
        prefix = "" if name.startswith("docs/") else "docs/"
        if f"]({prefix}test-selection.md#repair-iterations)" not in sources[name]:
            raise ValueError(f"{name} must link to the shared repair policy")
    selection = sources["docs/test-selection.md"]
    if selection.splitlines().count("## Repair iterations") != 1:
        raise ValueError("missing or duplicate repair policy")
    section = selection.split("## Repair iterations\n", 1)[-1].split("\n## ", 1)[0]
    for term in ("TARGETED", "FULL", "failed IDs", "affected targets", "safety guards"):
        if term not in section:
            raise ValueError(f"repair policy missing {term}")
    obsolete = re.compile(
        r"\b(?:assign|use|require) `?integration_tests`?(?: after every edit| for MEDIUM|[.])"
        r"|\brequire a separate tester\b|\buse the independent test role\b"
        r"|\brun the complete planned level once per assignment\b"
        r"|\baffected specialists, `?integration_tests`? and independent",
        re.I,
    )
    for name, body in sources.items():
        if obsolete.search(" ".join(body.split())):
            raise ValueError(f"{name} retains a mandatory test agent")


def check_role_contract(rules, roles, workflow, gemini=None, review_guide=None, github_guide=None):
    """Check every role's route to the shared requirements without copying them into each TOML."""
    if set(roles) != ROLE_NAMES:
        raise ValueError(f"unexpected role differences: {sorted(set(roles) ^ ROLE_NAMES)}")
    if rules.count("\n## Sources of Truth\n") != 1 or rules.count("\n## Mandatory Rules\n") != 1:
        raise ValueError("missing or duplicate agent policy section")
    sources, mandatory = rules.split("\n## Sources of Truth\n")[1].split("\n## Mandatory Rules\n")
    for guide in PROTECTED_GUIDES:
        path = f"docs/{guide}.md"
        if not Path(path).is_file() or not all(f"]({path})" in section for section in (sources, mandatory)):
            raise ValueError(f"missing protected guide or policy reference: {path}")
    review_path = "docs/agent-reviews.md"
    if not Path(review_path).is_file() or (review_guide is not None and not review_guide.strip()):
        raise ValueError(f"missing review guide: {review_path}")
    if not all(re.search(r"\]\(docs/agent-reviews\.md(?:#[a-z0-9-]+)?\)", section) for section in (sources, mandatory)):
        raise ValueError(f"missing review guide reference in AGENTS.md: {review_path}")
    if gemini is not None:
        if not re.search(r"\]\(docs/agent-reviews\.md(?:#[a-z0-9-]+)?\)", gemini):
            raise ValueError(f"missing review guide reference in GEMINI.md: {review_path}")
        if "scripts/review_state.py" not in gemini:
            raise ValueError("GEMINI.md must reference scripts/review_state.py")
    if not re.search(r"\]\(agent-reviews\.md(?:#[a-z0-9-]+)?\)", workflow):
        raise ValueError("docs/agent-workflow.md must reference agent-reviews.md")
    for text in (rules, workflow, gemini or rules):
        if "scripts/test_cycle.py" not in text or "diagnostic-only" not in text or re.search(
                r"require a separate tester|(?:use|assign) .?integration_tests.? (?:for|after)", text, re.I):
            raise ValueError("routine verification must be scripted")
    if "diagnostic-only" not in roles["integration_tests"]["developer_instructions"]:
        raise ValueError("integration_tests must remain optional")
    for role, definition in roles.items():
        fields = ("description", "model", "model_reasoning_effort", "developer_instructions")
        if definition.get("name") != role or any(
            not isinstance(definition.get(k), str) or not definition[k].strip() for k in fields
        ):
            raise ValueError(f"invalid role: {role}")
        model = "gpt-6.2-sol" if role in {"impact_analysis", "integration_tests", "build_release"} else "gpt-6.3-astra"
        effort = ("medium" if role == "integration_tests" else
                  "xhigh" if role in {"security", "contract_review", "sync_engine"} else "high")
        if (definition["model"], definition["model_reasoning_effort"]) != (model, effort):
            raise ValueError(f"unapproved model or reasoning effort for {role}")
        if f"| `{role}` |" not in workflow:
            raise ValueError(f"missing role in workflow: {role}")
        instructions = definition["developer_instructions"]
        for path in ("AGENTS.md", "docs/agent-workflow.md", "docs/agent-safeguards.md", review_path):
            if not Path(path).is_file() or path not in instructions:
                raise ValueError(f"{role} must reference {path}")
        if TASK_REFERENCE.search(definition["description"] + "\n" + instructions):
            raise ValueError(f"move task-specific context out of role: {role}")
    _check_publication_authority(rules, roles, workflow, gemini=gemini, review_guide=review_guide, github_guide=github_guide)


def protection_sources():
    agents = Path("AGENTS.md")
    rules = agents.read_text()
    config = tomllib.loads(Path(".codex/config.toml").read_text())
    assert agents.stat().st_size <= config["project_doc_max_bytes"]
    roles = {p.stem: tomllib.loads(p.read_text()) for p in Path(".codex/agents").glob("*.toml")}
    workflow = Path("docs/agent-workflow.md").read_text()
    gemini = Path("GEMINI.md").read_text()
    review_guide = Path("docs/agent-reviews.md").read_text()
    github_guide = Path("docs/github.md").read_text()
    check_role_contract(rules, roles, workflow, gemini=gemini, review_guide=review_guide, github_guide=github_guide)

    policy = {
        "AGENTS.md": rules,
        "GEMINI.md": gemini,
        "docs/agent-workflow.md": workflow,
        "docs/tests.md": Path("docs/tests.md").read_text(),
        "docs/test-selection.md": Path("docs/test-selection.md").read_text(),
        "docs/phase-3.2.3-tests.md": Path("docs/phase-3.2.3-tests.md").read_text(),
        "integration_tests": roles["integration_tests"]["developer_instructions"],
    }
    for path in ("docs/test-operations.md", "docs/localization.md", "docs/agent-safeguards.md"):
        policy[path] = Path(path).read_text()
    for guide in ("test-publication", "agent-reviews"):
        path = f"docs/{guide}.md"
        policy[path] = Path(path).read_text()
    _check_continuity(policy)
    for path, broken in (("AGENTS.md", rules.replace("every 15 minutes", "occasionally")),
                         ("GEMINI.md", gemini.replace("#continuous-repair-and-owner-control", "")),
                         ("docs/test-operations.md", policy["docs/test-operations.md"] + "Three consecutive failures block another fix")):
        try:
            _check_continuity({**policy, path: broken})
        except ValueError:
            continue
        raise AssertionError(f"obsolete repair policy accepted in {path}")
    _check_budget_policy(policy)
    ops = policy["docs/test-operations.md"]
    for path, altered in (
        ("AGENTS.md", rules.replace("1. **“Dodaj", "3. **“Dodaj")),
        ("AGENTS.md", rules.replace("interactive buttons", "no buttons")),
        ("AGENTS.md", rules.replace("never replaces the funding choices", "replaces the funding choices")),
        ("AGENTS.md", rules.replace("50%", "currently unavailable")),
        ("GEMINI.md", gemini.replace("#owner-decisions-on-budget-extensions", "")),
        ("docs/test-operations.md", ops.replace("| SMALL | 30 |", "| SMALL | 99 |")),
        ("docs/test-operations.md", ops.replace("offer_sha256", "old_amount")),
        ("docs/test-operations.md", ops + "distributes starts only"),
    ):
        try:
            _check_budget_policy({**policy, path: altered})
        except ValueError:
            continue
        raise AssertionError(f"DC01 accepted broken budget policy in {path}")
    _check_repair_policy(policy)
    for name, bad in (
        ("AGENTS.md", rules.replace("#repair-iterations", "#removed")),
        ("GEMINI.md", gemini + "\nMEDIUM and HIGH require a separate tester."),
        ("docs/agent-workflow.md", workflow + "\nUse `integration_tests` after every edit."),
        ("docs/test-selection.md", policy["docs/test-selection.md"].replace("## Repair iterations", "")),
        ("docs/test-selection.md", policy["docs/test-selection.md"].replace("failed IDs", "")),
        ("integration_tests", "Run the complete planned level once per assignment."),
    ):
        try:
            _check_repair_policy({**policy, name: bad})
        except ValueError:
            continue
        raise AssertionError(f"invalid repair policy accepted in {name}")

    # Exercise failures in memory, without changing a checked-out file.
    sync = roles["sync_engine"]
    instructions = sync["developer_instructions"]
    sources_part, mandatory_part = rules.split("\n## Mandatory Rules\n")
    for bad_rules, bad_roles, bad_workflow, bad_gemini, bad_review, bad_github in (
        (rules, {**roles, "security": dict(roles["security"], model_reasoning_effort="low")}, workflow, gemini, review_guide, github_guide),
        (rules, {**roles, "gui": dict(roles["gui"], model="other")}, workflow, gemini, review_guide, github_guide),
        (rules, {k: v for k, v in roles.items() if k != "database"}, workflow, gemini, review_guide, github_guide),
        (rules + " require a separate tester", roles, workflow, gemini, review_guide, github_guide),
        (rules, roles, workflow.replace("scripts/test_cycle.py", "missing"), gemini, review_guide, github_guide),
        (rules, roles, workflow, gemini.replace("diagnostic-only", "mandatory"), review_guide, github_guide),
        (rules, {**roles, "extra_role": sync}, workflow, gemini, review_guide, github_guide),
        (rules, {**roles, "sync_engine": {**sync, "name": "other"}}, workflow, gemini, review_guide, github_guide),
        (rules.replace("](docs/sqlite-recovery.md)", "](missing)", 1), roles, workflow, gemini, review_guide, github_guide),
        (sources_part.replace("docs/agent-reviews.md", "missing") + "\n## Mandatory Rules\n" + mandatory_part, roles, workflow, gemini, review_guide, github_guide),
        (sources_part + "\n## Mandatory Rules\n" + mandatory_part.replace("docs/agent-reviews.md", "missing"), roles, workflow, gemini, review_guide, github_guide),
        (rules, roles, workflow.replace("agent-reviews.md", "missing"), gemini, review_guide, github_guide),
        (rules, roles, workflow, gemini.replace("docs/agent-reviews.md", "missing"), review_guide, github_guide),
        (rules, roles, workflow, gemini.replace("scripts/review_state.py", ""), review_guide, github_guide),
        (rules, {**roles, "sync_engine": {**sync, "developer_instructions": instructions.replace("AGENTS.md", "")}}, workflow, gemini, review_guide, github_guide),
        (rules, {**roles, "sync_engine": {**sync, "developer_instructions": instructions.replace("docs/agent-reviews.md", "")}}, workflow, gemini, review_guide, github_guide),
        (rules, {**roles, "sync_engine": {**sync, "description": "Review phase 5.2"}}, workflow, gemini, review_guide, github_guide),
        # Variant A negative cases (Codex-only commit and GitHub publication authority)
        (sources_part.replace("#commit-and-github-publication-authority", "#missing") + "\n## Mandatory Rules\n" + mandatory_part, roles, workflow, gemini, review_guide, github_guide),
        (sources_part + "\n## Mandatory Rules\n" + mandatory_part.replace("primary Codex coordinator", "coordinator"), roles, workflow, gemini, review_guide, github_guide),
        (rules.replace("only the owner-authorized primary Codex coordinator may perform authorized remote writes", "Only the coordinator may perform authorized remote writes"), roles, workflow, gemini, review_guide, github_guide),
        (rules, roles, workflow.replace("primary Codex coordinator", "coordinator"), gemini, review_guide, github_guide),
        (rules, roles, workflow, gemini.replace("strictly read-only on GitHub", "read-only"), review_guide, github_guide),
        (rules, roles, workflow, gemini + "\nA separate owner grant is required for writes.\n", review_guide, github_guide),
        (rules, roles, workflow, gemini, review_guide.replace("primary Codex coordinator", "coordinator"), github_guide),
        (rules, roles, workflow, gemini, review_guide, github_guide.replace("Strictly read-only on GitHub", "A separate owner grant and the publication checks below are required for writes.")),
        (rules, roles, workflow, gemini, review_guide, github_guide.replace("PR creation or updates, branch history alignment, ", "")),
        (rules, {**roles, "sync_engine": {**sync, "developer_instructions": instructions.replace("PR creation or updates, ", "")}}, workflow, gemini, review_guide, github_guide),
        (rules, {**roles, "sync_engine": {**sync, "developer_instructions": instructions.replace("branch history alignment, ", "")}}, workflow, gemini, review_guide, github_guide),
        (rules, {**roles, "sync_engine": {**sync, "developer_instructions": instructions.replace("project commits, ", "")}}, workflow, gemini, review_guide, github_guide),
    ):
        try:
            check_role_contract(bad_rules, bad_roles, bad_workflow, gemini=bad_gemini, review_guide=bad_review, github_guide=bad_github)
        except ValueError:
            continue
        raise AssertionError("invalid agent policy accepted")


def documentation_links():
    for path in [*Path(".").glob("*.md"), *Path("docs").rglob("*.md")]:
        for link in re.findall(r"\]\(([^)]+)\)", path.read_text()):
            target = link.split("#")[0]
            if target and "://" not in target and not (path.parent / target).is_file():
                raise ValueError(f"{path}: broken link")


def docs():
    protection_sources()
    documentation_links()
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
    for path in ("CHANGELOG.md", "docs/architecture.md", "docs/database.md", "docs/agent-reviews.md",
                 "docs/test-performance.md", "docs/test-selection.md", "docs/test-operations.md", "docs/test-publication.md",
                 "scripts/test-regression.sh", "scripts/review_state.py", "scripts/runtime_env.py",
                 "scripts/test_plan.py",
                 "scripts/test-impact.json", "scripts/checkpoint.py", "scripts/t3_tests.py", "scripts/task_ops.py", "scripts/test_cycle.py", "scripts/ci_wait.py", "scripts/dependency_cache.py"):
        assert Path(path).stat().st_size
    # Keep test module import local so standalone packaging checks stay decoupled.
    import test_plan
    test_plan.load_impact_rules(Path("."))
    dc01_policy_check(
        Path("AGENTS.md").read_text(encoding="utf-8"),
        Path("GEMINI.md").read_text(encoding="utf-8"),
        Path("docs/agent-reviews.md").read_text(encoding="utf-8"),
        sorted(Path(".codex/agents").glob("*.toml")),
    )
    # Negative DC01 checks: duplicate headings, task ID/private path leaks, stale authority wording.
    for bad_agents in (
        Path("AGENTS.md").read_text(encoding="utf-8") + "\n## Mandatory Rules\n",
        Path("AGENTS.md").read_text(encoding="utf-8") + "\nrd-t3\n",
        Path("AGENTS.md").read_text(encoding="utf-8") + "\n/root/.local/state/\n",
    ):
        try:
            dc01_policy_check(
                bad_agents,
                Path("GEMINI.md").read_text(encoding="utf-8"),
                Path("docs/agent-reviews.md").read_text(encoding="utf-8"),
                sorted(Path(".codex/agents").glob("*.toml")),
            )
        except ValueError:
            continue
        raise AssertionError("DC01 accepted invalid policy document")
    try:
        dc01_policy_check(
            Path("AGENTS.md").read_text(encoding="utf-8"),
            Path("GEMINI.md").read_text(encoding="utf-8"),
            "Keep the existing POSTEP-PL.md as the authority for time and attempts.",
            sorted(Path(".codex/agents").glob("*.toml")),
        )
    except ValueError:
        pass
    else:
        raise AssertionError("DC01 accepted stale POSTEP-PL authority wording")
    import review_state_tests
    review_state_tests.run_checks()


def dc01_policy_check(agents_text, gemini_text, reviews_text, role_tomls):
    if len(re.findall(r"^## Mandatory Rules$", agents_text, re.M)) != 1:
        raise ValueError("DC01: AGENTS.md must have exactly one Mandatory Rules heading")
    if len(re.findall(r"^## Sources of Truth$", agents_text, re.M)) != 1:
        raise ValueError("DC01: AGENTS.md must have exactly one Sources of Truth heading")
    if len(role_tomls) != 10:
        raise ValueError("DC01: expected exactly 10 role TOML files")
    for label, text in (("AGENTS.md", agents_text), ("GEMINI.md", gemini_text)):
        for forbidden in ("/root/.local/state", "/home/administrator", "rd-t3"):
            if forbidden in text:
                raise ValueError(f"DC01: private/task reference leaked in {label}")
    if "POSTEP-PL.md as the authority" in reviews_text or "task-ledger.json" not in reviews_text:
        raise ValueError("DC01: docs/agent-reviews.md authority wording mismatch")
    for toml_path in role_tomls:
        raw = toml_path.read_text(encoding="utf-8")
        for forbidden in ("/root/.local/state", "/home/administrator", "rd-t3"):
            if forbidden in raw:
                raise ValueError(f"DC01: private/task reference leaked in {toml_path}")


if __name__ == "__main__":
    if WORKFLOWS.is_dir():
        workflows()
    if MANIFEST.is_file():
        manifest_environment(yaml.safe_load(MANIFEST.read_text()))
    for directory in sys.argv[1:]:
        assert Path(directory).is_dir()
        scan(Path(directory))
