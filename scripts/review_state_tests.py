"""Isolated deterministic acceptance fixtures for Revolution Drive review state (DC01).

Covers A01-A18 using tiny throwaway Git repositories and private temporary state
roots. No network, no real checkouts, no real task records, and no provider calls.
"""
from __future__ import annotations

from contextlib import contextmanager
import hashlib
import importlib.util
import json
import os
from pathlib import Path
import re
import stat
import subprocess as sp
import sys
import tempfile
import types

SCRIPTS_DIR = Path(__file__).resolve().parent
if str(SCRIPTS_DIR) not in sys.path:
    sys.path.insert(0, str(SCRIPTS_DIR))

import evidence  # noqa: E402
import review_state as rs  # noqa: E402

SYNTH_AUTHOR = "Test Bot"
SYNTH_EMAIL = "test@example.invalid"


def _cli_env(home: Path, state_home: Path, *, extra: dict[str, str] | None = None) -> dict[str, str]:
    env = {
        "PATH": os.environ.get("PATH", "/usr/bin:/bin"),
        "HOME": str(home),
        "XDG_STATE_HOME": str(state_home),
        "XDG_DATA_HOME": str(home / "data"),
        "XDG_CONFIG_HOME": str(home / "config"),
        "XDG_CACHE_HOME": str(home / "cache"),
        "LC_ALL": "C.UTF-8",
        "LANG": "C.UTF-8",
        "TZ": "UTC",
        "PYTHONDONTWRITEBYTECODE": "1",
    }
    if extra:
        env.update(extra)
    return env


def _git_env(home: Path, state_home: Path) -> dict[str, str]:
    return _cli_env(
        home,
        state_home,
        extra={
            "GIT_CONFIG_NOSYSTEM": "1",
            "GIT_CONFIG_GLOBAL": os.devnull,
            "GIT_ATTR_NOSYSTEM": "1",
            "GIT_TERMINAL_PROMPT": "0",
            "GIT_AUTHOR_NAME": SYNTH_AUTHOR,
            "GIT_AUTHOR_EMAIL": SYNTH_EMAIL,
            "GIT_AUTHOR_DATE": "2026-01-01T00:00:00Z",
            "GIT_COMMITTER_NAME": SYNTH_AUTHOR,
            "GIT_COMMITTER_EMAIL": SYNTH_EMAIL,
            "GIT_COMMITTER_DATE": "2026-01-01T00:00:00Z",
        },
    )


def _git(repo: Path, env: dict[str, str], *args: str, input_bytes: bytes | None = None, check: bool = True) -> sp.CompletedProcess:
    return sp.run(
        ["git", "-C", str(repo), *args],
        input=input_bytes,
        stdout=sp.PIPE,
        stderr=sp.PIPE,
        env=env,
        timeout=30,
        check=check,
    )


def _run_cli(env: dict[str, str], *args: str, stdin_bytes: bytes | None = None) -> tuple[int, dict]:
    proc = sp.run(
        [sys.executable, "-B", str(SCRIPTS_DIR / "review_state.py"), *args],
        input=stdin_bytes,
        stdout=sp.PIPE,
        stderr=sp.PIPE,
        env=env,
        timeout=30,
    )
    text = proc.stdout.decode("utf-8", errors="replace").strip()
    if text.startswith("{"):
        return proc.returncode, json.loads(text)
    return proc.returncode, {"raw_stdout": text, "raw_stderr": proc.stderr.decode("utf-8", errors="replace")}


def _write_private_json(path: Path, data: object) -> Path:
    path.parent.mkdir(mode=0o700, parents=True, exist_ok=True)
    raw = json.dumps(data, sort_keys=True, indent=2).encode("utf-8")
    fd = os.open(str(path), os.O_WRONLY | os.O_CREAT | os.O_TRUNC | getattr(os, "O_NOFOLLOW", 0), 0o600)
    try:
        os.fchmod(fd, 0o600)
        os.write(fd, raw)
    finally:
        os.close(fd)
    return path


@contextmanager
def _temp_cwd(path: Path):
    prev = os.getcwd()
    os.chdir(str(path))
    try:
        yield
    finally:
        os.chdir(prev)


def _build_synthetic_repo(root: Path, env: dict[str, str], *, object_format: str = "sha256", with_gap: bool = False) -> Path:
    """Create a tiny self-contained repo that satisfies real evidence.baseline/verify."""
    repo = root / "repo"
    repo.mkdir(mode=0o700)
    _git(repo, env, "init", "--quiet", f"--object-format={object_format}", "-b", "feature/test")
    # Build minimal files required by evidence.commands() and evidence.inventory()
    (repo / "scripts").mkdir()
    (repo / "packaging").mkdir()
    (repo / "data").mkdir()
    (repo / "flatpak").mkdir()
    (repo / "scripts" / "check.sh").write_text("#!/bin/sh\nexit 0\n")
    (repo / "packaging" / "pkg.sh").write_text("#!/bin/sh\nexit 0\n")
    (repo / "flatpak" / "fusermount3-host").write_text("#!/bin/sh\nexit 0\n")
    (repo / "docs").mkdir()
    cases = {}
    doc_lines = ["# Synthetic test guide\n"]
    for cid in sorted(evidence.REQUIRED):
        if with_gap and cid == "FS09":
            cases[cid] = {"tests": ["synth_check"], "gap": "Synthetic documented gap"}
        else:
            cases[cid] = {"tests": ["synth_check"]}
        doc_lines.append(f"| {cid} | synthetic |\n")
    (repo / "scripts" / "cases.json").write_text(json.dumps(cases, sort_keys=True, indent=2) + "\n")
    (repo / "scripts" / "rust-baseline.txt").write_text(evidence.BUS + "\n")
    (repo / "scripts" / "evidence.py").write_text("# synthetic placeholder\n")
    (repo / "docs" / "tests.md").write_text("".join(doc_lines))
    (repo / "app.txt").write_text("base\n")
    _git(repo, env, "add", "--", ".")
    _git(repo, env, "commit", "--quiet", "-m", "initial synthetic commit")
    return repo


def _make_report(repo: Path, env: dict[str, str], *, head: str, digest: str, mode: str = "pass") -> tuple[bytes, int]:
    """Generate a real evidence.py report matching the repo's baseline."""
    with _temp_cwd(repo):
        def g(*args):
            return _git(repo, env, *args).stdout

        floor = evidence.baseline(g)
        cmds = sorted(evidence.commands())
        passed = [evidence.BUS, "synth_check"]
        failed: list[str] = []
        errors: list[str] = []
        blocked: list[str] = []
        ignored = sorted(evidence.IGNORES)
        if mode == "fail":
            failed = ["synth_check"]
            passed = [evidence.BUS]
        elif mode == "incomplete":
            blocked = ["missing synthetic check"]
        elif mode == "wrong_ignored":
            ignored = []
        observed = dict(
            passed=passed,
            failed=failed,
            ignored=ignored,
            commands=cmds,
            errors=errors,
            blocked=blocked,
        )
        identity = dict(sha=head, head=head, digest=digest, seed=rs.SEED)
        doc = evidence.report(identity, observed, floor)
        data = json.dumps(doc, sort_keys=True, indent=2).encode("utf-8")
        return data, doc["verdict"]["code"]


def _stage_change(repo: Path, env: dict[str, str], filename: str, content: bytes, mode: int = 0o644) -> None:
    target = repo / filename
    target.parent.mkdir(parents=True, exist_ok=True)
    target.write_bytes(content)
    target.chmod(mode)
    _git(repo, env, "add", "--", filename)


def _current_digest(repo: Path) -> str:
    info = rs.inspect_repo(str(repo))
    return rs.verify_index_matches_worktree(repo, Path(info["git_dir"]), info["object_format"])


