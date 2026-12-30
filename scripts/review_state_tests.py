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
        elif mode in ("compile", "pressure"):
            errors = ["cargo test --workspace --locked --offline --no-fail-fast"]
            cmds.remove(errors[0])
            passed, ignored = ["synth_check"], []
            blocked = ["unexpected workspace ignores", "missing isolated D-Bus rerun"]
            if mode == "pressure":
                blocked.append("resource admission blocked")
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
        if payload.get("verdict") in ("APPROVE", "VERIFIED"):
            state = json.loads((self.state_dir(task) / "review-state.json").read_text())
            cand = state.get("candidate") or {}
            payload = dict({"base_commit": state["base_commit"], "candidate_digest": cand.get("digest"),
                            "report_sha256": (cand.get("evidence") or {}).get("report_sha256"),
                            "cycle_receipt_sha256": (cand.get("evidence") or {}).get("cycle_receipt_sha256")}, **payload)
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

    for field in ("candidate_digest", "report_sha256", "base_commit"):
        stale = dict(receipt_id="old", role="security", scope="FULL", session_mode="FRESH",
                     verdict="APPROVE", client="codex", reviewer_id="previous", candidate_tree=t1)
        stale[field] = "d"*64
        code, result = h.review("task-one", gen, stale)
        assert code == 1 and "exact base" in str(result), result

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
    rc, opened = h.review("task-one", gen, dict(
        receipt_id="h-inc2-cr-find", role="contract_review", scope="INCREMENTAL", session_mode="RESUME",
        verdict="CHANGES_REQUIRED", client="antigravity", reviewer_id="cr-1", candidate_tree=t3,
        findings=[_finding("CR-X1", "NEW")]))
    assert rc == 0, opened
    gen = opened["generation"]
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
    assert rf_t3_sec["open_findings"] == ["CR-X1"]
    assert _run_cli(h.env, "verify", "--task", "task-one")[0] == 2
    rc_f2, rf_t3_cr = h.review("task-one", gen, {
        "receipt_id": "h-full-t3-cr",
        "findings": [_finding("CR-X1", "RESOLVED")],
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


def _reject_interrupted_drift(h, args):
    import task_ops as op
    td = h.state_dir()
    def snapshot():
        return ([(td / name).read_bytes() for name in (op.LEDGER_FILE, rs.STATE_FILE, rs.HANDOFF_TX, rs.PROGRESS_FILE)],
                rs.list_task_refs(h.repo, "task-one", "sha256"))
    saved = snapshot()
    head = _git(h.repo, h.git_env, "symbolic-ref", "HEAD").stdout.decode().strip()
    _git(h.repo, h.git_env, "branch", "-f", "other-branch", "HEAD")
    _git(h.repo, h.git_env, "symbolic-ref", "HEAD", "refs/heads/other-branch")
    try:
        assert _run_cli(h.env, *args)[0] == 1
        assert snapshot() == saved
    finally:
        _git(h.repo, h.git_env, "symbolic-ref", "HEAD", head)


def _retained_history(h, doc):
    """Build a bounded ledger close to the ordinary reader limit using real events."""
    import task_ops as op
    td = h.state_dir()
    original = doc["generation"]
    # Fixed-width escaped text keeps this fixture small in memory.
    def add_pair():
        pos = str(doc["generation"])
        op.begin_owner_pause(doc, event_id="hold-" + pos, reason=chr(0x10000) * 240,
                             expected_generation=doc["generation"])
        op.end_owner_pause(doc, event_id="resume-" + pos, duration_seconds=0,
                           monotonic_s=doc["active_pause_monotonic"], expected_generation=doc["generation"])

    for _ in range(25):
        if len(rs.canonical_json_bytes(doc)) >= rs.MAX_JSON_BYTES - 75000:
            break
        for _ in range(14):
            add_pair()
    while len(rs.canonical_json_bytes(doc)) < rs.MAX_JSON_BYTES - 12500:
        add_pair()
    op.save_ledger(td, doc, expected_on_disk_generation=original, repo_root=h.repo)
    assert op.load_ledger(td) == doc
    assert (td / op.LEDGER_FILE).read_bytes() == rs.canonical_json_bytes(doc)
    prior = doc["generation"]
    for _ in range(5):
        add_pair()
    assert len(rs.canonical_json_bytes(doc)) > rs.MAX_JSON_BYTES
    op.save_ledger(td, doc, expected_on_disk_generation=prior, repo_root=h.repo)
    assert op.load_ledger(td) == doc
    raw = (td / op.LEDGER_FILE).read_bytes()
    assert raw == rs._compact_bytes(doc) and len(raw) <= rs.MAX_JSON_BYTES
    # Exercise joint handoff, replay and close on a saved ledger over 1 MiB.
    prior = doc["generation"]
    while len(rs._compact_bytes(doc)) <= rs.MAX_JSON_BYTES:
        for _ in range(8):
            add_pair()
    op.save_ledger(td, doc, expected_on_disk_generation=prior, repo_root=h.repo)
    assert op.load_ledger(td) == doc
    raw = (td / op.LEDGER_FILE).read_bytes()
    assert rs.MAX_JSON_BYTES < len(raw) <= rs.MAX_TASK_LEDGER_BYTES
    assert raw == rs._compact_bytes(doc)
    op._expect_fail(rs.strict_json_loads, raw)
    boundary = {"text": ""}
    boundary["text"] = "x" * (rs.MAX_JSON_BYTES - len(rs._compact_bytes(boundary)))
    assert len(rs.bounded_state_bytes(boundary, ledger=True)) == rs.MAX_JSON_BYTES
    assert rs.bounded_state_bytes(boundary) == rs.canonical_json_bytes(boundary)
    boundary["text"] += "x"
    assert len(rs.bounded_state_bytes(boundary, ledger=True)) == rs.MAX_JSON_BYTES + 1
    boundary["text"] += "x" * (rs.MAX_TASK_LEDGER_BYTES - len(rs._compact_bytes(boundary)))
    limit = rs.bounded_state_bytes(boundary, ledger=True)
    assert len(limit) == rs.MAX_TASK_LEDGER_BYTES == 2097152
    with tempfile.TemporaryDirectory() as folder:
        path = Path(folder) / op.LEDGER_FILE
        path.write_bytes(limit)
        path.chmod(0o600)
        fd = os.open(folder, os.O_RDONLY | os.O_DIRECTORY)
        try:
            assert rs.read_ledger_file(fd) == boundary
            op._expect_fail(rs._read_private_file_dirfd, fd, op.LEDGER_FILE)
            # One trailing byte is still valid JSON, but exceeds this file's limit.
            path.write_bytes(limit + b" ")
            op._expect_fail(rs.read_ledger_bytes, fd)
            op._expect_fail(rs.parse_ledger, limit + b" ")
        finally:
            os.close(fd)
    boundary["text"] += "x"
    op._expect_fail(rs.bounded_state_bytes, boundary, ledger=True)
    # A true overflow must still leave the durable pair and progress unchanged.
    import copy
    saved = [(td / name).read_bytes() for name in (op.LEDGER_FILE, rs.STATE_FILE, rs.PROGRESS_FILE)]
    doc = copy.deepcopy(doc)
    while len(rs._compact_bytes(doc)) <= rs.MAX_TASK_LEDGER_BYTES:
        for _ in range(32):
            add_pair()
    assert len(rs._compact_bytes(doc)) > rs.MAX_TASK_LEDGER_BYTES
    op._expect_fail(op.save_ledger, td, doc, expected_on_disk_generation=op.load_ledger(td)["generation"],
                    repo_root=h.repo)
    assert saved == [(td / name).read_bytes() for name in (op.LEDGER_FILE, rs.STATE_FILE, rs.PROGRESS_FILE)]
    assert not (td / rs.HANDOFF_TX).exists()


def _fill_review(doc, size, fid="retained"):
    """Add a resolved synthetic history up to an exact canonical byte count."""
    tree, now = doc["base_tree"], doc["updated_at"]
    for status in ("NEW", "RESOLVED"):
        rs._apply_findings(doc, "contract_review", tree, [_finding(fid, status)], now)
    history = doc["findings"][fid]["history"]
    # Each non-BMP character takes 12 ASCII bytes in both JSON encodings.
    row = dict(history[0], status="OPEN", evidence=chr(0x10000) * 300)
    initial = len(rs.canonical_json_bytes(doc))
    history.insert(1, row)
    step = len(rs.canonical_json_bytes(doc)) - initial
    count, tail = divmod(size - initial, step)
    assert count > 0
    history[1:1] = [row] * (count - 1)
    escaped, plain = divmod(tail, 12)
    history[1] = dict(row, consequence=row["consequence"] + chr(0x10000) * escaped + "x" * plain)
    assert len(rs.canonical_json_bytes(doc)) == size


def _check_review_size(tmp):
    import task_ops as op
    h = Harness(tmp / "review-size")
    task = "task-one"
    assert h.init(risk="HIGH")[0] == 0
    td = h.state_dir()
    path = td / rs.STATE_FILE
    assert rs.MAX_JSON_BYTES == 1048576 and rs.MAX_REVIEW_STATE_BYTES == 10485760
    assert h.capture(task, 1)[0] == 0
    request = dict(role="security", scope="FULL", session_mode="FRESH", verdict="CHANGES_REQUIRED",
                   client="codex", reviewer_id="review-1", receipt_id="sec1", findings=[_finding("F1", "NEW")],
                   candidate_tree=json.loads(path.read_bytes())["candidate"]["tree"])
    assert h.review(task, 2, request)[0] == 0
    prior = json.loads(path.read_bytes())
    _fill_review(prior, rs.MAX_JSON_BYTES)
    with rs.open_task_context(h.state_home, task, write=True) as (fd, _):
        rs.write_state_file(fd, prior)
    assert path.stat().st_size == rs.MAX_JSON_BYTES
    evidence = {p: p.read_bytes() for p in (td / rs.EVIDENCE_DIR).iterdir()}
    request.update(receipt_id="sec2", findings=[])
    assert h.review(task, 3, request)[0] == 0
    growth = path.stat().st_size - rs.MAX_JSON_BYTES
    assert growth > 0
    code, status = _run_cli(h.env, "status", "--task", task)
    assert code == 0 and status["generation"] == 4 and status["open_findings"] == ["F1"]
    current = json.loads(path.read_bytes())
    assert current["receipts"][:-1] == prior["receipts"] and status["counters"] == prior["counters"]
    assert current["findings"] == prior["findings"] and all(p.read_bytes() == data for p, data in evidence.items())
    op._expect_fail(op._read_json_arg, str(path))
    op._expect_fail(rs.strict_json_loads, path.read_bytes())
    # Only the dedicated legacy review argument can read the larger document.
    dest = tmp / "import"
    dest.mkdir(mode=0o700)
    upgrade = [sys.executable, "-IB", str(SCRIPTS_DIR / "task_ops.py"), "upgrade-t2",
               "--review-state", str(path), "--output-dir", str(dest)]
    result = sp.run(upgrade, cwd=h.repo, env=h.env, capture_output=True, timeout=30)
    assert result.returncode == 0, result.stderr
    assert op.load_ledger(dest)["legacy_refs"]["receipts"] == current["receipts"]
    assert (dest / op.LEDGER_FILE).stat().st_size <= rs.MAX_JSON_BYTES

    # Another equal-width receipt would exceed the new limit by exactly one byte.
    _fill_review(current, rs.MAX_REVIEW_STATE_BYTES - growth + 1, "more")
    with rs.open_task_context(h.state_home, task, write=True) as (fd, _):
        rs.write_state_file(fd, current)

    def snapshot():
        return (path.read_bytes(), rs.list_task_refs(h.repo, task, "sha256"),
                {p: p.read_bytes() for p in (td / rs.EVIDENCE_DIR).iterdir()})

    saved = snapshot()
    request.update(receipt_id="sec3")
    code, error = h.review(task, 4, request)
    assert code == 1 and "state image exceeds size limit" in str(error) and snapshot() == saved
    # Retry the same receipt ID with a one-byte shorter reviewer ID.
    request["reviewer_id"] = "agent-3"
    assert h.review(task, 4, request)[0] == 0
    assert path.stat().st_size == rs.MAX_REVIEW_STATE_BYTES
    assert _run_cli(h.env, "status", "--task", task)[1]["generation"] == 5
    saved = snapshot()
    # A new role would also create refs. The refusal must leave no evidence.
    code, error = h.review(task, 5, dict(request, role="contract_review", reviewer_id="other", receipt_id="cr1"))
    assert code == 1 and "state image exceeds size limit" in str(error) and snapshot() == saved
    with rs.open_task_context(h.state_home, task, write=True) as (fd, _):
        oversized = rs.read_state_file(fd)
        oversized["scope_description"] += "x"
        raw = rs.canonical_json_bytes(oversized)
        assert len(raw) == rs.MAX_REVIEW_STATE_BYTES + 1
        op._expect_fail(rs.write_state_file, fd, oversized)
    assert snapshot() == saved
    # Adding the first report cannot shrink the image by clearing a prior round.
    other = Harness(tmp / "over-limit")
    assert other.init()[0] == 0
    other_path = other.state_dir() / rs.STATE_FILE
    with rs.open_task_context(other.state_home, task, write=True) as (fd, _):
        empty = rs.read_state_file(fd)
        _fill_review(empty, rs.MAX_REVIEW_STATE_BYTES)
        rs.write_state_file(fd, empty)
    code, error = other.capture(task, 1)
    assert code == 1 and "state image exceeds size limit" in str(error)
    assert other_path.read_bytes() == rs.canonical_json_bytes(empty)
    assert not list((other.state_dir() / rs.EVIDENCE_DIR).iterdir())
    assert not rs.list_task_refs(other.repo, task, "sha256")
    # Read a one-byte overflow without replacing the last good review.
    other_path.write_bytes(raw)
    code, error = _run_cli(other.env, "status", "--task", task)
    assert code == 1 and "file exceeds size limit" in str(error)
    assert snapshot() == saved


def _check_joint_handoff(tmp):
    import task_ops as op
    from unittest.mock import patch
    h = Harness(tmp / "joint")
    assert h.init(risk="HIGH", client="codex", writer="c1")[0] == 0
    td = h.state_dir()
    review = json.loads((td / rs.STATE_FILE).read_bytes())
    doc = op.new_ledger(binding=True, task_id="task-one", size="SMALL", risk="HIGH", client="codex", writer_id="c1",
                        base_commit=review["base_commit"], base_tree=review["base_tree"])
    op.save_ledger(td, doc)
    # Missing ledger after initial pairing must stop both APIs before mutation.
    marker = td / rs.PAIR_FILE
    assert marker.read_bytes() == op._pair_identity(doc)
    lost = td / op.LEDGER_FILE
    lost.rename(td / "preserved-ledger")
    saved = (td / rs.STATE_FILE).read_bytes()
    assert h.capture("task-one", 1, client="codex", writer="c1")[0] == 1
    assert _run_cli(h.env, "close", "--task", "task-one", "--client", "codex", "--writer", "c1",
                    "--confirm-completed", "--expected-generation", "1")[0] == 1
    reopen = [sys.executable, "-IB", str(SCRIPTS_DIR / "task_ops.py"), "open", "--task-dir", str(td),
              "--task-id", "task-one", "--base-commit", review["base_commit"], "--base-tree", review["base_tree"],
              "--client", "codex", "--writer", "c1"]
    assert sp.run(reopen, env=h.env, cwd=h.repo, capture_output=True, timeout=30).returncode != 0
    assert not lost.exists() and (td / rs.STATE_FILE).read_bytes() == saved
    # A retained marker suffices even before any generated progress or runs.
    progress = td / rs.PROGRESS_FILE
    progress.rename(td / "preserved")
    op._expect_fail(op.save_ledger, td, doc)
    (td / "preserved").rename(progress)
    (td / "preserved-ledger").rename(lost)
    assert op.load_ledger(td) == doc
    # A standalone green report has no corresponding supervised execution.
    before = (td / rs.STATE_FILE).read_bytes()
    code, rejected = h.capture("task-one", 1, client="codex", writer="c1")
    assert code == 1 and "verified FULL" in str(rejected), rejected
    assert (td / rs.STATE_FILE).read_bytes() == before and not list((td / rs.EVIDENCE_DIR).iterdir())
    _retained_history(h, doc)
    _fill_review(review, rs.MAX_REVIEW_STATE_BYTES - 1024)
    with rs.open_task_context(h.state_home, "task-one", write=True) as (fd, _):
        rs.write_state_file(fd, review)
    # Reach the independent proof check after hashing the large review unchanged.
    proof = _write_private_json(td / rs.EVIDENCE_DIR / "partial.json", dict(
        review_generation=review["generation"], review_sha256=rs.sha256_bytes((td / rs.STATE_FILE).read_bytes()),
        sources={}))
    try:
        op.reconcile_extension(td, proof_rel="evidence/partial.json", proof_sha256=rs.sha256_bytes(proof.read_bytes()))
    except op.LedgerError as exc:
        assert "incomplete owner evidence" in str(exc)
    else:
        raise AssertionError("incomplete proof accepted")
    prior = doc["generation"]
    op.begin_owner_pause(doc, event_id="audit-hold", expected_generation=prior, reason="independent audit")
    op.save_ledger(td, doc, expected_on_disk_generation=prior, repo_root=h.repo)
    args = ["handoff", "--task", "task-one", "--phase", "release", "--client", "codex", "--writer", "c1",
            "--to-client", "antigravity", "--expected-generation", "1", "--ledger-generation", str(doc["generation"])]
    assert _run_cli(h.env, *args[:-1], "2")[0] == 1
    original = rs._atomic_write_dirfd

    def stop_after_ledger(fd, name, data, **kw):
        if name == rs.STATE_FILE:
            raise OSError("injected interruption")
        return original(fd, name, data, **kw)

    parsed = rs.build_parser().parse_args([*args, "--state-root", str(h.state_home)])
    with patch.dict(os.environ, h.env, clear=True), patch.object(rs, "_atomic_write_dirfd", stop_after_ledger):
        try:
            rs.cmd_handoff(parsed)
        except OSError:
            pass
    journal = td / rs.HANDOFF_TX
    assert 4 * rs.MAX_JSON_BYTES < journal.stat().st_size <= rs.MAX_HANDOFF_BYTES
    old = journal.read_bytes()
    before = [(td / name).read_bytes() for name in (op.LEDGER_FILE, rs.STATE_FILE, rs.PROGRESS_FILE)]
    journal.write_bytes(old.ljust(rs.MAX_HANDOFF_BYTES + 1))
    assert _run_cli(h.env, *args)[0] == 1
    assert before == [(td / name).read_bytes() for name in (op.LEDGER_FILE, rs.STATE_FILE, rs.PROGRESS_FILE)]
    journal.write_bytes(old)
    _reject_interrupted_drift(h, args)
    assert _run_cli(h.env, *args)[0] == 0
    pending = op.load_ledger(td)
    assert not pending["writer"]["active"] and not (td / rs.HANDOFF_TX).exists()
    names = (op.LEDGER_FILE, rs.STATE_FILE, rs.PROGRESS_FILE)
    before = [(td / name).read_bytes() for name in names]
    early = sp.run([sys.executable, "-IB", str(SCRIPTS_DIR / "task_ops.py"), "unpause", "--task-dir", str(td),
                    "--event-id", "early", "--expected-generation", str(pending["generation"])],
                   env=h.env, cwd=h.repo, capture_output=True, timeout=30)
    assert early.returncode == 1 and b"claim ownership first" in early.stderr, early
    assert before == [(td / name).read_bytes() for name in names]
    claim = ["handoff", "--task", "task-one", "--phase", "claim", "--client", "antigravity", "--writer", "a2",
             "--expected-generation", "2", "--ledger-generation", str(pending["generation"])]
    # Interruption just after journaling, before either writer changes.
    parsed = rs.build_parser().parse_args([*claim, "--state-root", str(h.state_home)])
    with patch.dict(os.environ, h.env, clear=True), patch.object(rs, "_finish_handoff", side_effect=OSError):
        try:
            rs.cmd_handoff(parsed)
        except OSError:
            pass
    assert 4 * rs.MAX_JSON_BYTES < journal.stat().st_size <= rs.MAX_HANDOFF_BYTES
    _reject_interrupted_drift(h, claim)
    assert _run_cli(h.env, *claim)[0] == 0
    assert json.loads((td / rs.STATE_FILE).read_bytes())["findings"] == review["findings"]
    assert _run_cli(h.env, *claim)[0] == 1
    assert op.load_ledger(td)["writer"]["id"] == "a2"
    assert op.load_ledger(td)["events"][:len(doc["events"])] == doc["events"]

    def operation(command, *args, status=0):
        result = sp.run([sys.executable, "-IB", str(SCRIPTS_DIR / "task_ops.py"), command, "--task-dir", str(td),
                         *args], env=h.env, cwd=h.repo, capture_output=True, timeout=30)
        assert result.returncode == status, (result.stderr, result.stdout)
        return json.loads(result.stdout) if not status else {}

    claimed = op.load_ledger(td)
    for key in ("paused", "active_pause_started_at", "active_pause_monotonic", "active_pause_boot_id", "pauses"):
        assert claimed[key] == pending[key] == doc[key]
    resumed = operation("unpause", "--event-id", "after-claim", "--expected-generation", str(claimed["generation"]))
    checked = op.load_ledger(td)
    assert not checked["paused"] and checked["pauses"][:-1] == doc["pauses"]
    assert checked["pauses"][-1]["started_at"] == doc["active_pause_started_at"]
    assert checked["usage"]["owner_pause_seconds"] == op._add_s(
        doc["usage"]["owner_pause_seconds"], resumed["owner_pause_added_s"])
    gen = str(checked["generation"])
    reserved = operation("reserve", "--event-id", "rsv", "--expected-generation", gen,
                         "--reservation-id", "edit", "--level", "FULL", "--active-seconds", "20",
                         "--test-seconds", "15", "--cause-id", "case")
    intent = operation("write-intent", "--reservation-id", "edit", "--expected-generation",
                       str(reserved["generation"]), "--writer", "a2", "--paths", "app.txt")
    assert operation("resume", "--writer", "a2")["action"] == "AWAIT_EDIT"
    assert _run_cli(h.env, "close", "--task", "task-one", "--writer", "a2", "--client", "antigravity",
                    "--confirm-completed", "--expected-generation", "3", "--ledger-generation",
                    str(intent["generation"]))[0] == 1
    assert not op.load_ledger(td)["closed"] and not (td / rs.HANDOFF_TX).exists()
    operation("close", "--event-id", "premature", "--expected-generation", str(intent["generation"]), status=1)
    _stage_change(h.repo, h.git_env, "app.txt", b"changed\\n")
    assert operation("resume", "--writer", "a2")["action"] == "FREEZE_AND_EXECUTE"
    (h.repo / "app.txt").write_bytes(b"unexpected")
    operation("resume", "--writer", "a2", status=1)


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


_CLOCK_CLI = """
import sys, types
sys.path.insert(0, sys.argv[1])
import task_ops
now = int(sys.argv[2])
task_ops.time = types.SimpleNamespace(monotonic=lambda: now)
raise SystemExit(task_ops.main(sys.argv[3:]))
"""


def _measured_pause(tmp):
    """Unpause cannot replace a measured second with a caller-provided 601 seconds."""
    import task_ops as op
    from unittest.mock import patch
    tmp.mkdir(mode=0o700)
    with patch.object(op, "time", types.SimpleNamespace(monotonic=lambda: 10)):
        doc = op.new_ledger(binding=True, task_id="clock", size="SMALL", risk="HIGH", client="codex", writer_id="first",
                            base_commit="a"*64, base_tree="b"*64, start_clock=True)
        op.save_ledger(tmp, doc)

    def cli(now, cmd, *args, status=0):
        result = sp.run([sys.executable, "-IB", "-c", _CLOCK_CLI, str(SCRIPTS_DIR), str(now), cmd,
                         "--task-dir", str(tmp), *args], capture_output=True, timeout=30)
        assert result.returncode == status, result.stderr
        return json.loads(result.stderr if status else result.stdout)

    cli(2110, "pause", "--event-id", "hold", "--expected-generation", "1", "--reason", "audit")
    held = op.load_ledger(tmp)
    args = ("unpause", "--event-id", "resume", "--expected-generation", str(held["generation"]))
    progress = (tmp / rs.PROGRESS_FILE).read_bytes()
    assert "supplied duration" in cli(2111, *args, "--duration-seconds", "601", status=1)["error"]
    assert op.load_ledger(tmp) == held and (tmp / rs.PROGRESS_FILE).read_bytes() == progress
    assert cli(2111, *args, "--duration-seconds", "1")["owner_pause_added_s"] == 1
    assert cli(2511, "status")["budget"]["usage"]["active_seconds"] == 2500
    after = op.load_ledger(tmp)
    denied = cli(2511, "reserve", "--event-id", "extra", "--expected-generation", str(after["generation"]),
                 "--reservation-id", "extra", "--cause-id", "clock", "--level", "FULL",
                 "--active-seconds", "100", "--test-seconds", "90", status=1)
    assert denied["error"] == "active_seconds protected_reserve_invaded", denied
    assert op.load_ledger(tmp) == after


def _expired_intent(tmp, start):
    """Expire the same hold across CLI restarts, independent of host uptime."""
    import task_ops as op
    import test_cycle
    from unittest.mock import patch
    h = Harness(tmp)
    td = h.state_dir()
    actor = "test-coordinator"
    assert h.init(risk="HIGH", client="codex", writer=actor)[0] == 0
    with _temp_cwd(h.repo), patch.object(op, "time", types.SimpleNamespace(monotonic=lambda: start)):
        ledger = op.new_ledger(binding=True, task_id="task-one", size="SMALL", risk="HIGH", client="codex", writer_id=actor,
                               base_commit=h.base_commit, base_tree=h.base_tree, start_clock=True)
        op.allocate_units(ledger, event_id="units", expected_generation=1, units=[dict(
            id="work", active_seconds=120, local_test_seconds=90, local_starts=1, full_starts=1,
            objective="verify", exit_condition="checked")])
        op.reserve_validation(ledger, reservation_id="edit", event_id="reserve", expected_generation=2,
                              level="FULL", cause_id="clock", unit_id="work", active_seconds=100, test_seconds=90)
        op.save_ledger(td, ledger)
        def identity(data):
            return dict(exists=True, mode="100644", sha256=rs.sha256_bytes(data),
                        index_oid=rs._blob_oid_bytes(data, "sha256"))

        manifest = [dict(path="app.txt", old=identity(b"base\n"), new=identity(b"updated\n"))]
        test_cycle.announce(td, actor, "edit", ["app.txt"], ledger["generation"], manifest=manifest)
        assert test_cycle.resume_state(td, actor, "") == "AWAIT_EDIT"

    # Only the ledger sees simulated uptime. Process timeouts still use the real clock.
    def cli(command, *args, code=0, now=start + 2300):
        proc = sp.run([sys.executable, "-IB", "-c", _CLOCK_CLI, str(SCRIPTS_DIR), str(now),
                       command, "--task-dir", str(td), *args],
                      env=h.env, cwd=h.repo, capture_output=True, timeout=30)
        assert proc.returncode == code, proc.stderr
        return json.loads(proc.stdout if code != 1 else proc.stderr)

    original = op.load_ledger(td)
    backup = td / "evidence" / "edit-before.json"
    payload = h.next_input(dict(manifest=manifest, payloads_utf8={"app.txt": "updated\n"}))
    path = h.repo / "app.txt"

    def recover(*options, **kwargs):
        return cli("recover-partial", "--repo-root", str(h.repo), "--manifest-json", payload,
                   "--backup-path", str(backup), "--backup-sha256", rs.sha256_bytes(backup.read_bytes()),
                   "--reservation-id", "edit", "--event-id", "restore",
                   "--expected-generation", str(op.load_ledger(td)["generation"]), *options, **kwargs)

    def refusal():
        prior = op.load_ledger(td)
        index = h.repo / ".git" / "index"
        before = index.read_bytes()
        for flags in (["--dry-run"], []):
            assert "reservation expired before write" in recover(*flags, code=1)["error"]
            assert op.load_ledger(td) == prior and not (td / "recovery-restore.json").exists()
            assert path.read_bytes() == b"base\n" and index.read_bytes() == before

    assert original["clock"]["monotonic"] == start
    assert cli("resume", "--writer", actor, now=start)["action"] == "AWAIT_EDIT"
    expired = cli("resume", "--writer", actor)
    assert expired["budget"]["usage"]["active_seconds"] == 2300
    assert expired["action"] == "BLOCKED_BEFORE_EDIT" and expired["budget"]["usable"]["active_seconds"] < 0
    assert cli("status")["units"]["work"]["remaining"]["active_seconds"] == 0
    assert op.load_ledger(td) == original
    refusal()
    amounts = dict(active_seconds=2400)
    terms = dict(done_pl="Zarezerwowano test.", remaining_pl="Zmiana i test.", reason_pl="Minął czas.",
                 eta_pl="3 min", margin_pl="Sprawdzenie.", minimum=amounts, recommended=amounts)
    question = dict(completed_ids=["reserved"], remaining_ids=["edit"], reason="expired",
                    minimum_deltas=amounts, proposal=terms)
    ask = ["request-extension", "--expected-generation", str(original["generation"]), "--request-id", "renew",
           "--event-id", "ask", "--input-json", h.next_input(question)]
    extra = h.repo / "unrelated"
    extra.write_text("changed")
    assert not cli(*ask, code=1)["ok"] and op.load_ledger(td) == original
    extra.unlink()
    reply = cli(*ask, code=2)
    assert cli("resume", "--writer", actor)["offer"] == reply["offer"]
    grant = dict(task_id="task-one", grant_id="renewed", request_id="renew", choice=3, deltas=amounts,
                 issued_at_generation=reply["generation"], decision="GRANTED", at=rs.utc_now(), reason="fixture",
                 approved_by="owner", offer_sha256=reply["offer_sha256"])
    pay = ["apply-grant", "--expected-generation", str(reply["generation"]), "--event-id", "pay",
           "--grant-json", h.next_input(grant)]
    extra.write_text("changed")
    assert not cli(*pay, code=1)["ok"]
    extra.unlink()
    paid = cli(*pay)
    assert not paid["budget"]["paused"] and cli("resume", "--writer", actor)["action"] == "BLOCKED_BEFORE_EDIT"
    assert paid["budget"]["usable"]["active_seconds"] > 0
    refusal()  # The parent has capacity again but the unit still does not.
    assign = ["assign-grant", "--expected-generation", str(paid["generation"]), "--event-id", "split",
              "--input-json", h.next_input(dict(grant_id="renewed", starts={"work": amounts}))]
    extra.write_text("changed")
    assert not cli(*assign, code=1)["ok"]
    extra.unlink()
    assert cli(*assign) == cli(*assign)
    assert cli("resume", "--writer", actor)["action"] == "AWAIT_EDIT"
    after = op.load_ledger(td)
    assert original["events"] == after["events"][:len(original["events"])]
    assert after["write_intents"] == original["write_intents"] and after["reserved"] == original["reserved"]
    assert after["reservations"] == original["reservations"] and not after["launches"] and not after["candidates"]
    assert after["usage"]["active_seconds"] >= 2300 and after["usage"]["local_starts"] == 0
    assert after["grants"] == [grant] and op._protection(after) == op._protection(original)
    assert recover("--dry-run")["started"] is False
    now = start + 2300
    if start == 90000:
        # Expire the replenished unit after a proven one-sided write.
        path.write_bytes(b"updated\n")
        now += 200
        assert cli("status", now=now)["units"]["work"]["remaining"]["active_seconds"] == 0
        assert recover("--dry-run", now=now)["started"]
        _git(h.repo, h.git_env, "add", "app.txt")
        path.write_bytes(b"base\n")
        assert recover("--dry-run", now=now)["started"]  # Index only.
    assert recover(now=now)["action"] == "completed_owned_fragments"
    assert path.read_bytes() == b"updated\n" and cli("resume", "--writer", actor, now=now)["action"] == "FREEZE_AND_EXECUTE"
    restored = op.load_ledger(td)
    assert recover(now=now)["paths"] == [] and op.load_ledger(td) == restored
    assert restored["reservations"] == original["reservations"] and not restored["launches"]


def _repeated_report(tmp, plan, supervisor, risk):
    """Two deterministic A runs around a failed B. No review checkpoint for B."""
    from contextlib import redirect_stdout
    from unittest.mock import patch
    import io
    import task_ops as op
    import test_cycle as cycle
    import test_plan
    h = Harness(tmp)
    task, td = "task-one", h.state_dir()
    actor = dict(writer="test-coordinator", client="codex")
    assert h.init(risk=risk, **actor)[0] == 0
    op.save_ledger(td, op.new_ledger(task_id=task, size="SMALL", risk=risk, client="codex",
                   writer_id=actor["writer"], base_commit=h.base_commit, base_tree=h.base_tree))
    script = supervisor + b'case "$RD_REPORT" in */bad-report.json) exit 1 ;; esac\n'

    def execute(key, value):
        ledger = op.load_ledger(td)
        op.reserve_validation(ledger, reservation_id=key, event_id="reserve-" + key, level="FULL",
                              cause_id="fixture", active_seconds=100, test_seconds=90,
                              expected_generation=ledger["generation"])
        op.save_ledger(td, ledger)
        paths = ["app.txt"] + (["scripts/test-regression.sh"] if key == "first" else [])
        cycle.announce(td, actor["writer"], key, paths, ledger["generation"])
        if key == "first":
            _stage_change(h.repo, h.git_env, paths[1], script)
        _stage_change(h.repo, h.git_env, "app.txt", value)
        raw, code = _make_report(h.repo, h.git_env, head=h.base_commit, digest=_current_digest(h.repo),
                                 mode="fail" if key == "bad" else "pass")
        file = td / "evidence" / (key + "-report.json.fixture")
        file.write_bytes(raw)
        file.chmod(0o600)
        current = dict(plan, risk=risk, base_commit=h.base_commit, flags=dict(purpose="discretionary", reservation=key),
                       changed_paths=paths, delta_since_full=paths)
        current.pop("plan_id")
        current["material_digest"] = test_plan.plan_material_digest(current)
        current["plan_id"] = rs.sha256_bytes(test_plan._canonical_bytes(current))
        with patch.object(cycle, "_select", return_value=current), redirect_stdout(io.StringIO()):
            assert cycle.run_cycle(td, actor["writer"], key) == code

    def approve(gen, name, role, **extra):
        data = dict(receipt_id=name, role=role, scope="FULL", session_mode="FRESH", verdict="APPROVE",
                    client="codex", reviewer_id=name, candidate_tree=first["candidate_tree"], **extra)
        return h.review(task, gen, data, **actor)

    def approve_round(gen, suffix):
        if risk == "HIGH":
            rc, sec = approve(gen, "security-" + suffix, "security")
            assert not rc and not _run_cli(h.env, "verify", "--task", task)[1]["accepted"], sec
            gen = sec["generation"]
        rc, result = approve(gen, "contract-" + suffix, "contract_review")
        assert not rc and _run_cli(h.env, "verify", "--task", task)[1]["accepted"], result
        return result["generation"]

    with _temp_cwd(h.repo), patch.dict(os.environ, h.env, clear=True):
        execute("first", b"A")
        rc, first = h.capture(task, 1, **actor)
        assert not rc, first
        gen = approve_round(first["generation"], "1")
        execute("bad", b"B")
        execute("again", b"A")
        rc, result = _run_cli(h.env, "verify", "--task", task)
        assert rc and not result.get("accepted") and "another FULL cycle" in str(result), result
        rc, last = h.capture(task, gen, **actor)
        assert not rc and last["next_review"]["required"], last
        old, new = first["evidence"], last["evidence"]
        assert old["report_sha256"] == new["report_sha256"]
        assert old["cycle_receipt_sha256"] != new["cycle_receipt_sha256"]
        gen = last["generation"]
        for stale in (None, old["cycle_receipt_sha256"]):
            rc, rejected = approve(gen, "late", "contract_review", cycle_receipt_sha256=stale)
            assert rc == 1 and "exact base" in str(rejected), rejected
        approve_round(gen, "2")


def _paired_control(tmp):
    """Run both real supervisors on deterministic reports in a disposable repository."""
    import task_ops as op
    import test_cycle as cycle
    import test_plan
    from unittest.mock import patch
    h = Harness(tmp)
    task = "task-one"
    td = h.state_dir()
    actor = dict(writer="test-coordinator", client="codex")
    assert h.init(risk="MEDIUM", **actor)[0] == 0
    ledger = op.new_ledger(binding=True, task_id=task, size="SMALL", risk="MEDIUM", client="codex", writer_id=actor["writer"],
                           base_commit=h.base_commit, base_tree=h.base_tree, protected_reserve=dict(
                               local_starts=2, full_starts=2, active_seconds=400, local_test_seconds=200))
    op.reserve_validation(ledger, reservation_id="prior", level="FULL", event_id="verified-prior", expected_generation=1,
                          cause_id="fixture", active_seconds=100, test_seconds=90, purpose="final_candidate")
    op.record_write_intent(ledger, intent_id="prior", reservation_id="prior", event_id="edit", expected_generation=2,
                           paths=["scripts/test-regression.sh"], backup_sha256="b"*64)
    version = sp.check_output(["rustc", "--version"], cwd="/", text=True).split()[1]
    row = dict(engine="classic", workload_kind="FULL", profile="local", policy_id="pol-1", toolchain=version)
    script = 'set -eu\ncase "$RD_REPORT" in */lost-report.json) kill -TERM $$ ;; esac\ncp "$RD_REPORT.fixture" "$RD_REPORT"\nchmod 600 "$RD_REPORT"\n'
    script += "echo 'RD_RESOURCES_JSON " + json.dumps(row) + "'\n"
    _stage_change(h.repo, h.git_env, "scripts/test-regression.sh", script.encode())
    digest = _current_digest(h.repo)
    tree = rs.capture_index_tree(h.repo, "sha256")
    op.record_frozen_candidate(ledger, candidate_id="prior", reservation_id="prior", event_id="freeze",
                               expected_generation=3, tree_oid=tree, candidate_digest=digest)
    op.save_ledger(td, ledger)
    def report(run, head):
        raw, code = _make_report(h.repo, h.git_env, head=head, digest=digest)
        assert code == 0
        fixture = td / "evidence" / (run + "-report.json.fixture")
        fixture.write_bytes(raw)
        fixture.chmod(0o600)
    report("prior", h.base_commit)

    # Same frozen bytes and canonical FULL command, but a separate optional reservation.
    held_dir = tmp / "held"
    held_dir.mkdir(mode=0o700)
    held = op.new_ledger(binding=True, task_id="held", size="SMALL", risk="MEDIUM", client="codex", writer_id=actor["writer"],
                         base_commit=h.base_commit, base_tree=h.base_tree)
    op.reserve_validation(held, reservation_id="optional", level="FULL", event_id="reserve", expected_generation=1,
                          active_seconds=100, test_seconds=90)
    op.begin_owner_pause(held, event_id="hold", expected_generation=2, reason="manual audit")
    op.save_ledger(held_dir, held)
    output = held_dir / "report.json"
    proof = held_dir / "report.json.fixture"
    proof.write_bytes((td / "evidence/prior-report.json.fixture").read_bytes())
    proof.chmod(0o600)
    command = [sys.executable, "-IB", str(SCRIPTS_DIR / "task_ops.py"), "run", "--task-dir", str(held_dir),
               "--launch-id", "optional", "--reservation-id", "optional", "--candidate-digest", digest,
               "--cwd", str(h.repo), "--report-path", str(output), "--", "bash", "scripts/test-regression.sh"]
    denied = sp.run(command, cwd=h.repo, env=h.env, capture_output=True, timeout=30)
    assert denied.returncode == 1 and "task is paused" in json.loads(denied.stderr)["error"]
    assert op.load_ledger(held_dir) == held and not output.exists()
    assert not list((held_dir / op.RUNS_DIR).glob("optional.*"))
    op.end_owner_pause(held, event_id="release", expected_generation=3)
    op.save_ledger(held_dir, held, expected_on_disk_generation=3)
    approved_run = sp.run(command, cwd=h.repo, env=h.env, capture_output=True, timeout=30)
    assert approved_run.returncode == 0, (approved_run.stderr, approved_run.stdout)
    finished = op.load_ledger(held_dir)
    assert finished["usage"]["full_starts"] == finished["usage"]["local_starts"] == 1
    assert finished["launches"]["optional"]["outcome"] == "PASS" and output.read_bytes() == proof.read_bytes()

    # A previously affordable launch must fail before debit or spawning when
    # either live budget runs out. Use an independent process for admission.
    for name, elapsed in (("parent", 2300), ("unit", 21)):
        directory = tmp / name
        directory.mkdir(mode=0o700)
        with patch.object(op, "time", types.SimpleNamespace(monotonic=lambda: 10)):
            timed = op.new_ledger(binding=True, task_id=name, size="SMALL", risk="MEDIUM", client="codex", writer_id=actor["writer"],
                                  base_commit=h.base_commit, base_tree=h.base_tree, start_clock=True)
            if name == "unit":
                op.allocate_units(timed, event_id="allocate", expected_generation=1, units=[dict(
                    id="work", active_seconds=120, local_test_seconds=90, local_starts=1, full_starts=1,
                    objective="verify", exit_condition="checked")])
            op.reserve_validation(timed, reservation_id="optional", level="FULL", event_id="reserve",
                                  expected_generation=timed["generation"], unit_id="work" if name == "unit" else None,
                                  active_seconds=100, test_seconds=90)
            op.save_ledger(directory, timed)
        dest = directory / "report.json"
        args = [str(directory) if s == str(held_dir) else str(dest) if s == str(output) else s for s in command[3:]]
        denied = sp.run([sys.executable, "-IB", "-c", _CLOCK_CLI, str(SCRIPTS_DIR), str(10 + elapsed), *args],
                        cwd=h.repo, env=h.env, capture_output=True, timeout=30)
        assert denied.returncode == 1 and "reservation expired before launch" in json.loads(denied.stderr)["error"], denied
        assert op.load_ledger(directory) == timed and not dest.exists() and not (directory / op.RUNS_DIR).exists()

    # Even the matching digest and canonical report cannot spend the final
    # gate through the ordinary supervisor. The verified cycle below can.
    prior_report = td / "evidence/prior-report.json"
    values = {str(held_dir): str(td), str(output): str(prior_report), "optional": "prior"}
    denied = sp.run([values.get(s, s) for s in command], cwd=h.repo, env=h.env, capture_output=True, timeout=30)
    assert denied.returncode == 1 and "protected final" in json.loads(denied.stderr)["error"], denied
    assert op.load_ledger(td) == ledger and not prior_report.exists() and not (td / op.RUNS_DIR).exists()
    # The same restriction applies to an ordinary edit with no saved plan.
    other = tmp / "ordinary"
    other.mkdir(mode=0o700)
    doc = op.new_ledger(binding=True, task_id="ordinary", size="SMALL", risk="MEDIUM", client="codex", writer_id=actor["writer"],
                        base_commit=h.base_commit, base_tree=h.base_tree)
    op.reserve_validation(doc, reservation_id="prior", level="FULL", event_id="reserve", expected_generation=1,
                          cause_id="fixture", active_seconds=100, test_seconds=90)
    op.record_write_intent(doc, intent_id="prior", reservation_id="prior", event_id="edit", expected_generation=2,
                           paths=["scripts/test-regression.sh"], backup_sha256="b"*64)
    op.record_frozen_candidate(doc, candidate_id="prior", reservation_id="prior", event_id="freeze",
                               expected_generation=3, tree_oid=tree, candidate_digest=digest)
    op.save_ledger(other, doc)
    values.update({str(held_dir): str(other), str(output): str(other / "alternate.json")})
    denied = sp.run([values.get(s, s) for s in command], cwd=h.repo, env=h.env, capture_output=True, timeout=30)
    assert denied.returncode == 1 and "candidate cycle" in json.loads(denied.stderr)["error"], denied
    assert op.load_ledger(other) == doc and not (other / "alternate.json").exists() and not (other / op.RUNS_DIR).exists()
    def forecast(remaining, samples):
        spare = test_plan._capacity(dict(usable=dict(local_starts=1, full_starts=1, active_seconds=remaining,
                                                     local_test_seconds=390)), active=390, tests=390)
        return test_plan.evaluate_economic_promotion("FULL", predicted_targeted_s=None, targeted_samples=0,
                                                     predicted_full_s=180 + samples, full_samples=samples,
                                                     spare_full_available=spare)[1]

    def identified(core, **overrides):
        data = {k: v for k, v in core.items() if k != "plan_id"}
        data.update(overrides)
        data["material_digest"] = test_plan.plan_material_digest(data)
        return dict(data, plan_id=rs.sha256_bytes(test_plan._canonical_bytes(data)))

    graph = dict(features=sorted(",".join(f) or "default" for f in test_plan.FEATURE_SETS),
                 sha256="d"*64, targets=[])
    plan = identified(dict(task_id=task, base_commit=h.base_commit, policy_id="pol-1", chosen_level="FULL",
                           blocked=False, minimum_level="FULL", economic=forecast(390, 4),
                           flags=dict(purpose="final_candidate", reservation="prior"), toolchain=version,
                           phase="edit", risk="HIGH", last_full_candidate=None, rules_sha256="e"*64,
                           changed_paths=["scripts/test-regression.sh"], delta_since_full=["scripts/test-regression.sh"],
                           material_state={}, command_families=["full_suite"], partial_commands=[], omitted_count=0,
                           reason_codes=["high_requires_full", "missing_or_ambiguous_metadata"], cargo_graph=None))
    import io
    from contextlib import redirect_stdout
    for risk in ("HIGH", "MEDIUM"):
        _repeated_report(tmp / ("repeated-" + risk), plan, script.encode(), risk)
    original_launch = op.run_supervised_launch
    saved_plan = td / "evidence/prior-plan.json"
    changed = {k: v for k, v in plan.items() if k != "plan_id"}
    changed["material_digest"] = "1" * 64
    changed["plan_id"] = rs.sha256_bytes(test_plan._canonical_bytes(changed))

    def substitute(*args, **kwargs):
        original_launch(*args, **kwargs)
        saved_plan.write_bytes(rs.canonical_json_bytes(changed))

    # Simulate interruption between the immutable plan write and launch.
    cycle._evidence(td, saved_plan.name, plan)
    initial = saved_plan.read_bytes()
    forecast_only = identified(plan, economic=forecast(389, 5))
    assert cycle._evidence(td, saved_plan.name, forecast_only, replay_full=True) == plan
    retry = identified(forecast_only, cargo_graph=graph, reason_codes=["high_requires_full"])
    assert cycle._evidence(td, saved_plan.name, retry, replay_full=True) == plan
    reverse = "reverse-plan.json"
    cycle._evidence(td, reverse, retry)
    assert cycle._evidence(td, reverse, plan, replay_full=True) == retry
    assert (td / "evidence" / reverse).read_bytes() == rs.canonical_json_bytes(retry)
    other_graph = identified(retry, cargo_graph=dict(graph, sha256="f"*64))
    op._expect_fail(cycle._evidence, td, reverse, other_graph, replay_full=True)
    for change in (dict(blocked=True), dict(material_state={"README.md": "different"}),
                   dict(toolchain="other"), dict(rules_sha256="b"*64), dict(reason_codes=[]),
                   dict(cargo_graph=dict(graph, features=[])), dict(omitted_count=1)):
        op._expect_fail(cycle._evidence, td, saved_plan.name, identified(retry, **change), replay_full=True)
    op._expect_fail(cycle._evidence, td, reverse, identified(plan, reason_codes=["high_requires_full"]),
                    replay_full=True)
    assert plan["economic"]["spare_full_available"] and not retry["economic"]["spare_full_available"]
    assert plan["plan_id"] != retry["plan_id"]
    for change in (dict(material_digest="1"*64), dict(policy_id="other"), dict(rules_sha256="b"*64),
                   dict(toolchain="other"), dict(flags=dict(purpose="final_candidate", reservation="other")),
                   dict(minimum_level="TARGETED"), dict(economic=dict(retry["economic"], promoted=True))):
        drift = {k: v for k, v in retry.items() if k != "plan_id"}
        drift.update(change)
        drift["plan_id"] = rs.sha256_bytes(test_plan._canonical_bytes(drift))
        op._expect_fail(cycle._evidence, td, saved_plan.name, drift, replay_full=True)
    op._expect_fail(cycle._evidence, td, saved_plan.name, dict(retry, plan_id="9"*64), replay_full=True)
    op._expect_fail(cycle._evidence, td, saved_plan.name, retry)
    assert saved_plan.read_bytes() == initial and op.load_ledger(td) == ledger and not (td / op.RUNS_DIR).exists()
    with _temp_cwd(h.repo), patch.dict(os.environ, h.env, clear=True), patch.object(cycle, "_select", return_value=retry), redirect_stdout(io.StringIO()):
        with patch.object(op, "run_supervised_launch", side_effect=substitute):
            op._expect_fail(cycle.run_cycle, td, actor["writer"], "prior")
        completed = op.load_ledger(td)
        assert completed["launches"]["prior"]["execution"]["plan_id"] == plan["plan_id"]
        worker = completed["launches"]["prior"]
        receipt = rs.strict_json_loads((td / op.RUNS_DIR / "prior.receipt.json").read_bytes())
        assert worker["worker_clock"] == receipt["worker_clock"]
        start, end = op._worker_interval(worker, receipt["worker_clock"], receipt["elapsed_seconds"])
        assert end - start == op._s_to_ms(completed["usage"]["local_test_seconds"])
        assert completed["launches"]["prior"]["outcome"] == "PASS" and op.outstanding(completed)
        assert not (td / "evidence/prior-verified.json").exists()
        saved_plan.write_bytes(rs.canonical_json_bytes(plan))
        assert cycle.run_cycle(td, actor["writer"], "prior") == 0
    saved_plan.write_bytes(rs.canonical_json_bytes(changed))
    assert h.capture(task, 1, **actor)[0] == 1
    saved_plan.write_bytes(rs.canonical_json_bytes(plan))
    assert op.load_ledger(td)["usage"]["full_starts"] == 1
    rc, cap = h.capture(task, 1, **actor)
    assert rc == 0, cap
    approval = dict(receipt_id="original", role="contract_review", scope="FULL", session_mode="FRESH",
                    verdict="APPROVE", client="codex", reviewer_id="other", candidate_tree=tree)
    for field in ("base_commit", "candidate_digest", "report_sha256", "cycle_receipt_sha256"):
        for stale in (None, "d"*64):
            rc, rejected = h.review(task, cap["generation"], {**approval, field: stale}, **actor)
            assert rc == 1 and "exact base" in str(rejected), rejected
    rc, approved = h.review(task, cap["generation"], approval, **actor)
    assert rc == 0, approved
    _git(h.repo, h.git_env, "remote", "add", "origin", "https://github.com/kasiol67/revolution-drive.git")
    rc, verified = _run_cli(h.env, "verify", "--task", task, "--publication-context")
    assert rc == 0 and verified["accepted"], verified
    before = verified["before"]
    assert before["worker"]["process_verified"]
    stopped = op.load_ledger(td)
    op.begin_owner_pause(stopped, reason="STOP", event_id="stop-accept", expected_generation=stopped["generation"])
    op.save_ledger(td, stopped)
    rc, check = _run_cli(h.env, "verify", "--task", task)
    assert rc != 0 and not check.get("accepted")
    op.end_owner_pause(stopped, event_id="resume-accept", expected_generation=stopped["generation"])
    op.save_ledger(td, stopped)
    app = h.repo / "app.txt"
    original_mode = app.stat().st_mode & 0o777
    app.chmod(original_mode ^ 0o044)
    for options in ([], ["--publication-context"]):
        rc, check = _run_cli(h.env, "verify", "--task", task, *options)
        assert rc != 0 and not check.get("accepted")
    app.chmod(original_mode)
    import shutil
    locate = shutil.which
    def changed_tool(name, **kw):
        return str(app) if name == changed else locate(name, **kw)
    with patch.dict(os.environ, h.env, clear=True):
        expected_env = rs.validation_environment(h.repo)
        for changed in ("appstreamcli", "gdbus", "rustdoc"):
            with patch.object(shutil, "which", side_effect=changed_tool):
                assert rs.validation_environment(h.repo) != expected_env
    # Preserve the approved candidate and all charges even with a pre-marker layout.
    stored = td / op.LEDGER_FILE
    stored.rename(td / "held-budget")
    for paired in (True, False):
        if not paired:
            (td / rs.PAIR_FILE).rename(td / "held-pair")
        rc, check = _run_cli(h.env, "verify", "--task", task)
        assert rc != 0 and not check.get("accepted")
        assert not stored.exists()
    (td / "held-pair").rename(td / rs.PAIR_FILE)
    (td / "held-budget").rename(stored)
    ledger = op.load_ledger(td)
    assert ledger["usage"]["full_starts"] == 1
    gen = ledger["generation"]
    op.reserve_validation(ledger, reservation_id="lost", level="FULL", purpose="post_publication",
                          cause_id="publication", active_seconds=100, test_seconds=90, event_id="gate", expected_generation=gen)
    op.save_ledger(td, ledger, expected_on_disk_generation=gen)
    reference = "refs/remotes/origin/" + before["branch"]
    def move_synthetic(parent):
        head = _git(h.repo, h.git_env, "commit-tree", tree, "-p", parent, "-m", "control").stdout.decode().strip()
        for ref in ("refs/heads/" + before["branch"], reference):
            _git(h.repo, h.git_env, "update-ref", ref, head)
        return head
    published = move_synthetic(h.base_commit)
    report("control:2", published)
    readback = dict(source="github-plugin", repository=before["repository"], branch=before["branch"],
                    head=published, tree=tree, parent=h.base_commit, tracking=reference, pr=17, target="dev",
                    pr_head=published, task=task, generation=before["generation"],
                    comparison_sha256=rs.sha256_bytes(rs.canonical_json_bytes(before)), metadata_effect="none")
    proof = h.next_input(dict(before=before, readback=readback))
    def verify_publication(path, expected):
        status, answer = _run_cli(
            h.env, "verify", "--task", task, "--published-commit", published, "--expected-pr", "17",
            "--plugin-readback-verified", "--metadata-impact-none", "--scope-unchanged", "--branch-verified",
            "--clean-worktree-verified", "--history-floor-verified", "--environment-unchanged",
            "--allow-test-reuse", "--publication-proof", path)
        assert status == (0 if expected else 2) and answer["candidate_accepted"], answer
        for flag in ("accepted", "publication_equivalent", "review_equivalence_eligible",
                     "review_receipts_retained", "worker_verified", "test_reuse_eligible"):
            assert answer[flag] is expected, answer
        assert answer["reconciliation_required"] is not expected and not answer["publication_authorized"]
        assert answer["new_head_local_regression_required"] and answer["new_head_ci_required"]
        assert not answer["report_relabeled"] and answer["rollout_observation_only"]
        if expected:
            assert answer["comparison"]["before"] == before and not answer["reasons"]
        else:
            assert answer["reasons"] and answer["comparison"] is None
    verify_publication(proof, True)
    verify_publication(h.next_input(dict(before=before, readback=dict(readback, pr=18))), False)
    verify_publication(h.next_input(dict(before=dict(before, scope_description="different"), readback=readback)), False)
    def invoke(commit=published, path=proof, run="control:2", pr=17):
        cmd = [sys.executable, "-IB", str(SCRIPTS_DIR / "test_cycle.py"), "--task", task,
               "--writer", actor["writer"], "--reservation-id", run, "--published-commit", commit,
               "--publication-proof", path, "--expected-pr", str(pr)]
        return sp.run(cmd, env=h.env, cwd=h.repo, capture_output=True, timeout=30)
    # First child dies without evidence. Reconnect and reserve a new, paid
    # control under the same proof. No rewind, new candidate or gate credit.
    import copy
    failed = invoke(run="lost")
    assert failed.returncode == 2 and b"--for-control lost" in failed.stderr, failed.stderr
    lost = op.load_ledger(td)
    worker = lost["launches"]["lost"]
    assert worker["outcome"] in ("INTERRUPTED", "BLOCKED") and lost["usage"]["full_starts"] == 2
    assert invoke(run="lost").returncode == 2 and op.load_ledger(td) == lost
    op._expect_fail(op.close_task, copy.deepcopy(lost), event_id="early", expected_generation=lost["generation"])
    extra_run = dict(reservation_id="duplicate", purpose="post_publication", level="FULL",
                     cause_id="publication", active_seconds=100, test_seconds=90, event_id="other")
    op._expect_fail(op.reserve_validation, copy.deepcopy(lost), expected_generation=lost["generation"], **extra_run)
    for outcome in ("FAIL", "PASS", "COVERAGE_GAP"):
        bad = copy.deepcopy(lost)
        bad["launches"]["lost"]["outcome"] = outcome
        op._expect_fail(op.reserve_validation, bad, expected_generation=lost["generation"], for_control="lost", **extra_run)
    def budget(command, *args, code=0):
        proc = sp.run([sys.executable, "-IB", str(SCRIPTS_DIR / "task_ops.py"), command, "--task-dir", str(td),
                       *args], env=h.env, cwd=h.repo, capture_output=True, timeout=30)
        assert proc.returncode == code, proc.stderr
        return json.loads(proc.stdout if code != 1 else proc.stderr)

    def resume(code=0):
        return budget("resume", "--writer", actor["writer"], code=code)

    assert resume()["action"] == "RECORD_INTERRUPTED_RESERVE_FRESH"
    plan_file = td / "evidence/lost-plan.json"
    good_plan = plan_file.read_bytes()
    plan_file.write_bytes(b"{}")
    assert not resume(1)["ok"]
    plan_file.write_bytes(good_plan)
    amounts = dict(full_starts=1, local_starts=1)
    terms = dict(done_pl="Sprawdzono wersję.", remaining_pl="Powtórzenie kontroli.", reason_pl="Przerwano test.",
                 eta_pl="3 min", margin_pl="Kolejne sprawdzenie.", minimum=amounts, recommended=amounts)
    question = dict(completed_ids=["prior"], remaining_ids=["control:2"], reason="retry",
                    minimum_deltas=amounts, proposal=terms)
    saved = budget("request-extension", "--expected-generation", str(lost["generation"]), "--request-id", "retry-cost",
                   "--event-id", "ask-cost", "--input-json", h.next_input(question), code=2)
    restored = resume()
    assert restored["pending_question_pl"] == saved["message_pl"] and restored["offer"] == saved["offer"]
    assert restored["budget"]["paused"] and restored["generation"] == saved["generation"]
    payment = dict(task_id=task, grant_id="fund-retry", request_id="retry-cost", choice=3, deltas=amounts,
                   issued_at_generation=saved["generation"], decision="GRANTED", at=rs.utc_now(), reason="fixture",
                   approved_by="owner", offer_sha256=saved["offer_sha256"])
    budget("apply-grant", "--expected-generation", str(saved["generation"]), "--event-id", "pay-cost",
           "--grant-json", h.next_input(payment))
    assert resume()["action"] == "RECORD_INTERRUPTED_RESERVE_FRESH"
    funded = op.load_ledger(td)
    assert funded["events"][:len(lost["events"])] == lost["events"] and funded["usage"] == dict(
        lost["usage"], owner_pause_seconds=funded["usage"]["owner_pause_seconds"])
    args = [sys.executable, "-IB", str(SCRIPTS_DIR / "task_ops.py"), "reserve", "--task-dir", str(td),
            "--expected-generation", str(funded["generation"]), "--reservation-id", "control:2", "--event-id", "retry",
            "--level", "FULL", "--purpose", "post_publication", "--for-control", "lost", "--cause-id", "publication",
            "--active-seconds", "100", "--test-seconds", "90"]
    for _ in range(2):
        result = sp.run(args, cwd=h.repo, env=h.env, capture_output=True, timeout=30)
        assert result.returncode == 0, result.stderr
    assert resume()["action"] == "RESUME_OR_CANCEL_RESERVATION"
    retried = op.load_ledger(td)
    assert retried["reserved"]["full_starts"] == 1 and op._protection(retried) == op._protection(lost)
    op._expect_fail(op.reserve_validation, retried, expected_generation=retried["generation"], for_control="lost",
                    **extra_run)
    original = (td / op.LEDGER_FILE).read_bytes()
    assert invoke(path=h.next_input(dict(before=before, readback=dict(readback, pr=18))), pr=18).returncode == 2
    assert invoke(path=h.next_input(dict(before=before, readback={}))).returncode == 2
    assert invoke(commit=move_synthetic(published)).returncode == 2
    assert move_synthetic(h.base_commit) == published
    extra = h.repo / "extra"
    extra.write_text("unreviewed")
    assert invoke().returncode == 2 and not resume(1)["ok"]
    extra.unlink()
    assert (td / op.LEDGER_FILE).read_bytes() == original
    # Simulate interruption after the real worker receipt and before settlement.
    worker_script = ("import os,sys; sys.path.insert(0,sys.argv.pop(1)); import task_ops,test_cycle; "
                     "task_ops.complete_launch=lambda *a,**kw: os._exit(73); sys.exit(test_cycle.main())")
    control_args = ["--task", task, "--writer", actor["writer"], "--reservation-id", "control:2",
                    "--published-commit", published, "--publication-proof", proof, "--expected-pr", "17"]
    interrupted = sp.run([sys.executable, "-IB", "-c", worker_script, str(SCRIPTS_DIR), *control_args],
                         cwd=h.repo, env=h.env, capture_output=True, timeout=30)
    assert interrupted.returncode == 73, interrupted.stderr
    assert op.load_ledger(td)["launches"]["control:2"]["status"] == "running"
    assert (td / op.RUNS_DIR / "control:2.receipt.json").is_file()
    result = invoke()
    assert result.returncode == 0, result.stderr
    recorded = op.load_ledger(td)
    import checkpoint
    with checkpoint.exclusive(h.repo, td) as guard:
        checkpoint.claim(*guard)
    assert resume()["action"] == "READY" and op.load_ledger(td) == recorded
    assert not (h.repo / ".git" / checkpoint.OWNER).exists()
    assert invoke().returncode == 0 and op.load_ledger(td) == recorded
    assert recorded["usage"]["full_starts"] == 3 and recorded["base_commit"] == h.base_commit
    assert recorded["launches"]["lost"] == worker and recorded["events"][:len(lost["events"])] == lost["events"]
    assert recorded["usage"]["local_test_seconds"] >= lost["usage"]["local_test_seconds"]
    assert recorded["launches"]["control:2"]["execution"]["publication"] == worker["execution"]["publication"]
    drift = copy.deepcopy(recorded)
    drift["reservations"]["control:2"]["for_control"] = "prior"
    op._expect_fail(op._validate_ledger, drift)
    assert set(recorded["write_intents"]) == {"prior"} and set(recorded["candidates"]) == {"prior"}
    assert sum(e["op"] == "publication_control" for e in recorded["events"]) == 1
    summary = json.loads((td / "evidence/control:2-verified.json").read_bytes())
    assert summary["comparison_matched"] and summary["publication"]["ci_required"]
    assert summary["publication"]["head"] == published and not summary["publication"]["publication_authorized"]
    assert summary["report_sha256"] != before["report_sha256"]

    _retained_history(h, recorded)
    # Keep HEAD and its tracking ref aligned for close, including crash recovery.
    close = ["close", "--task", task, "--client", "codex", "--writer", actor["writer"],
             "--confirm-completed", "--expected-generation", str(before["generation"]),
             "--ledger-generation", str(recorded["generation"])]
    assert move_synthetic(published) != published
    assert not resume(1)["ok"] and _run_cli(h.env, *close)[0] == 1
    assert move_synthetic(h.base_commit) == published
    _git(h.repo, h.git_env, "update-ref", reference, h.base_commit)
    assert not resume(1)["ok"] and _run_cli(h.env, *close)[0] == 1 and not (td / rs.HANDOFF_TX).exists()
    _git(h.repo, h.git_env, "update-ref", reference, published)
    comparison = td / "evidence/control:2-verified.json"
    held = comparison.read_bytes()
    comparison.write_bytes(b"{}")
    assert not resume(1)["ok"] and _run_cli(h.env, *close)[0] == 1 and not (td / rs.HANDOFF_TX).exists()
    comparison.write_bytes(held)
    with rs.open_task_context(h.state_home, task, write=True) as (fd, _):
        review = rs.read_state_file(fd)
        _fill_review(review, 5 * rs.MAX_JSON_BYTES)
        rs.write_state_file(fd, review)
    parsed = rs.build_parser().parse_args([*close, "--state-root", str(h.state_home)])
    with patch.dict(os.environ, h.env, clear=True), patch.object(rs, "update_refs_transaction", side_effect=OSError):
        try:
            rs.cmd_close(parsed)
        except OSError:
            pass
    assert rs.list_task_refs(h.repo, task, "sha256")
    journal = td / rs.HANDOFF_TX
    assert 4 * rs.MAX_JSON_BYTES < journal.stat().st_size <= rs.MAX_HANDOFF_BYTES
    # Recovery must reject either oversized component before deleting refs or writing any image.
    original = journal.read_bytes()
    refs = rs.list_task_refs(h.repo, task, "sha256")
    saved = {td / name: (td / name).read_bytes() for name in (op.LEDGER_FILE, rs.STATE_FILE, rs.PROGRESS_FILE)}
    for side in ("review", "ledger"):
        tx = json.loads(original)
        if side == "review":
            _fill_review(tx[side], rs.MAX_REVIEW_STATE_BYTES + 1, "overflow")
        else:
            entry = tx[side]["writer_history"][0]
            remaining = rs.MAX_TASK_LEDGER_BYTES - len(rs._compact_bytes(tx[side]))
            tx[side]["writer_history"].extend([entry] * (remaining // len(rs._compact_bytes(entry)) + 1))
            assert len(rs._compact_bytes(tx[side])) > rs.MAX_TASK_LEDGER_BYTES
        raw = rs._compact_bytes(tx)
        assert len(raw) <= rs.MAX_HANDOFF_BYTES
        journal.write_bytes(raw)
        code, error = _run_cli(h.env, *close)
        assert code == 1 and "state image exceeds size limit" in str(error), error
        assert journal.read_bytes() == raw and rs.list_task_refs(h.repo, task, "sha256") == refs
        assert all(p.read_bytes() == data for p, data in saved.items())
    journal.write_bytes(original)
    _reject_interrupted_drift(h, close)
    original_write = rs._atomic_write_dirfd
    def interrupt(fd, name, data, **kw):
        if name == op.LEDGER_FILE:
            raise OSError("after ref deletion")
        return original_write(fd, name, data, **kw)
    with patch.dict(os.environ, h.env, clear=True), patch.object(rs, "_atomic_write_dirfd", interrupt):
        try:
            rs.cmd_close(parsed)
        except OSError:
            pass
    assert not rs.list_task_refs(h.repo, task, "sha256")
    _reject_interrupted_drift(h, close)
    for stop in (rs.STATE_FILE, rs.PROGRESS_FILE):
        def stop_after_one_write(fd, name, data, **kw):
            if name == stop:
                raise OSError("interrupted state write")
            return original_write(fd, name, data, **kw)
        with patch.dict(os.environ, h.env, clear=True), patch.object(rs, "_atomic_write_dirfd", stop_after_one_write):
            try:
                rs.cmd_close(parsed)
            except OSError:
                pass
        assert (td / rs.HANDOFF_TX).exists()
        _reject_interrupted_drift(h, close)
    assert _run_cli(h.env, *close)[0] == 0 and op.load_ledger(td)["closed"]
    assert op.load_ledger(td)["events"][:len(recorded["events"])] == recorded["events"]
    assert not (td / rs.HANDOFF_TX).exists()
    assert _run_cli(h.env, *close)[1]["already_closed"]
    assert _git(h.repo, h.git_env, "rev-parse", "HEAD").stdout.decode().strip() == published
    assert op.load_ledger(td)["base_commit"] == h.base_commit


def _check_a14_publication_equivalence(tmp: Path) -> None:
    """A14: Synthetic single-parent exact-tree commit retains receipts; wrong parent/tree/merge rejected."""
    h = Harness(tmp / "pub", object_format="sha1")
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
    def withheld(rc, answer):
        assert rc == 2 and answer["reconciliation_required"] and answer["reasons"], answer
        for flag in ("accepted", "publication_equivalent", "review_receipts_retained",
                     "review_equivalence_eligible", "worker_verified", "publication_authorized"):
            assert answer[flag] is False, answer
    withheld(rc_ok, out_ok)
    assert out_ok["candidate_accepted"] and out_ok["structural_equivalent"]
    assert out_ok["test_reuse_eligible"] is False
    assert out_ok["rollout_observation_only"] is True and out_ok["publication_authorized"] is False
    assert out_ok["new_head_local_regression_required"] is True and out_ok["new_head_ci_required"] is True
    assert out_ok["report_relabeled"] is False

    # Missing reuse proofs keep test_reuse_eligible=False even with --allow-test-reuse
    rc_part, out_part = _run_cli(
        h.env, "verify", "--task", "task-one",
        "--published-commit", pub_good,
        "--plugin-readback-verified", "--metadata-impact-none", "--scope-unchanged", "--branch-verified",
        "--allow-test-reuse",
    )
    withheld(rc_part, out_part)
    assert out_part["test_reuse_eligible"] is False and out_part["new_head_local_regression_required"] is True
    assert out_part["publication_authorized"] is False

    # All real proofs with HEAD != pub_commit still keeps test_reuse_eligible=False
    rc_hdr, out_hdr = _run_cli(
        h.env, "verify", "--task", "task-one",
        "--published-commit", pub_good,
        "--plugin-readback-verified", "--metadata-impact-none", "--scope-unchanged", "--branch-verified",
        "--clean-worktree-verified", "--history-floor-verified", "--environment-unchanged", "--allow-test-reuse",
    )
    withheld(rc_hdr, out_hdr)
    assert out_hdr["test_reuse_eligible"] is False and out_hdr["publication_authorized"] is False

    def predicted(fixture, published):
        _git(fixture.repo, fixture.git_env, "remote", "add", "origin", "https://github.com/kasiol67/revolution-drive.git")
        rc_before, result = _run_cli(fixture.env, "verify", "--task", "task-one", "--publication-context")
        assert rc_before == 0, result
        before = result["before"]
        ref = "refs/remotes/origin/" + before["branch"]
        _git(fixture.repo, fixture.git_env, "reset", "--hard", published)
        _git(fixture.repo, fixture.git_env, "update-ref", ref, published)
        readback = dict(source="github-plugin", repository=before["repository"], branch=before["branch"],
                        head=published, tree=before["tree"], parent=fixture.base_commit, tracking=ref,
                        pr=17, target="dev", pr_head=published, task="task-one", generation=before["generation"],
                        comparison_sha256=rs.sha256_bytes(rs.canonical_json_bytes(before)), metadata_effect="none")
        command = [sys.executable, "-IB", str(SCRIPTS_DIR / "review_state.py"), "verify", "--task", "task-one",
                   "--published-commit", published, "--repo", str(fixture.repo),
                   "--plugin-readback-verified", "--metadata-impact-none", "--scope-unchanged", "--branch-verified",
                   "--clean-worktree-verified", "--history-floor-verified", "--environment-unchanged",
                   "--allow-test-reuse", "--expected-pr", "17"]

        def check(prior, plugin, expected=False):
            args = [] if plugin is None else ["--publication-proof", fixture.next_input(dict(before=prior, readback=plugin))]
            proc = sp.run(command + args, cwd=str(tmp), env=fixture.env, capture_output=True, text=True, check=False)
            result = json.loads(proc.stdout)
            withheld(proc.returncode, result)
            assert result["test_reuse_eligible"] is expected, result
            assert result["new_head_ci_required"] and result["new_head_local_regression_required"]
            assert not result["publication_authorized"] and not result["report_relabeled"]
            if expected:
                assert result["comparison"]["before"] == prior and not result["reuse_reasons"]
            else:
                assert result["reuse_reasons"] and result["comparison"] is None

        check(before, readback, True)
        check(before, None)
        for key in ("tools", "scope_description", "system", "coverage_sha256", "policy_id", "report_sha256"):
            check(dict(before, **{key: "changed"}), readback)
        for key in ("head", "pr_head", "target", "generation", "metadata_effect"):
            check(before, dict(readback, **{key: "different"}))
        _git(fixture.repo, fixture.git_env, "update-ref", ref, fixture.base_commit)
        check(before, readback)
        _git(fixture.repo, fixture.git_env, "update-ref", ref, published)
        path = fixture.repo / "app.txt"
        path.chmod(0o755)
        check(before, readback)
        path.chmod(0o644)
        path.write_text("changed")
        check(before, readback)
        _git(fixture.repo, fixture.git_env, "reset", "--hard", published)
        extra = fixture.repo / "extra"
        extra.write_text("unexpected")
        check(before, readback)
        extra.unlink()
        _git(fixture.repo, fixture.git_env, "reset", "--hard", fixture.base_commit)

    predicted(h, pub_good)

    # SHA-256 synthetic repository publication-equivalence check (CR-01 / P01-P02)
    h256 = Harness(tmp / "pub-sha256", object_format="sha256")
    rc256, _ = h256.init(risk="MEDIUM")
    assert rc256 == 0
    _stage_change(h256.repo, h256.git_env, "app.txt", b"pub256\n")
    rc256, cap256 = h256.capture("task-one", 1)
    assert rc256 == 0 and len(cap256["candidate_tree"]) == 64
    rc256, _ = h256.review("task-one", cap256["generation"], {
        "receipt_id": "p256-cr-1",
        "role": "contract_review",
        "scope": "FULL",
        "session_mode": "FRESH",
        "verdict": "APPROVE",
        "client": "antigravity",
        "reviewer_id": "rev-1",
        "candidate_tree": cap256["candidate_tree"],
    })
    assert rc256 == 0
    pub256 = _git(h256.repo, h256.git_env, "commit-tree", cap256["candidate_tree"], "-p", h256.base_commit, "-m", "exact256").stdout.decode().strip()
    assert len(pub256) == 64
    rc256_ok, out256_ok = _run_cli(
        h256.env, "verify", "--task", "task-one",
        "--published-commit", pub256,
        "--plugin-readback-verified", "--metadata-impact-none", "--scope-unchanged", "--branch-verified",
    )
    withheld(rc256_ok, out256_ok)
    assert out256_ok["candidate_accepted"] and out256_ok["structural_equivalent"] and out256_ok["rollout_observation_only"]
    assert out256_ok["publication_authorized"] is False and out256_ok["new_head_local_regression_required"] is True

    predicted(h256, pub256)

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


def _incomplete_build(tmp):
    import task_ops as op
    h = Harness(tmp)
    digest = _current_digest(h.repo)
    report = h.reports / "compile.json"
    job = dict(level="FULL", launch_id="compile", reservation_id="compile", candidate_digest=digest,
               pid=7, starttime=100, boot_id="example", execution=dict(head=h.base_commit, cwd=str(h.repo),
               report=str(report), argv=["bash", "scripts/test-regression.sh"]))
    for suffix in ("out", "err"):
        (tmp / ("compile." + suffix)).touch(mode=0o600)
    fd = rs._open_dir_nofollow(tmp)
    try:
        for mode, expected in (("compile", "FAIL"), ("pressure", "BLOCKED")):
            data, rc = _make_report(h.repo, h.git_env, mode=mode, head=h.base_commit, digest=digest)
            report.write_bytes(data)
            report.chmod(0o600)
            verdict = rs.verify_regression_report(h.repo, data, h.base_commit, digest, rc)
            assert rc == 1 and verdict["problems"] and not verdict["regression_passed"]
            receipt = dict(job, elapsed_seconds=3, timed_out=False, returncode=rc, report_sha256=rs.sha256_bytes(data),
                           stdout_truncated=False, stderr_truncated=False,
                           stdout_sha256=rs.sha256_bytes(b""), stderr_sha256=rs.sha256_bytes(b""))
            assert op._verified_process_outcome(job, receipt, fd) == expected
            assert op._verified_process_outcome(job, dict(receipt, returncode=-9), fd) == "BLOCKED"
            assert op._verified_process_outcome(job, dict(receipt, report_sha256="b"*64), fd) == "BLOCKED"
    finally:
        os.close(fd)


def _historical_inventory(tmp):
    h = Harness(tmp)
    digest = _current_digest(h.repo)
    report, status = _make_report(h.repo, h.git_env, head=h.base_commit, digest=digest)
    args = (h.repo, report, h.base_commit, digest, status)
    before = rs.verify_regression_report(*args)
    assert before["regression_passed"]
    _stage_change(h.repo, h.git_env, evidence.RUST, (evidence.BUS + "\nunit/added\n").encode())
    _stage_change(h.repo, h.git_env, "scripts/added.sh", b"exit 0\n")
    for tree in (None, rs.capture_index_tree(h.repo, "sha256")):
        try:
            rs.verify_regression_report(*args, frozen_tree=tree)
        except rs.ReviewError:
            continue
        raise AssertionError("current inventory accepted historical result")
    assert rs.verify_regression_report(*args, frozen_tree=h.base_tree) == before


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
            _check_review_size(tmp)
            _check_joint_handoff(tmp)
            _check_a11_a12_diff_and_drift(tmp)
            _check_a13_evidence_integrity(tmp)
            _historical_inventory(tmp / "prior-inventory")
            _incomplete_build(tmp / "compiler-failure")
            _check_a14_publication_equivalence(tmp)
            for start in (600, 90000):
                _expired_intent(tmp / f"expired-intent-{start}", start)
            _measured_pause(tmp / "measured-pause")
            _paired_control(tmp / "paired-control")
            _check_a15_a16_drift_and_close(tmp)
            _check_a17_escalation_and_sha1(tmp)
            _check_a18_inputs_docs_sentinel(tmp)
            _check_config_and_env_safety(tmp)
    finally:
        _RUNNING = False


if __name__ == "__main__":
    run_checks()
    print("OK review_state_tests A01-A18")