class Harness:
    def __init__(self, tmp: Path, *, object_format: str = "sha256", with_gap: bool = False):
        self.tmp = tmp
        self.home = tmp / "home"
        self.state_home = tmp / "state"
        self.work = tmp / "inputs"
        for d in (self.home, self.state_home, self.work):
            d.mkdir(mode=0o700, parents=True, exist_ok=True)
        self.env = _cli_env(self.home, self.state_home)
        self.git_env = _git_env(self.home, self.state_home)
        self.repo = _build_synthetic_repo(tmp, self.git_env, object_format=object_format, with_gap=with_gap)
        self.base_commit = _git(self.repo, self.git_env, "rev-parse", "HEAD").stdout.decode().strip()
        self.base_tree = _git(self.repo, self.git_env, "rev-parse", "HEAD^{tree}").stdout.decode().strip()
        self.reports = tmp / "reports"
        self.reports.mkdir(mode=0o700)
        self._seq = 0

    def next_input(self, obj: object) -> str:
        self._seq += 1
        p = self.work / f"in-{self._seq}.json"
        return str(_write_private_json(p, obj))

    def init(self, task: str = "task-one", risk: str = "MEDIUM", client: str = "antigravity", writer: str = "writer-1", policy_id: str = "pol-1") -> tuple[int, dict]:
        return _run_cli(
            self.env, "init",
            "--task=" + task,
            "--repo", str(self.repo),
            "--repository", "kasiol67/revolution-drive",
            "--scope", "synthetic scope",
            "--policy-id", policy_id,
            "--risk", risk,
            "--risk-reason", "synthetic risk reason",
            "--client", client,
            "--writer", writer,
        )

    def capture(self, task: str, gen: int, *, client: str = "antigravity", writer: str = "writer-1", mode: str = "pass", attach_report: bool = True, extra: dict | None = None) -> tuple[int, dict]:
        payload: dict = {}
        if attach_report:
            # Compute digest inside current process (must match clean env)
            saved_env = dict(os.environ)
            for k in list(os.environ):
                if any(k == p or k.startswith(p + "_") for p in rs.FORBIDDEN_GIT_ENV_PREFIXES):
                    os.environ.pop(k, None)
            try:
                digest = _current_digest(self.repo)
            finally:
                os.environ.clear()
                os.environ.update(saved_env)
            data, rc = _make_report(self.repo, self.git_env, head=self.base_commit, digest=digest, mode=mode)
            self._seq += 1
            rp = self.reports / f"rep-{self._seq}.json"
            fd = os.open(str(rp), os.O_WRONLY | os.O_CREAT | os.O_TRUNC, 0o600)
            try:
                os.fchmod(fd, 0o600)
                os.write(fd, data)
            finally:
                os.close(fd)
            payload["report_path"] = str(rp)
            payload["exit_code"] = rc
        if extra:
            payload.update(extra)
        return _run_cli(
            self.env, "checkpoint",
            "--task=" + task,
            "--mode", "candidate",
            "--input", self.next_input(payload),
            "--client", client,
            "--writer", writer,
            "--expected-generation", str(gen),
        )

    def review(self, task: str, gen: int, payload: dict, *, client: str = "antigravity", writer: str = "writer-1") -> tuple[int, dict]:
        return _run_cli(
            self.env, "checkpoint",
            "--task=" + task,
            "--mode", "review",
            "--input", self.next_input(payload),
            "--client", client,
            "--writer", writer,
            "--expected-generation", str(gen),
        )

    def state_dir(self, task: str = "task-one") -> Path:
        return self.state_home / "revolution-drive-dev" / "tasks" / task


def _finding(fid: str, status: str, loc: str = "app.txt:1") -> dict:
    return {
        "id": fid,
        "status": status,
        "location": loc,
        "consequence": "synthetic consequence",
        "evidence": "synthetic evidence",
    }


def _check_a01_policy_contracts() -> None:
    """A01: Verify policy files in the active snapshot, plus negative contract fixtures."""
    import inputs
    import tomllib
    with _temp_cwd(SCRIPTS_DIR.parent):
        inputs.protection_sources()
        rules = Path("AGENTS.md").read_text()
        roles = {p.stem: tomllib.loads(p.read_text()) for p in Path(".codex/agents").glob("*.toml")}
        workflow = Path("docs/agent-workflow.md").read_text()
        gemini = Path("GEMINI.md").read_text()
        review_guide = Path("docs/agent-reviews.md").read_text()
        s_part, m_part = rules.split("\n## Mandatory Rules\n")
        bad_rules = s_part + "\n## Mandatory Rules\n" + m_part.replace("docs/agent-reviews.md", "missing")
        try:
            inputs.check_role_contract(bad_rules, roles, workflow, gemini=gemini, review_guide=review_guide)
        except ValueError:
            pass
        else:
            raise AssertionError("A01: missing review guide reference accepted")


def _check_a02_init_and_validation(tmp: Path) -> None:
    """A02: Init, reopen, duplicate init, invalid ID, duplicate JSON key, future schema, private modes."""
    prev_umask = os.umask(0o022)
    try:
        h = Harness(tmp / "a02")
        # Create pre-existing POSTEP-PL.md with mode 0600 to prove init preserves it.
        sd = h.state_dir("task-one")
        sd.mkdir(mode=0o700, parents=True)
        (sd.parent).chmod(0o700)
        (sd.parent.parent).chmod(0o700)
        prog = sd / "POSTEP-PL.md"
        fd = os.open(str(prog), os.O_WRONLY | os.O_CREAT | os.O_EXCL, 0o600)
        os.write(fd, b"original progress log\n")
        os.close(fd)

        rc, out = h.init()
        assert rc == 0 and out["progress_log_preserved"] is True, out
        assert prog.read_text() == "original progress log\n"
        # Check modes enforced even under umask 0022
        assert stat.S_IMODE(sd.stat().st_mode) == 0o700
        assert stat.S_IMODE((sd / "review-state.json").stat().st_mode) == 0o600

        # Duplicate init refused
        rc2, _ = h.init()
        assert rc2 == 1

        # Invalid task IDs rejected
        for bad_id in ("../escape", "Bad_Case", "a/b", "", "-start", "end-"):
            rc_bad, _ = h.init(task=bad_id)
            assert rc_bad == 1, f"A02 accepted bad task id: {bad_id}"

        # Status reads cleanly without writes
        rc_st, st = _run_cli(h.env, "status", "--task", "task-one")
        assert rc_st == 0 and st["generation"] == 1 and st["highest_risk"] == "MEDIUM"

        # Duplicate JSON key rejected
        try:
            rs.strict_json_loads(b'{"a": 1, "a": 2}')
        except rs.ReviewError:
            pass
        else:
            raise AssertionError("A02: duplicate JSON key accepted")

        # Non-finite JSON constant rejected
        try:
            rs.strict_json_loads(b'{"a": NaN}')
        except rs.ReviewError:
            pass
        else:
            raise AssertionError("A02: NaN accepted")

        # Future schema rejected
        state_path = sd / "review-state.json"
        doc = json.loads(state_path.read_text())
        doc["schema_version"] = 999
        _write_private_json(state_path, doc)
        rc_fut, _ = _run_cli(h.env, "status", "--task", "task-one")
        assert rc_fut == 1

        # Unsafe state dir mode rejected
        doc["schema_version"] = 1
        _write_private_json(state_path, doc)
        state_path.chmod(0o644)
        rc_perm, _ = _run_cli(h.env, "status", "--task", "task-one")
        assert rc_perm == 1
    finally:
        os.umask(prev_umask)


def _check_a03_a04_a05_medium_lifecycle(tmp: Path) -> None:
    """A03-A05: MEDIUM full CHANGES_REQUIRED, findings lifecycle, 3 increments allowed, 4th refused."""
    h = Harness(tmp / "med")
    rc, _ = h.init(risk="MEDIUM")
    assert rc == 0
    _stage_change(h.repo, h.git_env, "app.txt", b"v1\n")
    rc, cap1 = h.capture("task-one", 1)
    assert rc == 0
    t1 = cap1["candidate_tree"]
    gen = cap1["generation"]

    # A03: FULL CHANGES_REQUIRED advances both full and latest refs for contract_review
    rc, rv1 = h.review("task-one", gen, {
        "receipt_id": "m-r1",
        "role": "contract_review",
        "scope": "FULL",
        "session_mode": "FRESH",
        "verdict": "CHANGES_REQUIRED",
        "client": "antigravity",
        "reviewer_id": "rev-1",
        "candidate_tree": t1,
        "findings": [_finding("F1", "NEW"), _finding("F2", "OPEN")],
    })
    assert rc == 0 and rv1["verdict_eligible"] is False
    gen = rv1["generation"]
    rc_st, st = _run_cli(h.env, "status", "--task", "task-one")
    assert st["roles"]["contract_review"]["last_full_tree"] == t1
    assert st["roles"]["contract_review"]["last_reviewed_tree"] == t1
    assert st["open_findings"] == ["F1", "F2"]
    assert st["task_incremental_streak"] == 0
    rc_v, vp = _run_cli(h.env, "verify", "--task", "task-one")
    assert rc_v == 2 and vp["accepted"] is False

    # A04: Incremental round 1 omits F2 -> F2 MUST stay open; F1 resolved; F3 added
    _stage_change(h.repo, h.git_env, "app.txt", b"v2\n")
    rc, cap2 = h.capture("task-one", gen)
    t2, gen = cap2["candidate_tree"], cap2["generation"]
    rc, rv2 = h.review("task-one", gen, {
        "receipt_id": "m-r2",
        "role": "contract_review",
        "scope": "INCREMENTAL",
        "session_mode": "RESUME",
        "verdict": "CHANGES_REQUIRED",
        "client": "antigravity",
        "reviewer_id": "rev-1",
        "candidate_tree": t2,
        "findings": [_finding("F1", "RESOLVED", loc="app.txt:10"), _finding("F3", "NEW")],
    })
    assert rc == 0 and rv2["open_findings"] == ["F2", "F3"] and rv2["task_incremental_streak"] == 1
    st_f = json.loads((h.state_dir() / "review-state.json").read_text())
    # Original evidence history survives update (SEC-T2-03)
    assert st_f["findings"]["F1"]["history"][0]["location"] == "app.txt:1"
    assert st_f["findings"]["F1"]["history"][-1]["location"] == "app.txt:10"
    gen = rv2["generation"]

    # Incremental round 2: reopen F1, resolve F2
    _stage_change(h.repo, h.git_env, "app.txt", b"v3\n")
    rc, cap3 = h.capture("task-one", gen)
    t3, gen = cap3["candidate_tree"], cap3["generation"]
    # Try APPROVE while F3 still open -> rejected!
    rc_bad, _ = h.review("task-one", gen, {
        "receipt_id": "m-r3-bad",
        "role": "contract_review",
        "scope": "INCREMENTAL",
        "session_mode": "RESUME",
        "verdict": "APPROVE",
        "client": "antigravity",
        "reviewer_id": "rev-1",
        "candidate_tree": t3,
        "findings": [_finding("F2", "RESOLVED")],
    })
    assert rc_bad == 1
    rc, rv3 = h.review("task-one", gen, {
        "receipt_id": "m-r3",
        "role": "contract_review",
        "scope": "INCREMENTAL",
        "session_mode": "RESUME",
        "verdict": "CHANGES_REQUIRED",
        "client": "antigravity",
        "reviewer_id": "rev-1",
        "candidate_tree": t3,
        "findings": [_finding("F1", "OPEN"), _finding("F2", "RESOLVED")],
    })
    assert rc == 0 and rv3["task_incremental_streak"] == 2
    state_doc = json.loads((h.state_dir() / "review-state.json").read_text())
    assert state_doc["findings"]["F1"]["status"] == "REOPENED"
    gen = rv3["generation"]

    # A05: Incremental round 3 APPROVE resolves F1 and F3 -> accepted!
    _stage_change(h.repo, h.git_env, "app.txt", b"v4\n")
    rc, cap4 = h.capture("task-one", gen)
    t4, gen = cap4["candidate_tree"], cap4["generation"]
    rc, rv4 = h.review("task-one", gen, {
        "receipt_id": "m-r4",
        "role": "contract_review",
        "scope": "INCREMENTAL",
        "session_mode": "RESUME",
        "verdict": "APPROVE",
        "client": "antigravity",
        "reviewer_id": "rev-1",
        "candidate_tree": t4,
        "findings": [_finding("F1", "RESOLVED"), _finding("F3", "RESOLVED")],
    })
    assert rc == 0 and rv4["verdict_eligible"] is True and rv4["task_incremental_streak"] == 3
    gen = rv4["generation"]
    rc_v, vp = _run_cli(h.env, "verify", "--task", "task-one")
    assert rc_v == 0 and vp["accepted"] is True

    # 4th consecutive incremental MUST be refused!
    _stage_change(h.repo, h.git_env, "app.txt", b"v5\n")
    rc, cap5 = h.capture("task-one", gen)
    t5, gen = cap5["candidate_tree"], cap5["generation"]
    rc_4th, _ = h.review("task-one", gen, {
        "receipt_id": "m-r5-bad",
        "role": "contract_review",
        "scope": "INCREMENTAL",
        "session_mode": "RESUME",
        "verdict": "APPROVE",
        "client": "antigravity",
        "reviewer_id": "rev-1",
        "candidate_tree": t5,
    })
    assert rc_4th == 1

    # Fresh FULL resets streak to 0 and accepts
    rc, rv5 = h.review("task-one", gen, {
        "receipt_id": "m-r5-full",
        "role": "contract_review",
        "scope": "FULL",
        "session_mode": "FRESH",
        "verdict": "APPROVE",
        "client": "antigravity",
        "reviewer_id": "rev-2",
        "candidate_tree": t5,
    })
    assert rc == 0 and rv5["task_incremental_streak"] == 0


def _check_a06_a07_a08_a09_high_lifecycle(tmp: Path) -> None:
    """A06-A09: HIGH fresh pair, self-review/consultation blocked, VERIFIED never accepts, 2 incr rounds max, BLOCKED safe."""
    h = Harness(tmp / "high")
    rc, _ = h.init(risk="HIGH")
    assert rc == 0
    _stage_change(h.repo, h.git_env, "app.txt", b"h1\n")
    rc, cap1 = h.capture("task-one", 1)
    t1, gen = cap1["candidate_tree"], cap1["generation"]

    # Pre-edit consultation cannot count
    rc_c, _ = h.review("task-one", gen, {
        "receipt_id": "h-consult",
        "purpose": "pre_edit_consultation",
        "role": "security",
        "scope": "FULL",
        "session_mode": "FRESH",
        "verdict": "APPROVE",
        "client": "antigravity",
        "reviewer_id": "sec-1",
        "candidate_tree": t1,
    })
    assert rc_c == 1

    # Writer as reviewer rejected
    rc_s, _ = h.review("task-one", gen, {
        "receipt_id": "h-self",
        "role": "security",
        "scope": "FULL",
        "session_mode": "FRESH",
        "verdict": "APPROVE",
        "client": "antigravity",
        "reviewer_id": "writer-1",
        "candidate_tree": t1,
    })
    assert rc_s == 1

    # A09: BLOCKED advances neither baseline nor streak and does not pin active_round scope
    rc_blk, blk = h.review("task-one", gen, {
        "receipt_id": "h-blk",
        "role": "security",
        "scope": "FULL",
        "session_mode": "FRESH",
        "verdict": "BLOCKED",
        "client": "antigravity",
        "reviewer_id": "sec-1",
        "candidate_tree": t1,
    })
    assert rc_blk == 0
    gen = blk["generation"]
    _, st_b = _run_cli(h.env, "status", "--task", "task-one")
    assert st_b["roles"]["security"]["last_full_tree"] is None

    # Inter-role independence: same reviewer_id or session_ref cannot approve both HIGH roles (SEC-T2-02)
    rc, rv_sec = h.review("task-one", gen, {
        "receipt_id": "h-sec-1",
        "role": "security",
        "scope": "FULL",
        "session_mode": "FRESH",
        "verdict": "APPROVE",
        "client": "antigravity",
        "reviewer_id": "sec-1",
        "session_ref": "sess-sec-1",
        "candidate_tree": t1,
    })
    assert rc == 0
    gen = rv_sec["generation"]
    rc_same_id, _ = h.review("task-one", gen, {
        "receipt_id": "h-cr-dup-id",
        "role": "contract_review",
        "scope": "FULL",
        "session_mode": "FRESH",
        "verdict": "APPROVE",
        "client": "antigravity",
        "reviewer_id": "sec-1",
        "candidate_tree": t1,
    })
    assert rc_same_id == 1
    rc_same_sess, _ = h.review("task-one", gen, {
        "receipt_id": "h-cr-dup-sess",
        "role": "contract_review",
        "scope": "FULL",
        "session_mode": "FRESH",
        "verdict": "APPROVE",
        "client": "antigravity",
        "reviewer_id": "cr-1",
        "session_ref": "sess-sec-1",
        "candidate_tree": t1,
    })
    assert rc_same_sess == 1
    rc_v, vp = _run_cli(h.env, "verify", "--task", "task-one")
    assert rc_v == 2 and vp["accepted"] is False

    # Other role's baseline MUST remain None after security FULL
    _, st_mid = _run_cli(h.env, "status", "--task", "task-one")
    assert st_mid["roles"]["security"]["last_full_tree"] == t1
    assert st_mid["roles"]["contract_review"]["last_full_tree"] is None

    # Second FULL contract_review APPROVE completes pair -> ACCEPTED
    rc, rv_cr = h.review("task-one", gen, {
        "receipt_id": "h-cr-1",
        "role": "contract_review",
        "scope": "FULL",
        "session_mode": "FRESH",
        "verdict": "APPROVE",
        "client": "antigravity",
        "reviewer_id": "cr-1",
        "session_ref": "sess-cr-1",
        "candidate_tree": t1,
    })
    assert rc == 0
    gen = rv_cr["generation"]
    rc_v, vp = _run_cli(h.env, "verify", "--task", "task-one")
    assert rc_v == 0 and vp["accepted"] is True

    # A07: Correction invalidates prior pair
    _stage_change(h.repo, h.git_env, "app.txt", b"h2\n")
    rc, cap2 = h.capture("task-one", gen)
    t2, gen = cap2["candidate_tree"], cap2["generation"]
    rc_v, vp = _run_cli(h.env, "verify", "--task", "task-one")
    assert rc_v == 2 and vp["accepted"] is False

    # Incremental APPROVE forbidden on HIGH
    rc_bad_app, _ = h.review("task-one", gen, {
        "receipt_id": "h-incr-bad",
        "role": "security",
        "scope": "INCREMENTAL",
        "session_mode": "RESUME",
        "verdict": "APPROVE",
        "client": "antigravity",
        "reviewer_id": "sec-1",
        "candidate_tree": t2,
    })
    assert rc_bad_app == 1

    # A08: Two roles on SAME incremental candidate count ONCE toward task_incremental_streak
    rc, r_inc1 = h.review("task-one", gen, {
        "receipt_id": "h-inc1-sec",
        "role": "security",
        "scope": "INCREMENTAL",
        "session_mode": "RESUME",
        "verdict": "VERIFIED",
        "client": "antigravity",
        "reviewer_id": "sec-1",
        "candidate_tree": t2,
    })
    assert rc == 0 and r_inc1["task_incremental_streak"] == 1
    gen = r_inc1["generation"]

    # Duplicate receipt refused
    rc_dup, _ = h.review("task-one", gen, {
        "receipt_id": "h-inc1-sec",
        "role": "contract_review",
        "scope": "INCREMENTAL",
        "session_mode": "RESUME",
        "verdict": "VERIFIED",
        "client": "antigravity",
        "reviewer_id": "cr-1",
        "candidate_tree": t2,
    })
    assert rc_dup == 1

    rc, r_inc2 = h.review("task-one", gen, {
        "receipt_id": "h-inc1-cr",
        "role": "contract_review",
        "scope": "INCREMENTAL",
        "session_mode": "RESTORE",
        "verdict": "VERIFIED",
        "client": "codex",
        "reviewer_id": "cr-2",
        "candidate_tree": t2,
    })
    assert rc == 0 and r_inc2["task_incremental_streak"] == 1
    gen = r_inc2["generation"]

    # VERIFIED never accepts HIGH
    rc_v, vp = _run_cli(h.env, "verify", "--task", "task-one")
    assert rc_v == 2 and vp["accepted"] is False

    # 2nd incremental round allowed: open SEC-X1 on t3, test cross-role resolution refused (CR-03 / SEC-T2-03)
    _stage_change(h.repo, h.git_env, "app.txt", b"h3\n")
    rc, cap3 = h.capture("task-one", gen)
    t3, gen = cap3["candidate_tree"], cap3["generation"]
    rc_open_sec, rv_os = h.review("task-one", gen, {
        "receipt_id": "h-inc2-sec-find",
        "role": "security",
        "scope": "INCREMENTAL",
        "session_mode": "RESUME",
        "verdict": "CHANGES_REQUIRED",
        "client": "antigravity",
        "reviewer_id": "sec-1",
        "candidate_tree": t3,
        "findings": [_finding("SEC-X1", "NEW")],
    })
    assert rc_open_sec == 0 and rv_os["task_incremental_streak"] == 2
    gen = rv_os["generation"]
    # Cross-role finding resolution MUST be refused (CR-03 / SEC-T2-03)
    rc_xrole, _ = h.review("task-one", gen, {
        "receipt_id": "h-inc2-cr-xrole",
        "role": "contract_review",
        "scope": "INCREMENTAL",
        "session_mode": "RESUME",
        "verdict": "VERIFIED",
        "client": "antigravity",
        "reviewer_id": "cr-1",
        "candidate_tree": t3,
        "findings": [_finding("SEC-X1", "RESOLVED")],
    })
    assert rc_xrole == 1
    # Mixed INCREMENTAL -> FULL transition on SAME candidate t3 resets streak & records FULL round (CR-02 / SEC-T2-07)
    rc_f1, rf_t3_sec = h.review("task-one", gen, {
        "receipt_id": "h-full-t3-sec",
        "role": "security",
        "scope": "FULL",
        "session_mode": "FRESH",
        "verdict": "APPROVE",
        "client": "antigravity",
        "reviewer_id": "sec-2",
        "candidate_tree": t3,
        "findings": [_finding("SEC-X1", "RESOLVED")],
    })
    assert rc_f1 == 0
    gen = rf_t3_sec["generation"]
    rc_f2, rf_t3_cr = h.review("task-one", gen, {
        "receipt_id": "h-full-t3-cr",
        "role": "contract_review",
        "scope": "FULL",
        "session_mode": "FRESH",
        "verdict": "APPROVE",
        "client": "antigravity",
        "reviewer_id": "cr-2",
        "candidate_tree": t3,
    })
    assert rc_f2 == 0 and rf_t3_cr["task_incremental_streak"] == 0
    st_t3 = json.loads((h.state_dir() / "review-state.json").read_text())
    assert st_t3["rounds"][-1]["scope"] == "FULL" and st_t3["rounds"][-1]["candidate_tree"] == t3
    gen = rf_t3_cr["generation"]

    # Also test 3rd incremental refusal directly after two consecutive incremental rounds on distinct trees
    _stage_change(h.repo, h.git_env, "app.txt", b"h3b\n")
    rc, cap3b = h.capture("task-one", gen)
    t3b, gen = cap3b["candidate_tree"], cap3b["generation"]
    rc_i1, ri1 = h.review("task-one", gen, {
        "receipt_id": "h-i1-after-reset", "role": "security", "scope": "INCREMENTAL",
        "session_mode": "RESUME", "verdict": "VERIFIED", "client": "antigravity",
        "reviewer_id": "sec-2", "candidate_tree": t3b,
    })
    assert rc_i1 == 0 and ri1["task_incremental_streak"] == 1
    gen = ri1["generation"]
    _stage_change(h.repo, h.git_env, "app.txt", b"h3c\n")
    rc, cap3c = h.capture("task-one", gen)
    t3c, gen = cap3c["candidate_tree"], cap3c["generation"]
    rc_i2, ri2 = h.review("task-one", gen, {
        "receipt_id": "h-i2-after-reset", "role": "security", "scope": "INCREMENTAL",
        "session_mode": "RESUME", "verdict": "VERIFIED", "client": "antigravity",
        "reviewer_id": "sec-2", "candidate_tree": t3c,
    })
    assert rc_i2 == 0 and ri2["task_incremental_streak"] == 2
    gen = ri2["generation"]

    # Continue with t4: 3rd incremental MUST fail, receipt-id with colon rejected cleanly (OBS-02)
    _stage_change(h.repo, h.git_env, "app.txt", b"h4\n")
    rc, cap4 = h.capture("task-one", gen)
    t4, gen = cap4["candidate_tree"], cap4["generation"]
    rc_3rd, _ = h.review("task-one", gen, {
        "receipt_id": "h-inc3-bad", "role": "security", "scope": "INCREMENTAL",
        "session_mode": "RESUME", "verdict": "VERIFIED", "client": "antigravity",
        "reviewer_id": "sec-2", "candidate_tree": t4,
    })
    assert rc_3rd == 1
    rc_colon, _ = h.review("task-one", gen, {
        "receipt_id": "bad:colon",
        "role": "security",
        "scope": "FULL",
        "session_mode": "FRESH",
        "verdict": "APPROVE",
        "client": "antigravity",
        "reviewer_id": "sec-3",
        "candidate_tree": t4,
    })
    assert rc_colon == 1

    # Fresh FULL pair on t4 accepts
    rc, rf1 = h.review("task-one", gen, {
        "receipt_id": "h-full2-sec",
        "role": "security",
        "scope": "FULL",
        "session_mode": "FRESH",
        "verdict": "APPROVE",
        "client": "antigravity",
        "reviewer_id": "sec-3",
        "candidate_tree": t4,
    })
    assert rc == 0
    gen = rf1["generation"]
    rc, rf2 = h.review("task-one", gen, {
        "receipt_id": "h-full2-cr",
        "role": "contract_review",
        "scope": "FULL",
        "session_mode": "FRESH",
        "verdict": "APPROVE",
        "client": "antigravity",
        "reviewer_id": "cr-3",
        "candidate_tree": t4,
    })
    assert rc == 0 and rf2["task_incremental_streak"] == 0
    rc_v, vp = _run_cli(h.env, "verify", "--task", "task-one")
    assert rc_v == 0 and vp["accepted"] is True


def _check_a10_handoff(tmp: Path) -> None:
    """A10: Antigravity -> Codex -> Antigravity handoff, stale writer and generation blocked."""
    h = Harness(tmp / "handoff")
    rc, _ = h.init(risk="HIGH", client="antigravity", writer="ag-1")
    assert rc == 0
    _stage_change(h.repo, h.git_env, "app.txt", b"x1\n")
    rc, cap = h.capture("task-one", 1, client="antigravity", writer="ag-1")
    assert rc == 0
    gen = cap["generation"]

    # Release by Antigravity
    rc, rel = _run_cli(
        h.env, "handoff", "--task", "task-one", "--phase", "release",
        "--client", "antigravity", "--writer", "ag-1", "--to-client", "codex",
        "--expected-generation", str(gen),
    )
    assert rc == 0
    gen = rel["generation"]

    # Old writer cannot write while pending handoff
    rc_old, _ = h.capture("task-one", gen, client="antigravity", writer="ag-1")
    assert rc_old == 1

    # Claim by wrong client rejected
    rc_wc, _ = _run_cli(
        h.env, "handoff", "--task", "task-one", "--phase", "claim",
        "--client", "antigravity", "--writer", "ag-2",
        "--expected-generation", str(gen),
    )
    assert rc_wc == 1

    # Claim by Codex succeeds, risk & counters preserved
    rc, clm = _run_cli(
        h.env, "handoff", "--task", "task-one", "--phase", "claim",
        "--client", "codex", "--writer", "cx-1",
        "--expected-generation", str(gen),
    )
    assert rc == 0 and clm["highest_risk"] == "HIGH"
    gen = clm["generation"]

    # Stale generation rejected
    rc_st, _ = _run_cli(
        h.env, "handoff", "--task", "task-one", "--phase", "release",
        "--client", "codex", "--writer", "cx-1", "--to-client", "antigravity",
        "--expected-generation", str(gen - 1),
    )
    assert rc_st == 1

    # Back to Antigravity
    rc, rel2 = _run_cli(
        h.env, "handoff", "--task", "task-one", "--phase", "release",
        "--client", "codex", "--writer", "cx-1", "--to-client", "antigravity",
        "--expected-generation", str(gen),
    )
    assert rc == 0
    rc, clm2 = _run_cli(
        h.env, "handoff", "--task", "task-one", "--phase", "claim",
        "--client", "antigravity", "--writer", "ag-2",
        "--expected-generation", str(rel2["generation"]),
    )
    assert rc == 0 and clm2["writer"]["id"] == "ag-2"
    # Historical writer ag-1 cannot review after handoff (SEC-T2-02 / NB-05)
    rc_hw, _ = h.review("task-one", clm2["generation"], {
        "receipt_id": "hist-writer",
        "role": "security",
        "scope": "FULL",
        "session_mode": "FRESH",
        "verdict": "APPROVE",
        "client": "antigravity",
        "reviewer_id": "ag-1",
        "candidate_tree": cap["candidate_tree"],
    }, client="antigravity", writer="ag-2")
    assert rc_hw == 1


def _check_a11_a12_diff_and_drift(tmp: Path) -> None:
    """A11-A12: Spaces, renames, deletions, mode changes, binary, unstaged/untracked/incomplete index."""
    h = Harness(tmp / "diff")
    rc, _ = h.init(risk="HIGH")
    assert rc == 0
    _stage_change(h.repo, h.git_env, "dir with spaces/file one.txt", b"hello\n")
    _stage_change(h.repo, h.git_env, "run.sh", b"#!/bin/sh\necho 1\n", mode=0o755)
    _stage_change(h.repo, h.git_env, "blob.bin", b"\x00\x01\x02\xffbinary")
    rc, cap1 = h.capture("task-one", 1)
    assert rc == 0
    t1, gen = cap1["candidate_tree"], cap1["generation"]

    # Diff with missing role baseline distinguishes missing baseline from empty diff
    rc_d, d1 = _run_cli(h.env, "diff", "--task", "task-one", "--role", "security", "--detail")
    assert rc_d == 0 and d1["role_full_to_candidate"]["baseline_present"] is False
    assert d1["base_to_candidate"]["changed_paths"] == 3
    by_path = {e["path"]: e for e in d1["base_to_candidate"]["paths"]}
    assert "dir with spaces/file one.txt" in by_path
    assert by_path["blob.bin"]["binary"] is True

    # Review security FULL at t1, then rename + mode change + deletion
    rc, rv = h.review("task-one", gen, {
        "receipt_id": "d-sec-1",
        "role": "security",
        "scope": "FULL",
        "session_mode": "FRESH",
        "verdict": "APPROVE",
        "client": "antigravity",
        "reviewer_id": "sec-1",
        "candidate_tree": t1,
    })
    assert rc == 0
    gen = rv["generation"]
    _git(h.repo, h.git_env, "mv", "dir with spaces/file one.txt", "dir with spaces/file two.txt")
    (h.repo / "run.sh").chmod(0o644)
    _git(h.repo, h.git_env, "add", "--", "run.sh")
    _git(h.repo, h.git_env, "rm", "-f", "--quiet", "blob.bin")
    rc, cap2 = h.capture("task-one", gen)
    assert rc == 0
    gen = cap2["generation"]

    rc_d2, d2 = _run_cli(h.env, "diff", "--task", "task-one", "--role", "security", "--detail")
    assert rc_d2 == 0 and d2["role_latest_to_candidate"]["baseline_present"] is True
    statuses = {e["path"]: e for e in d2["role_latest_to_candidate"]["paths"]}
    assert statuses["dir with spaces/file two.txt"]["status"].startswith("R")
    assert statuses["run.sh"]["mode_changed"] is True
    assert statuses["blob.bin"]["status"] == "D"
    # contract_review was skipped -> retains missing baseline
    rc_dc, dc = _run_cli(h.env, "diff", "--task", "task-one", "--role", "contract_review")
    assert rc_dc == 0 and dc["role_full_to_candidate"]["baseline_present"] is False

    # A12: unstaged byte change rejected
    (h.repo / "app.txt").write_text("unstaged mutation\n")
    rc_us, _ = h.capture("task-one", gen, attach_report=False)
    assert rc_us == 1
    (h.repo / "app.txt").write_text("base\n")

    # Untracked file rejected
    untracked = h.repo / "stray.txt"
    untracked.write_text("untracked\n")
    rc_ut, _ = h.capture("task-one", gen, attach_report=False)
    assert rc_ut == 1
    untracked.unlink()


def _check_a13_evidence_integrity(tmp: Path) -> None:
    """A13: Coverage-only block stays distinct from fail/incomplete; tampered report rejected."""
    h = Harness(tmp / "ev", with_gap=True)
    rc, _ = h.init(risk="MEDIUM")
    assert rc == 0
    _stage_change(h.repo, h.git_env, "app.txt", b"cov1\n")
    rc, cap = h.capture("task-one", 1, mode="pass")
    assert rc == 0
    assert cap["evidence"]["regression_verdict"] == "PASS"
    assert cap["evidence"]["release_readiness"] == "BLOCKED"
    assert cap["evidence"]["reason"] == "coverage"
    t1, gen = cap["candidate_tree"], cap["generation"]

    # Review APPROVE succeeds on verified PASS with documented coverage gap, keeping gap visible
    rc, rv = h.review("task-one", gen, {
        "receipt_id": "cov-1",
        "role": "contract_review",
        "scope": "FULL",
        "session_mode": "FRESH",
        "verdict": "APPROVE",
        "client": "antigravity",
        "reviewer_id": "rev-1",
        "candidate_tree": t1,
    })
    assert rc == 0
    rc_v, vp = _run_cli(h.env, "verify", "--task", "task-one")
    assert rc_v == 0 and vp["regression_verdict"] == "PASS" and vp["release_readiness"] == "BLOCKED" and vp["coverage_only_block"] is True

    # Tamper stored report -> verify returns integrity_error exit 1 (CR-04)!
    rep_rel = cap["evidence"]["report_rel"]
    rep_file = h.state_dir() / rep_rel
    rep_file.write_text(rep_file.read_text() + " ")
    rc_vt, vpt = _run_cli(h.env, "verify", "--task", "task-one")
    assert rc_vt == 1 and vpt["accepted"] is False and vpt["review_status"] == "integrity_error"

    # SEC-T2-F01: Forging review-state.json receipt metadata while leaving evidence/receipt-*.json untouched MUST fail exit 1!
    h_forg = Harness(tmp / "forgery")
    assert h_forg.init(risk="MEDIUM")[0] == 0
    _stage_change(h_forg.repo, h_forg.git_env, "app.txt", b"fg1\n")
    rc_fg, cap_fg = h_forg.capture("task-one", 1)
    assert rc_fg == 0
    rc_fgr, _ = h_forg.review("task-one", cap_fg["generation"], {
        "receipt_id": "fg-cr-1",
        "role": "contract_review",
        "scope": "FULL",
        "session_mode": "FRESH",
        "verdict": "CHANGES_REQUIRED",
        "client": "antigravity",
        "reviewer_id": "rev-1",
        "candidate_tree": cap_fg["candidate_tree"],
        "findings": [_finding("FG-1", "NEW")],
    })
    assert rc_fgr == 0
    st_path_fg = h_forg.state_dir() / "review-state.json"
    st_fg = json.loads(st_path_fg.read_text())
    st_fg["receipts"][0]["verdict"] = "APPROVE"
    st_fg["receipts"][0]["verdict_eligible"] = True
    st_fg["receipts"][0]["open_findings"] = []
    st_fg["roles"]["contract_review"]["last_verdict"] = "APPROVE"
    st_fg["findings"] = {}
    _write_private_json(st_path_fg, st_fg)
    rc_fv, out_fv = _run_cli(h_forg.env, "verify", "--task", "task-one")
    assert rc_fv == 1 and out_fv["accepted"] is False and out_fv["review_status"] == "integrity_error"

    # Non-boolean record_blocked_evidence string rejected (OBS-01 / NB-03)
    rc_nb, _ = h.capture("task-one", rv["generation"], mode="fail", extra={"record_blocked_evidence": "false"})
    assert rc_nb == 1

    # Failed report cannot be approved
    _stage_change(h.repo, h.git_env, "app.txt", b"fail1\n")
    rc_f, cap_f = h.capture("task-one", rv["generation"], mode="fail", extra={"record_blocked_evidence": False})
    assert rc_f == 0 and cap_f["evidence"]["regression_verdict"] == "FAIL"
    rc_bad, _ = h.review("task-one", cap_f["generation"], {
        "receipt_id": "fail-app",
        "role": "contract_review",
        "scope": "INCREMENTAL",
        "session_mode": "RESUME",
        "verdict": "APPROVE",
        "client": "antigravity",
        "reviewer_id": "rev-1",
        "candidate_tree": cap_f["candidate_tree"],
    })
    assert rc_bad == 1

    # Incomplete report (exit 2, not coverage) cannot be approved
    _stage_change(h.repo, h.git_env, "app.txt", b"inc1\n")
    rc_i, cap_i = h.capture("task-one", cap_f["generation"], mode="incomplete")
    assert rc_i == 0 and cap_i["evidence"]["regression_verdict"] == "BLOCKED"
    rc_ibad, _ = h.review("task-one", cap_i["generation"], {
        "receipt_id": "inc-app",
        "role": "contract_review",
        "scope": "INCREMENTAL",
        "session_mode": "RESUME",
        "verdict": "APPROVE",
        "client": "antigravity",
        "reviewer_id": "rev-1",
        "candidate_tree": cap_i["candidate_tree"],
    })
    assert rc_ibad == 1


def _check_a14_publication_equivalence(tmp: Path) -> None:
    """A14: Synthetic single-parent exact-tree commit retains receipts; wrong parent/tree/merge rejected."""
    h = Harness(tmp / "pub")
    rc, _ = h.init(risk="MEDIUM")
    assert rc == 0
    _stage_change(h.repo, h.git_env, "app.txt", b"pub1\n")
    rc, cap = h.capture("task-one", 1)
    assert rc == 0
    t1, gen = cap["candidate_tree"], cap["generation"]
    rc, _ = h.review("task-one", gen, {
        "receipt_id": "p-cr-1",
        "role": "contract_review",
        "scope": "FULL",
        "session_mode": "FRESH",
        "verdict": "APPROVE",
        "client": "antigravity",
        "reviewer_id": "rev-1",
        "candidate_tree": t1,
    })
    assert rc == 0

    # Create synthetic single-parent commit with exact reviewed tree and expected base parent
    pub_good = _git(h.repo, h.git_env, "commit-tree", t1, "-p", h.base_commit, "-m", "exact reviewed").stdout.decode().strip()
    rc_ok, out_ok = _run_cli(
        h.env, "verify", "--task", "task-one",
        "--published-commit", pub_good,
        "--plugin-readback-verified", "--metadata-impact-none", "--scope-unchanged", "--branch-verified",
    )
    assert rc_ok == 0 and out_ok["publication_equivalent"] is True and out_ok["review_receipts_retained"] is True
    assert out_ok["new_head_local_regression_required"] is True and out_ok["new_head_ci_required"] is True
    assert out_ok["report_relabeled"] is False

    # Missing attestation -> rejected
    rc_ma, _ = _run_cli(h.env, "verify", "--task", "task-one", "--published-commit", pub_good)
    assert rc_ma == 2

    # Extra parent (merge commit) -> rejected
    other = _git(h.repo, h.git_env, "commit-tree", h.base_tree, "-p", h.base_commit, "-m", "other").stdout.decode().strip()
    merge_c = _git(h.repo, h.git_env, "commit-tree", t1, "-p", h.base_commit, "-p", other, "-m", "merge").stdout.decode().strip()
    rc_mg, out_mg = _run_cli(
        h.env, "verify", "--task", "task-one",
        "--published-commit", merge_c,
        "--plugin-readback-verified", "--metadata-impact-none", "--scope-unchanged", "--branch-verified",
    )
    assert rc_mg == 2 and out_mg["publication_equivalent"] is False

    # Wrong parent -> rejected
    wrong_p = _git(h.repo, h.git_env, "commit-tree", t1, "-p", other, "-m", "wrong parent").stdout.decode().strip()
    rc_wp, _ = _run_cli(
        h.env, "verify", "--task", "task-one",
        "--published-commit", wrong_p,
        "--plugin-readback-verified", "--metadata-impact-none", "--scope-unchanged", "--branch-verified",
    )
    assert rc_wp == 2

    # Altered tree -> rejected
    wrong_t = _git(h.repo, h.git_env, "commit-tree", h.base_tree, "-p", h.base_commit, "-m", "wrong tree").stdout.decode().strip()
    rc_wt, _ = _run_cli(
        h.env, "verify", "--task", "task-one",
        "--published-commit", wrong_t,
        "--plugin-readback-verified", "--metadata-impact-none", "--scope-unchanged", "--branch-verified",
    )
    assert rc_wt == 2


def _check_a15_a16_drift_and_close(tmp: Path) -> None:
    """A15-A16: Missing/mismatched ref, interrupted tmp save, competing lock, narrow close preserving unrelated refs."""
    h = Harness(tmp / "drift")
    rc, _ = h.init(risk="MEDIUM")
    assert rc == 0
    _stage_change(h.repo, h.git_env, "app.txt", b"cl1\n")
    rc, cap = h.capture("task-one", 1)
    assert rc == 0
    t1, gen = cap["candidate_tree"], cap["generation"]
    rc, rv = h.review("task-one", gen, {
        "receipt_id": "cl-1",
        "role": "contract_review",
        "scope": "FULL",
        "session_mode": "FRESH",
        "verdict": "APPROVE",
        "client": "antigravity",
        "reviewer_id": "rev-1",
        "candidate_tree": t1,
    })
    assert rc == 0
    gen = rv["generation"]

    # Add unrelated task ref & backup ref
    other_ref = "refs/revolution-drive/reviews/other-task/contract_review/full"
    backup_ref = "refs/revolution-drive/backups/preserve-me"
    _git(h.repo, h.git_env, "update-ref", other_ref, h.base_tree)
    _git(h.repo, h.git_env, "update-ref", backup_ref, h.base_commit)

    # A15: interrupted temp file detected
    tmp_left = h.state_dir() / ".review-state.json.deadbeef.tmp"
    fd = os.open(str(tmp_left), os.O_WRONLY | os.O_CREAT, 0o600)
    os.write(fd, b"{")
    os.close(fd)
    _, st_tmp = _run_cli(h.env, "status", "--task", "task-one")
    assert st_tmp["interrupted_saves"] == [tmp_left.name]
    tmp_left.unlink()

    # A15: ref mismatch blocks verify with exit 1 drift_blocked (CR-04) and blocks close
    owned_latest = "refs/revolution-drive/reviews/task-one/contract_review/latest"
    _git(h.repo, h.git_env, "update-ref", owned_latest, h.base_tree)
    rc_dm, v_dm = _run_cli(h.env, "verify", "--task", "task-one")
    assert rc_dm == 1 and v_dm["review_status"] == "drift_blocked"
    rc_cdm, _ = _run_cli(
        h.env, "close", "--task", "task-one", "--confirm-completed",
        "--client", "antigravity", "--writer", "writer-1", "--expected-generation", str(gen),
    )
    assert rc_cdm == 1
    # Restore ref
    _git(h.repo, h.git_env, "update-ref", owned_latest, t1)

    # A15: competing lock blocks writer
    import fcntl
    lock_path = h.state_dir() / ".review-state.lock"
    with lock_path.open("r+b") as lf:
        fcntl.flock(lf.fileno(), fcntl.LOCK_EX | fcntl.LOCK_NB)
        rc_lk, _ = _run_cli(
            h.env, "close", "--task", "task-one", "--confirm-completed",
            "--client", "antigravity", "--writer", "writer-1", "--expected-generation", str(gen),
        )
        assert rc_lk == 1
        fcntl.flock(lf.fileno(), fcntl.LOCK_UN)

    # A16: close succeeds narrowly, preserves evidence & unrelated/backup refs, safe retry
    rc_cl, out_cl = _run_cli(
        h.env, "close", "--task", "task-one", "--confirm-completed",
        "--client", "antigravity", "--writer", "writer-1", "--expected-generation", str(gen),
    )
    assert rc_cl == 0 and out_cl["evidence_preserved"] is True and len(out_cl["removed_refs"]) == 2
    assert _git(h.repo, h.git_env, "rev-parse", "--verify", other_ref).stdout.decode().strip() == h.base_tree
    assert _git(h.repo, h.git_env, "rev-parse", "--verify", backup_ref).stdout.decode().strip() == h.base_commit
    assert _git(h.repo, h.git_env, "for-each-ref", "refs/revolution-drive/reviews/task-one/").stdout == b""

    # Repeated close is safe and idempotent
    rc_cl2, out_cl2 = _run_cli(
        h.env, "close", "--task", "task-one", "--confirm-completed",
        "--client", "antigravity", "--writer", "writer-1", "--expected-generation", str(gen),
    )
    assert rc_cl2 == 0 and out_cl2["already_closed"] is True

    # Symlink redirection INSIDE tasks/ rejected via O_NOFOLLOW (NB-01)
    evil = h.state_home / "revolution-drive-dev" / "tasks" / "evil-link"
    evil.symlink_to(h.state_dir())
    rc_sym, sym_out = _run_cli(h.env, "status", "--task", "evil-link")
    assert rc_sym == 1 and "symlink" in sym_out.get("error", "").lower()

    # Close refused during pending handoff (NB-07)
    h2 = Harness(tmp / "cl-ho")
    assert h2.init()[0] == 0
    rc_rl, rl = _run_cli(
        h2.env, "handoff", "--task", "task-one", "--phase", "release",
        "--client", "antigravity", "--writer", "writer-1", "--to-client", "codex",
        "--expected-generation", "1",
    )
    assert rc_rl == 0
    rc_ch, _ = _run_cli(
        h2.env, "close", "--task", "task-one", "--confirm-completed",
        "--client", "antigravity", "--writer", "writer-1", "--expected-generation", str(rl["generation"]),
    )
    assert rc_ch == 1


def _check_a17_escalation_and_sha1(tmp: Path) -> None:
    """A17: MEDIUM -> HIGH escalation persists, downgrade refused, old approvals invalidated; SHA-1 also works."""
    h = Harness(tmp / "esc", object_format="sha1")
    rc, _ = h.init(risk="MEDIUM")
    assert rc == 0
    _stage_change(h.repo, h.git_env, "app.txt", b"e1\n")
    rc, cap = h.capture("task-one", 1)
    assert rc == 0
    t1, gen = cap["candidate_tree"], cap["generation"]
    rc, rv = h.review("task-one", gen, {
        "receipt_id": "e-m1",
        "role": "contract_review",
        "scope": "FULL",
        "session_mode": "FRESH",
        "verdict": "APPROVE",
        "client": "antigravity",
        "reviewer_id": "rev-1",
        "candidate_tree": t1,
    })
    assert rc == 0
    gen = rv["generation"]

    # Escalate MEDIUM -> HIGH on same candidate: next_review requires BOTH roles fresh FULL (CR-01 / SEC-T2-01)
    rc, cap_hi = h.capture("task-one", gen, extra={"risk": "HIGH", "risk_reason": "critical path exposed"})
    assert rc == 0 and cap_hi["risk_escalated"] is True and cap_hi["highest_risk"] == "HIGH"
    assert cap_hi["next_review"]["scope"] == "FULL"
    assert set(cap_hi["next_review"]["roles"]) == {"security", "contract_review"}
    gen = cap_hi["generation"]
    rc_v, vp = _run_cli(h.env, "verify", "--task", "task-one")
    assert rc_v == 2 and vp["accepted"] is False
    # Attempted INCREMENTAL by contract_review after escalation MUST fail
    rc_ei, _ = h.review("task-one", gen, {
        "receipt_id": "e-hi-incr",
        "role": "contract_review",
        "scope": "INCREMENTAL",
        "session_mode": "RESUME",
        "verdict": "VERIFIED",
        "client": "antigravity",
        "reviewer_id": "rev-1",
        "candidate_tree": t1,
    })
    assert rc_ei == 1

    # Downgrade HIGH -> MEDIUM refused
    rc_dn, _ = h.capture("task-one", gen, extra={"risk": "MEDIUM"})
    assert rc_dn == 1

    # Policy change invalidates approvals AND blocks incremental review (CR-01 / SEC-T2-01)
    rc_pc, cap_p = h.capture("task-one", gen, extra={"policy_id": "pol-2"})
    assert rc_pc == 0 and cap_p["policy_changed"] is True
    assert cap_p["next_review"]["scope"] == "FULL"
    rc_pi, _ = h.review("task-one", cap_p["generation"], {
        "receipt_id": "e-pol-incr",
        "role": "contract_review",
        "scope": "INCREMENTAL",
        "session_mode": "RESUME",
        "verdict": "VERIFIED",
        "client": "antigravity",
        "reviewer_id": "rev-1",
        "candidate_tree": t1,
    })
    assert rc_pi == 1

    # verify --published-commit when candidate is None returns clean JSON (SEC-T2-05)
    h_nc = Harness(tmp / "nocand")
    assert h_nc.init()[0] == 0
    rc_nc, out_nc = _run_cli(h_nc.env, "verify", "--task", "task-one", "--published-commit", h_nc.base_commit)
    assert rc_nc == 2 and out_nc["publication_equivalent"] is False


def _check_a18_inputs_docs_sentinel(tmp: Path) -> None:
    """A18: Confirm inputs.docs() invokes review_state_tests.run_checks() and propagates errors without recursion."""
    marker = tmp / "sentinel-called"
    fake_mod = types.ModuleType("review_state_tests")

    def _sentinel_fail():
        marker.write_text("called")
        raise RuntimeError("sentinel-dc01-failure")

    fake_mod.run_checks = _sentinel_fail  # type: ignore[attr-defined]
    src_inputs = (SCRIPTS_DIR / "inputs.py").read_text()
    spec = importlib.util.spec_from_loader("isolated_inputs_probe", loader=None)
    assert spec is not None
    mod = importlib.util.module_from_spec(spec)
    old_mod = sys.modules.get("review_state_tests")
    sys.modules["review_state_tests"] = fake_mod
    try:
        with _temp_cwd(SCRIPTS_DIR.parent):
            exec(compile(src_inputs, "scripts/inputs.py", "exec"), mod.__dict__)
            try:
                mod.docs()
            except RuntimeError as exc:
                assert str(exc) == "sentinel-dc01-failure"
                assert marker.read_text() == "called"
            else:
                raise AssertionError("A18: sentinel failure was swallowed by inputs.docs()")
    finally:
        if old_mod is not None:
            sys.modules["review_state_tests"] = old_mod
        else:
            sys.modules.pop("review_state_tests", None)


def _write_config_file(path: Path, text: str) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(text, encoding="utf-8")


def _check_config_and_env_safety(tmp: Path) -> None:
    """Hardening checks: forbidden GIT_* env, unsafe config, and native --type=bool P1 table tests."""
    h = Harness(tmp / "hard")
    rc, _ = h.init()
    assert rc == 0
    for bad_key, bad_val in (("GIT_DIR", str(h.repo / ".git")), ("GIT_REPLACE_REF_BASE", "refs/evil")):
        bad_env = dict(h.env, **{bad_key: bad_val})
        rc_e, _ = _run_cli(bad_env, "status", "--task", "task-one")
        assert rc_e == 1
    hard_cfg = h.repo / ".git" / "config"
    hard_orig = hard_cfg.read_text(encoding="utf-8")
    _git(h.repo, h.git_env, "config", "--local", "include.path", "false")
    rc_ip, _ = _run_cli(h.env, "status", "--task", "task-one")
    assert rc_ip == 1
    _write_config_file(hard_cfg, hard_orig)
    # Explicit empty include.path rejected too
    _git(h.repo, h.git_env, "config", "--local", "include.path", "")
    rc_ipe, _ = _run_cli(h.env, "status", "--task", "task-one")
    assert rc_ipe == 1
    _write_config_file(hard_cfg, hard_orig)
    # Bare core.sparsecheckout key without value rejected in direct raw-entry helper
    try:
        rs._check_config_entries(b"core.sparsecheckout\x00")
    except rs.ReviewError:
        pass
    else:
        raise AssertionError("bare core.sparsecheckout accepted")
    _git(h.repo, h.git_env, "config", "--local", "filter.evil.clean", "/bin/true")
    rc_f, _ = h.capture("task-one", 1, attach_report=False)
    assert rc_f == 1

    # Table-driven P1 tests comparing directly against native Git --type=bool --no-includes
    bool_cases: list[tuple[str, str]] = [
        ("true", "true"),
        ("yes", "yes"),
        ("on", "on"),
        ("1", "1"),
        ("2", "2"),
        ("-1", "-1"),
        ("false", "false"),
        ("no", "no"),
        ("off", "off"),
        ("0", "0"),
        ("TrUe", "TrUe"),
        ("YeS", "YeS"),
        ("On", "On"),
        ("FaLsE", "FaLsE"),
        ("No", "No"),
        ("OfF", "OfF"),
        ("explicit-empty", ""),
        ("bare", "__BARE__"),
        ("absent", "__ABSENT__"),
        ("invalid", "maybe"),
        ("quoted-ws", '"  "'),
    ]

    # 1. Main repository --local core.sparseCheckout table
    base_h = Harness(tmp / "p1-main")
    cfg_path = base_h.repo / ".git" / "config"
    orig_cfg = cfg_path.read_text(encoding="utf-8")
    for label, raw_val in bool_cases:
        if raw_val == "__ABSENT__":
            _write_config_file(cfg_path, orig_cfg)
            expected_err = False
        elif raw_val == "__BARE__":
            _write_config_file(cfg_path, orig_cfg + "\n[core]\n\tsparseCheckout\n")
            expected_err = True
        else:
            _write_config_file(cfg_path, orig_cfg + f"\n[core]\n\tsparseCheckout = {raw_val}\n")
            gproc = _git(base_h.repo, base_h.git_env, "config", "--no-includes", "--local", "--type=bool", "--get", "core.sparseCheckout", check=False)
            if gproc.returncode == 0:
                expected_err = gproc.stdout.strip() == b"true"
            elif gproc.returncode == 1 and gproc.stderr == b"":
                expected_err = False
            else:
                expected_err = True
        try:
            rs.check_local_git_config(base_h.repo)
            got_err = False
        except rs.ReviewError:
            got_err = True
        assert got_err == expected_err, f"P1 main core.sparseCheckout={label}: expected_err={expected_err}, got_err={got_err}"
    _write_config_file(cfg_path, orig_cfg)

    # Duplicate invalid-before-false must fail closed (never ignore exit 128)
    _write_config_file(cfg_path, orig_cfg + "\n[core]\n\tsparseCheckout = maybe\n\tsparseCheckout = false\n")
    try:
        rs.check_local_git_config(base_h.repo)
    except rs.ReviewError:
        pass
    else:
        raise AssertionError("P1 invalid-before-false accepted")
    _write_config_file(cfg_path, orig_cfg)

    # 2. Linked worktree table for extensions.worktreeConfig + config.worktree
    wt_root = tmp / "p1-linked"
    lh = Harness(wt_root)
    wt_dir = wt_root / "wt"
    _git(lh.repo, lh.git_env, "worktree", "add", "-q", "-b", "wt/p1", str(wt_dir))
    shared_cfg = lh.repo / ".git" / "config"
    shared_orig = shared_cfg.read_text(encoding="utf-8")
    wt_git_dir = Path(_git(wt_dir, lh.git_env, "rev-parse", "--absolute-git-dir").stdout.decode().strip())
    wt_cfg = wt_git_dir / "config.worktree"
    # Ensure core.repositoryFormatVersion = 1 for extensions.worktreeConfig
    if "repositoryformatversion" not in shared_orig.lower():
        shared_orig = shared_orig + "\n[core]\n\trepositoryformatversion = 1\n"

    # extensions.worktreeConfig matrix with config.worktree enabling sparseCheckout = true
    for label, raw_val in bool_cases:
        if wt_cfg.exists() or wt_cfg.is_symlink():
            wt_cfg.unlink()
        _write_config_file(wt_cfg, "[core]\n\tsparseCheckout = true\n")
        if raw_val == "__ABSENT__":
            _write_config_file(shared_cfg, shared_orig)
            expected_err = False
        elif raw_val == "__BARE__":
            _write_config_file(shared_cfg, shared_orig + "\n[extensions]\n\tworktreeConfig\n")
            expected_err = True
        else:
            _write_config_file(shared_cfg, shared_orig + f"\n[extensions]\n\tworktreeConfig = {raw_val}\n")
            gproc = _git(wt_dir, lh.git_env, "config", "--no-includes", "--local", "--type=bool", "--get", "extensions.worktreeConfig", check=False)
            if gproc.returncode == 0:
                expected_err = gproc.stdout.strip() == b"true"
            elif gproc.returncode == 1 and gproc.stderr == b"":
                expected_err = False
            else:
                expected_err = True
        try:
            rs.check_local_git_config(wt_dir)
            got_err = False
        except rs.ReviewError:
            got_err = True
        assert got_err == expected_err, f"P1 linked extensions.worktreeConfig={label}: expected_err={expected_err}, got_err={got_err}"

    # With extensions.worktreeConfig = on, test config.worktree absent, sparse values, symlink, directory, malformed, include
    _write_config_file(shared_cfg, shared_orig + "\n[extensions]\n\tworktreeConfig = on\n")
    if wt_cfg.exists() or wt_cfg.is_symlink():
        wt_cfg.unlink()
    rs.check_local_git_config(wt_dir)  # absent config.worktree must pass (no exit-128 error)

    for wt_label, wt_val, expect_err in (
        ("true", "true", True),
        ("on", "on", True),
        ("yes", "yes", True),
        ("1", "1", True),
        ("2", "2", True),
        ("-1", "-1", True),
        ("false", "false", False),
        ("off", "off", False),
        ("no", "no", False),
        ("0", "0", False),
        ("empty", "", False),
        ("bare", "__BARE__", True),
        ("invalid", "maybe", True),
    ):
        body = "[core]\n\tsparseCheckout\n" if wt_val == "__BARE__" else f"[core]\n\tsparseCheckout = {wt_val}\n"
        _write_config_file(wt_cfg, body)
        try:
            rs.check_local_git_config(wt_dir)
            got_err = False
        except rs.ReviewError:
            got_err = True
        assert got_err == expect_err, f"P1 config.worktree sparse={wt_label}: expected_err={expect_err}, got_err={got_err}"

    # Malformed config.worktree, symlink, directory, and include.path pointing to sparse=true file
    inc_file = wt_root / "inc-sparse.cfg"
    _write_config_file(inc_file, "[core]\n\tsparseCheckout = true\n")
    for bad_body in ("[broken\n", f"[include]\n\tpath = {inc_file}\n", "[filter \"e\"]\n\tclean = /bin/true\n"):
        _write_config_file(wt_cfg, bad_body)
        try:
            rs.check_local_git_config(wt_dir)
        except rs.ReviewError:
            pass
        else:
            raise AssertionError(f"P1 bad config.worktree accepted: {bad_body!r}")
    wt_cfg.unlink()
    wt_cfg.symlink_to(inc_file)
    try:
        rs.check_local_git_config(wt_dir)
    except rs.ReviewError:
        pass
    else:
        raise AssertionError("P1 symlink config.worktree accepted")
    wt_cfg.unlink()
    wt_cfg.mkdir()
    try:
        rs.check_local_git_config(wt_dir)
    except rs.ReviewError:
        pass
    else:
        raise AssertionError("P1 directory config.worktree accepted")
    wt_cfg.rmdir()

    # 3. Zero-mutation refusal on init and checkpoint in linked worktree with worktreeConfig=on + sparseCheckout=true
    _write_config_file(wt_cfg, "[core]\n\tsparseCheckout = true\n")
    rc_init_sp, _ = _run_cli(
        lh.env, "init", "--task=wt-refuse", "--repo", str(wt_dir),
        "--repository", "kasiol67/revolution-drive", "--scope", "p1",
        "--policy-id", "pol-1", "--risk", "MEDIUM", "--risk-reason", "p1",
        "--client", "antigravity", "--writer", "w1",
    )
    assert rc_init_sp == 1
    assert not lh.state_dir("wt-refuse").exists()
    assert _git(wt_dir, lh.git_env, "for-each-ref", "refs/revolution-drive/reviews/").stdout == b""

    # Init cleanly with sparseCheckout=off, then turn sparseCheckout=on and verify checkpoint refuses with zero state/ref change
    _write_config_file(wt_cfg, "[core]\n\tsparseCheckout = off\n")
    rc_init_ok, _ = _run_cli(
        lh.env, "init", "--task=wt-clean", "--repo", str(wt_dir),
        "--repository", "kasiol67/revolution-drive", "--scope", "p1",
        "--policy-id", "pol-1", "--risk", "MEDIUM", "--risk-reason", "p1",
        "--client", "antigravity", "--writer", "w1",
    )
    assert rc_init_ok == 0
    st_file = lh.state_dir("wt-clean") / "review-state.json"
    before_bytes = st_file.read_bytes()
    before_refs = _git(wt_dir, lh.git_env, "for-each-ref", "refs/revolution-drive/reviews/").stdout
    _write_config_file(wt_cfg, "[core]\n\tsparseCheckout = on\n")
    rc_cp_sp, _ = _run_cli(
        lh.env, "checkpoint", "--task=wt-clean", "--mode", "candidate",
        "--input", lh.next_input({}), "--repo", str(wt_dir),
        "--client", "antigravity", "--writer", "w1", "--expected-generation", "1",
    )
    assert rc_cp_sp == 1
    assert st_file.read_bytes() == before_bytes
    assert _git(wt_dir, lh.git_env, "for-each-ref", "refs/revolution-drive/reviews/").stdout == before_refs


_RUNNING = False


def run_checks() -> None:
    """Single callable invoked by inputs.docs() under DC01 (recursion-guarded)."""
    global _RUNNING
    if _RUNNING:
        raise AssertionError("recursive invocation of review_state_tests.run_checks() rejected")
    _RUNNING = True
    try:
        _check_a01_policy_contracts()
        with tempfile.TemporaryDirectory(prefix="rd-review-tests-") as tmp_raw:
            tmp = Path(tmp_raw)
            _check_a02_init_and_validation(tmp)
            _check_a03_a04_a05_medium_lifecycle(tmp)
            _check_a06_a07_a08_a09_high_lifecycle(tmp)
            _check_a10_handoff(tmp)
            _check_a11_a12_diff_and_drift(tmp)
            _check_a13_evidence_integrity(tmp)
            _check_a14_publication_equivalence(tmp)
            _check_a15_a16_drift_and_close(tmp)
            _check_a17_escalation_and_sha1(tmp)
            _check_a18_inputs_docs_sentinel(tmp)
            _check_config_and_env_safety(tmp)
    finally:
        _RUNNING = False


if __name__ == "__main__":
    run_checks()
    print("OK review_state_tests A01-A18")
