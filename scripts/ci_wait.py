"""Offline CI observation scheduler and state classifier (T3.5).

Pure deterministic helper: no network access, no tokens, no subprocess transport,
no daemon, and no GitHub write capability. Consumes normalized plugin snapshots.
"""
from __future__ import annotations

import argparse
import fcntl
import time
import json
import math
import os
import re
from pathlib import Path
import stat
import statistics
import sys
import tempfile

REQUIRED_IDENTITY_KEYS = ("repository", "event", "workflow", "pr_head_sha", "tested_sha", "run_id", "attempt")
IDENTITY_FIELDS = set(REQUIRED_IDENTITY_KEYS) | {"pr_number", "ref"}

MAX_OBSERVATIONS = 10
NORMAL_CI_CEILING_S = 20 * 60
FLATPAK_CI_CEILING_S = 45 * 60
MIN_FINAL_VERIFY_ACTIVE_S = 3 * 60
MIN_REPEAT_INTERVAL_S = 120
DISCOVERY_CHECKPOINTS_S = (15, 60)
DEFAULT_EXEC_CHECKPOINTS_S = (5 * 60, 8 * 60, 10 * 60)
MIN_MEDIAN_SAMPLES = 3

VALID_STATES = frozenset({
    "CI_PASS",
    "CI_KNOWN_COVERAGE_GAPS",
    "CI_NEW_REGRESSION",
    "CI_INFRASTRUCTURE_FAILURE",
    "CI_CANCELLED",
    "CI_STALE",
    "CI_PENDING",
    "CI_UNVERIFIED",
})


def compute_checkpoints(comparable_durations_s: list[float] | None = None) -> tuple[int, ...]:
    """Use 50%/85%/105% of recent median with >=3 comparable runs; else 5/8/10 min."""
    valid = [float(d) for d in (comparable_durations_s or []) if isinstance(d, (int, float)) and d > 0]
    if len(valid) >= MIN_MEDIAN_SAMPLES:
        med = float(statistics.median(valid))
        pts = sorted({max(1, int(round(med * p))) for p in (0.50, 0.85, 1.05)})
        return tuple(pts)
    return DEFAULT_EXEC_CHECKPOINTS_S


def next_observation(
    *,
    elapsed_s: float,
    observations_used: int,
    run_discovered: bool,
    run_started: bool,
    workflow_kind: str = "regression",
    comparable_durations_s: list[float] | None = None,
    event_available: bool = False,
    execution_start_s: float = 0,
    rate_limit_retry_after_s: int | None = None,
) -> dict:
    """Return bounded next delay, deadline, state, and whether waiting must stop."""
    if (isinstance(elapsed_s, bool) or not isinstance(elapsed_s, (int, float))
            or not math.isfinite(elapsed_s) or elapsed_s < 0):
        raise ValueError("elapsed_s must be finite non-negative number")
    if isinstance(observations_used, bool) or not isinstance(observations_used, int) or observations_used < 0:
        raise ValueError("observations_used must be non-negative int")
    if rate_limit_retry_after_s is not None and (
        isinstance(rate_limit_retry_after_s, bool) or not isinstance(rate_limit_retry_after_s, (int, float))
        or not math.isfinite(rate_limit_retry_after_s) or rate_limit_retry_after_s < 0
    ):
        raise ValueError("rate_limit_retry_after_s must be finite non-negative number")
    if workflow_kind not in ("regression", "flatpak"):
        raise ValueError("unapproved workflow kind")
    ceiling_s = FLATPAK_CI_CEILING_S if workflow_kind == "flatpak" else NORMAL_CI_CEILING_S
    if event_available:
        return {
            "action": "consume_event",
            "delay_s": 0,
            "deadline_s": ceiling_s,
            "state": "CI_PENDING",
            "reason": "matching_completion_event_available",
            "observations_used": observations_used,
            "ceiling_hit": False,
        }
    if observations_used >= MAX_OBSERVATIONS or elapsed_s >= ceiling_s:
        return {
            "action": "stop_pending",
            "delay_s": None,
            "deadline_s": ceiling_s,
            "state": "CI_PENDING",
            "reason": "observation_or_time_ceiling_reached",
            "observations_used": observations_used,
            "ceiling_hit": True,
        }

    if not run_discovered:
        targets = DISCOVERY_CHECKPOINTS_S
    elif not run_started:
        # Queued: sparse checks bounded by MIN_REPEAT_INTERVAL_S.
        targets = (int(elapsed_s) + MIN_REPEAT_INTERVAL_S,)
    else:
        targets = tuple(execution_start_s + t for t in compute_checkpoints(comparable_durations_s))

    future = [t for t in targets if t > elapsed_s]
    if future:
        next_at = future[0]
        delay = max(1, int(round(next_at - elapsed_s)))
    else:
        delay = MIN_REPEAT_INTERVAL_S

    if rate_limit_retry_after_s is not None and rate_limit_retry_after_s > delay:
        delay = math.ceil(rate_limit_retry_after_s)

    remaining_s = ceiling_s - elapsed_s
    if delay > remaining_s:
        return {
            "action": "stop_pending",
            "delay_s": None,
            "deadline_s": ceiling_s,
            "state": "CI_PENDING",
            "reason": "next_checkpoint_exceeds_deadline",
            "observations_used": observations_used,
            "ceiling_hit": True,
        }
    return {
        "action": "wait_and_check_once",
        "delay_s": delay,
        "deadline_s": ceiling_s,
        "state": "CI_PENDING",
        "reason": "rate_limit_respected" if rate_limit_retry_after_s else "scheduled_checkpoint",
        "observations_used": observations_used,
        "ceiling_hit": False,
        "min_final_verify_active_s": MIN_FINAL_VERIFY_ACTIVE_S,
    }


def classify_observation(obs: dict, expected: dict, *, discovery=False) -> dict:
    """Classify a single normalized plugin CI observation against expected PR/merge identity."""
    missing: list[str] = []
    if not isinstance(obs, dict) or not isinstance(expected, dict):
        return {"state": "CI_UNVERIFIED", "reason": "invalid_observation", "missing": ["invalid_observation"], "merge_allowed": False}

    # Require complete non-empty expected identity before evaluating any green verdict.
    expected_missing = [
        k for k in (REQUIRED_IDENTITY_KEYS[:-2] if discovery else REQUIRED_IDENTITY_KEYS)
        if k not in expected or expected[k] is None or str(expected[k]).strip() == ""
    ]
    if expected_missing:
        return {
            "state": "CI_UNVERIFIED",
            "reason": "missing_expected_identity",
            "missing": expected_missing,
            "merge_allowed": False,
        }

    event = expected["event"]
    keys_to_check = list(REQUIRED_IDENTITY_KEYS[:-2] if discovery else REQUIRED_IDENTITY_KEYS)
    if event == "pull_request":
        keys_to_check.append("pr_number")
    def invalid(field):
        return dict(state="CI_UNVERIFIED", reason="invalid_identity_or_result", missing=[field], merge_allowed=False)

    if expected["repository"] != "kasiol67/revolution-drive" or set(expected) - IDENTITY_FIELDS:
        return invalid("repository_or_identity")
    workflow = expected["workflow"]
    if not isinstance(workflow, str):
        return invalid("workflow")
    name = workflow.removeprefix(".github/workflows/")
    if name not in ("tests.yml", "flatpak-preview.yml", "flatpak-release.yml"):
        return invalid("workflow")
    if event == "pull_request":
        if name != "tests.yml" or expected["pr_head_sha"] == expected["tested_sha"]:
            return invalid("pull_request_merge")
        ref = f"refs/pull/{expected.get('pr_number')}/merge"
        if expected.get("ref", ref) != ref or obs.get("ref", ref) != ref:
            return invalid("pull_request_ref")
    else:
        # A reusable preview called by Regression belongs to that dev push run.
        if (event != ("push" if name == "tests.yml" else "workflow_dispatch")
                or expected.get("pr_number") is not None or obs.get("pr_number") is not None
                or expected["pr_head_sha"] != expected["tested_sha"]):
            return invalid("workflow_event")
        ref = "refs/heads/main" if name == "flatpak-release.yml" else "refs/heads/dev"
        if expected.get("ref") != ref:
            return invalid("ref")
        keys_to_check.append("ref")
    for key in keys_to_check:
        value = expected.get(key)
        if key in ("run_id", "attempt", "pr_number") and (type(value) is not int or value <= 0):
            return invalid(key)
        if key.endswith("_sha") and (not isinstance(value, str) or not re.fullmatch(r"[a-f0-9]{40}(?:[a-f0-9]{24})?", value)):
            return invalid(key)
        if key not in obs or obs[key] is None or obs[key] == "":
            missing.append(key)
        elif type(obs[key]) is not type(value) or obs[key] != value:
            return dict(state="CI_STALE", reason="mismatch_" + key, missing=[], merge_allowed=False)
    if len(expected["pr_head_sha"]) != len(expected["tested_sha"]):
        return invalid("object_format")
    for key in ("receipt_verified", "only_known_coverage_gaps", "coverage_loss", "failed_assertion", "new_gap",
                "infrastructure_failure", "unverified_details", "logs_missing", "artifacts_expired"):
        if key in obs and type(obs[key]) is not bool:
            return invalid(key)
    if any(key in doc for key in ("pr", "event_name", "pr_id") for doc in (obs, expected)):
        return invalid("ambiguous_alias")

    status = obs.get("status")
    if discovery:
        if status not in (None, "pending") or any(k in doc for doc in (obs, expected) for k in ("run_id", "attempt")):
            return invalid("unbound_attempt")
        return dict(state="CI_PENDING", reason="discover_run", missing=[], merge_allowed=False)
    if status in ("queued", "in_progress", "pending"):
        return {"state": "CI_PENDING", "reason": status, "missing": missing, "merge_allowed": False}
    if status != "completed":
        return {"state": "CI_UNVERIFIED", "reason": "missing_or_unknown_status", "missing": missing + ["status"], "merge_allowed": False}

    if obs.get("logs_missing") or obs.get("artifacts_expired") or obs.get("unverified_details"):
        return {"state": "CI_UNVERIFIED", "reason": "missing_logs_or_expired_artifacts", "missing": missing, "merge_allowed": False}
    if missing:
        return {"state": "CI_UNVERIFIED", "reason": "missing_identity_fields", "missing": missing, "merge_allowed": False}

    if name != "tests.yml":
        return dict(state="CI_UNVERIFIED", reason="package_run_cannot_prove_regression", missing=[], merge_allowed=False)
    jobs = obs.get("jobs")
    if not isinstance(jobs, dict):
        return {"state": "CI_UNVERIFIED", "reason": "missing_required_job", "missing": ["jobs"], "merge_allowed": False}
    reg = jobs.get("Regression Tests")
    rel = jobs.get("Release Readiness")
    agg = jobs.get("Full regression")
    if not all((reg, rel, agg)):
        return {"state": "CI_UNVERIFIED", "reason": "missing_required_job", "missing": ["jobs"], "merge_allowed": False}

    if "cancelled" in (reg, rel, agg):
        return {"state": "CI_CANCELLED", "reason": "required_job_cancelled", "missing": [], "merge_allowed": False}
    if obs.get("infrastructure_failure"):
        return {"state": "CI_INFRASTRUCTURE_FAILURE", "reason": "setup_or_runner_failure", "missing": [], "merge_allowed": False}

    # Check contradictions and regressions BEFORE accepting any green aggregate or known-gap claim.
    if reg == "failure" or obs.get("failed_assertion") or obs.get("new_gap") or obs.get("coverage_loss"):
        return {"state": "CI_NEW_REGRESSION", "reason": "assertion_or_coverage_regression", "missing": [], "merge_allowed": False}

    if obs.get("receipt_verified") is not True:
        return {"state": "CI_UNVERIFIED", "reason": "unverified_receipt", "missing": ["receipt_verified"], "merge_allowed": False}

    if obs.get("only_known_coverage_gaps") and (reg, rel, agg) != ("success", "failure", "failure"):
        return invalid("contradictory_coverage")
    if reg == "success" and rel == "success" and agg == "success":
        return {"state": "CI_PASS", "reason": "all_required_jobs_passed", "missing": [], "merge_allowed": True}

    # Distinguish documented coverage gaps from real regressions; never trust aggregate alone.
    if reg == "success" and rel == "failure" and obs.get("only_known_coverage_gaps") is True:
        return {"state": "CI_KNOWN_COVERAGE_GAPS", "reason": "documented_coverage_gaps_only", "missing": [], "merge_allowed": False}
    return {"state": "CI_UNVERIFIED", "reason": "ambiguous_job_outcome", "missing": [], "merge_allowed": False}


def _read_json_nofollow(path: Path) -> dict:
    fd = os.open(path, os.O_RDONLY | getattr(os, "O_NOFOLLOW", 0) | getattr(os, "O_CLOEXEC", 0))
    try:
        st = os.fstat(fd)
        if not stat.S_ISREG(st.st_mode) or st.st_size > 1024 * 1024:
            raise ValueError("invalid JSON file")
        def unique(items):
            result = dict(items)
            if len(result) != len(items):
                raise ValueError("ambiguous JSON")
            return result
        raw = os.read(fd, st.st_size + 1)
        if len(raw) != st.st_size:
            raise ValueError("short or changing input")
        data = json.loads(raw, object_pairs_hook=unique)
        json.dumps(data, allow_nan=False)
        if not isinstance(data, dict):
            raise ValueError("JSON root must be an object")
        return data
    finally:
        os.close(fd)


def _write_json_private(path: Path, doc: dict) -> None:
    raw = json.dumps(doc, sort_keys=True, indent=2).encode("utf-8")
    pfd = os.open(path.parent, os.O_RDONLY | os.O_DIRECTORY | getattr(os, "O_NOFOLLOW", 0) | getattr(os, "O_CLOEXEC", 0))
    try:
        tmp = f".{path.name}.{os.urandom(8).hex()}.tmp"
        fd = os.open(tmp, os.O_WRONLY | os.O_CREAT | os.O_EXCL | getattr(os, "O_NOFOLLOW", 0), 0o600, dir_fd=pfd)
        try:
            os.fchmod(fd, 0o600)
            with os.fdopen(fd, "wb", closefd=False) as stream:
                stream.write(raw)
            os.fsync(fd)
        finally:
            os.close(fd)
        os.replace(tmp, path.name, src_dir_fd=pfd, dst_dir_fd=pfd)
        os.fsync(pfd)
    finally:
        os.close(pfd)


def record_observation(state_path: Path, obs: dict, expected: dict, *, elapsed_s: float,
                       event=False, rebind=False, now=None) -> dict:
    """One timestamped, normalized plugin snapshot. Never initiate a remote request."""
    if (type(elapsed_s) not in (int, float) or not math.isfinite(elapsed_s) or elapsed_s < 0
            or set(expected) - IDENTITY_FIELDS):
        raise ValueError("invalid elapsed or identity")
    now = time.time() if now is None else now
    parent = state_path.parent
    if not parent.is_absolute() or parent.resolve() != parent or ".." in state_path.parts:
        raise ValueError("use an absolute private path")
    lock = os.open(parent, os.O_DIRECTORY | os.O_RDONLY | os.O_NOFOLLOW)
    try:
        private = os.fstat(lock)
        if private.st_uid != os.getuid() or private.st_mode & 0o077:
            raise ValueError("non-private state directory")
        fcntl.flock(lock, fcntl.LOCK_EX)
        prev = _read_json_nofollow(state_path) if os.path.lexists(state_path) else None
        ids = {"run_id", "attempt"}
        if ids & expected.keys() and not ids <= expected.keys():
            raise ValueError("partial expected attempt")
        discovery = "run_id" not in expected
        if discovery and ids & obs.keys():
            if not ids <= obs.keys():
                raise ValueError("partial discovered attempt")
            expected = dict(expected, run_id=obs["run_id"], attempt=obs["attempt"])
            discovery = False
        classification = classify_observation(obs, expected, discovery=discovery)
        if (classification["state"] == "CI_STALE" or classification["reason"] in
                ("missing_expected_identity", "invalid_identity_or_result") or
                IDENTITY_FIELDS.intersection(classification["missing"])):
            raise ValueError("incomplete or inconsistent scheduled identity")
        kind = "flatpak" if Path(expected["workflow"]).name in ("flatpak-release.yml", "flatpak-preview.yml") else "regression"
        limit = FLATPAK_CI_CEILING_S if kind == "flatpak" else NORMAL_CI_CEILING_S
        used, history, archived, started = 0, [], [], None
        origin = now - elapsed_s
        if prev is not None:
            if (prev.get("schema_version") != 2 or prev["deadline_utc_s"] != prev["origin_utc_s"] + limit
                    or prev["observations_used"] > MAX_OBSERVATIONS or prev["observed_utc_s"] > now):
                raise ValueError("clock or schedule mismatch")
            origin = prev["origin_utc_s"]
            elapsed_s = max(prev["elapsed_s"], now - origin, elapsed_s)
            used = prev["observations_used"]
            archived = prev["archived_attempts"]
            old = prev["expected"]
            terminal = prev["last_classification"]["state"] != "CI_PENDING"
            if "run_id" not in old:
                if rebind or {k: v for k, v in expected.items() if k not in ids} != old:
                    raise ValueError("discovery identity changed")
                history = prev["history"]
            elif expected != old:
                if (not rebind or discovery
                        or any(old.get(k) != expected.get(k) for k in ("repository", "workflow", "event", "pr_number"))
                        or (old["run_id"] == expected["run_id"] and
                            (expected["attempt"] <= old["attempt"] or any(
                                expected[k] != old[k] for k in ("tested_sha", "pr_head_sha"))))
                        or any(record["expected"]["run_id"] == expected["run_id"] and
                               record["expected"]["attempt"] >= expected["attempt"] for record in archived)):
                    raise ValueError("explicit new attempt required")
                archived.append(dict(expected=old, history=prev["history"], completion=prev["last_classification"],
                                     last_observation=prev["last_observation"], execution_start_s=prev["execution_start_s"]))
            else:
                history, started = prev["history"], prev["execution_start_s"]
                if terminal:
                    raise ValueError("preserve terminal evidence")
            retry = prev["last_observation"].get("rate_limit_retry_after_s") or 0
            next_due = prev["elapsed_s"] + retry if terminal and rebind else prev["next_elapsed_s"]
            if not event and elapsed_s < next_due and used < MAX_OBSERVATIONS:
                raise ValueError("checkpoint not due")
        if event and (obs.get("status") != "completed" or classification["state"] in ("CI_STALE", "CI_PENDING")
                      or classification["missing"]):
            raise ValueError("event must match the scheduled identity")
        exhausted = elapsed_s >= limit or used >= MAX_OBSERVATIONS
        if not event and exhausted:
            if prev and prev["expected"] != expected and "run_id" not in prev["expected"]:
                expected = prev["expected"]
            if prev and prev["expected"] != expected:
                raise ValueError("no new scheduled attempt after limit")
            classification = dict(state="CI_PENDING", reason="automatic_observation_limit", missing=[], merge_allowed=False)
            obs = {}
        else:
            used += int(not event)
            if started is None and obs.get("status") in ("in_progress", "completed"):
                started = obs.get("execution_start_s", elapsed_s)
                if type(started) not in (float, int) or not 0 <= started <= elapsed_s:
                    raise ValueError("invalid queue time")
            history.append(dict(classification=classification, elapsed_s=elapsed_s, event=event, expected=expected))
        decision = next_observation(elapsed_s=elapsed_s, observations_used=used,
                                    run_discovered=bool(obs.get("run_id")), run_started=started is not None,
                                    execution_start_s=started or 0, workflow_kind=kind,
                                    comparable_durations_s=obs.get("comparable_durations_s"),
                                    rate_limit_retry_after_s=obs.get("rate_limit_retry_after_s"))
        if classification["state"] != "CI_PENDING":
            decision.update(action="verify_terminal_evidence", reason=classification["reason"], delay_s=None,
                            state=classification["state"])
        state = dict(schema_version=2, expected=expected, observations_used=used, attempt_observations=len(history),
                     elapsed_s=elapsed_s, observed_utc_s=now, origin_utc_s=origin, deadline_utc_s=origin + limit,
                     execution_start_s=started, queue_s=elapsed_s if started is None else started,
                     execution_s=0 if started is None else elapsed_s - started, decision=decision,
                     next_elapsed_s=min(limit, elapsed_s + (decision["delay_s"] or limit)),
                     last_classification=classification, last_observation=obs, history=history, archived_attempts=archived)
        if len(json.dumps(state, indent=2)) > 1024 * 1024:
            raise ValueError("observation exceeds private storage bound")
        _write_json_private(state_path, state)
        return state
    finally:
        os.close(lock)


def self_test() -> None:
    """Deterministic checks covering T3.5 acceptance criteria P05, P06, P08."""
    # P08: no history vs >=3 comparable durations, queue, throttling, ceiling
    assert compute_checkpoints([]) == (300, 480, 600)
    assert compute_checkpoints([600, 600]) == (300, 480, 600)
    assert compute_checkpoints([600, 600, 600]) == (300, 510, 630)
    ev = next_observation(elapsed_s=20, observations_used=0, run_discovered=True, run_started=True, event_available=True)
    assert ev["action"] == "consume_event"
    disc = next_observation(elapsed_s=0, observations_used=0, run_discovered=False, run_started=False)
    assert disc["delay_s"] == 15
    queued = next_observation(elapsed_s=60, observations_used=1, run_discovered=True, run_started=False)
    assert queued["delay_s"] == MIN_REPEAT_INTERVAL_S
    throttled = next_observation(elapsed_s=60, observations_used=1, run_discovered=True, run_started=True, rate_limit_retry_after_s=300)
    assert throttled["delay_s"] == 300 and throttled["reason"] == "rate_limit_respected"
    over_obs = next_observation(elapsed_s=100, observations_used=MAX_OBSERVATIONS, run_discovered=True, run_started=True)
    assert over_obs["action"] == "stop_pending" and over_obs["ceiling_hit"] is True
    over_time = next_observation(elapsed_s=NORMAL_CI_CEILING_S, observations_used=3, run_discovered=True, run_started=True)
    assert over_time["action"] == "stop_pending" and over_time["state"] == "CI_PENDING"
    flatpak_ok = next_observation(elapsed_s=25 * 60, observations_used=3, run_discovered=True, run_started=True, workflow_kind="flatpak")
    assert flatpak_ok["action"] == "wait_and_check_once"

    # P05/P06: CI states, stale attempt, missing logs, known gaps vs new failure
    expected = {
        "repository": "kasiol67/revolution-drive",
        "event": "pull_request", "workflow": "tests.yml", "pr_number": 17,
        "pr_head_sha": "a" * 64,
        "tested_sha": "b" * 64,
        "run_id": 100,
        "attempt": 2,
    }
    base_obs = {
        **expected,
        "status": "completed",
        "receipt_verified": True,
        "jobs": {"Regression Tests": "success", "Release Readiness": "success", "Full regression": "success"},
    }
    assert classify_observation(base_obs, expected)["state"] == "CI_PASS"
    assert classify_observation(base_obs | {"receipt_verified": False}, expected)["state"] == "CI_UNVERIFIED"
    assert classify_observation(base_obs | {"attempt": 1}, expected)["state"] == "CI_STALE"
    assert classify_observation(base_obs | {"tested_sha": "c" * 64}, expected)["state"] == "CI_STALE"
    assert classify_observation(base_obs | {"artifacts_expired": True}, expected)["state"] == "CI_UNVERIFIED"
    assert classify_observation(base_obs | {"logs_missing": True}, expected)["state"] == "CI_UNVERIFIED"
    gap_obs = base_obs | {
        "jobs": {"Regression Tests": "success", "Release Readiness": "failure", "Full regression": "failure"},
        "only_known_coverage_gaps": True,
    }
    gap_res = classify_observation(gap_obs, expected)
    assert gap_res["state"] == "CI_KNOWN_COVERAGE_GAPS" and gap_res["merge_allowed"] is False
    new_gap_res = classify_observation(gap_obs | {"new_gap": True}, expected)
    assert new_gap_res["state"] == "CI_NEW_REGRESSION" and new_gap_res["merge_allowed"] is False
    cancel_obs = base_obs | {"jobs": {"Regression Tests": "success", "Release Readiness": "cancelled", "Full regression": "failure"}}
    assert classify_observation(cancel_obs, expected)["state"] == "CI_CANCELLED"
    infra_obs = base_obs | {
        "jobs": {"Regression Tests": "failure", "Release Readiness": "failure", "Full regression": "failure"},
        "infrastructure_failure": True,
    }
    assert classify_observation(infra_obs, expected)["state"] == "CI_INFRASTRUCTURE_FAILURE"

    # Reproduce all 3 audit failures explicitly (P06):
    # 1. Empty expected identity MUST NEVER return CI_PASS
    empty_exp = classify_observation({"status": "completed", "receipt_verified": True, "jobs": base_obs["jobs"]}, {})
    assert empty_exp["state"] == "CI_UNVERIFIED" and empty_exp["merge_allowed"] is False
    # 2. All green jobs with coverage_loss=True MUST NOT return CI_PASS
    cov_loss = classify_observation(base_obs | {"coverage_loss": True}, expected)
    assert cov_loss["state"] == "CI_NEW_REGRESSION" and cov_loss["merge_allowed"] is False
    # 3. Known gaps with receipt_verified=False MUST return CI_UNVERIFIED
    unv_gap = classify_observation(gap_obs | {"receipt_verified": False}, expected)
    assert unv_gap["state"] == "CI_UNVERIFIED" and unv_gap["merge_allowed"] is False

    import subprocess
    with tempfile.TemporaryDirectory() as tmp:
        def cli(snapshot, identity, state):
            root = Path(tmp)
            (root / "expected").write_text(json.dumps(identity))
            (root / "obs").write_text(json.dumps(snapshot))
            result = subprocess.run([sys.executable, "-IB", str(Path(__file__).absolute()), "classify",
                                     "--observation-json", str(root / "obs"), "--expected-json", str(root / "expected")],
                                    timeout=10, capture_output=True)
            assert result.returncode == (0 if state == "CI_PASS" else 2) and json.loads(result.stdout)["state"] == state

        cli(base_obs, expected, "CI_PASS")
        cli(gap_obs, expected, "CI_KNOWN_COVERAGE_GAPS")
        cli(dict(base_obs, only_known_coverage_gaps=True), expected, "CI_UNVERIFIED")
        cli(dict(gap_obs, jobs=gap_obs["jobs"] | {"Full regression": "success"}), expected, "CI_UNVERIFIED")
        for key in (*REQUIRED_IDENTITY_KEYS, "pr_number"):
            cli(dict(base_obs, **{key: "wrong"}), expected, "CI_STALE")
            cli(base_obs, {k: v for k, v in expected.items() if k != key}, "CI_UNVERIFIED")
        push = dict(expected, event="push", ref="refs/heads/dev", pr_number=None, tested_sha=expected["pr_head_sha"])
        for identity in (dict(expected, tested_sha=expected["pr_head_sha"]), dict(expected, pr_number=0),
                         dict(expected, workflow="flatpak-release.yml"), dict(expected, workflow="flatpak-preview.yml"),
                         dict(expected, tested_sha="c"*40), dict(push, ref="refs/heads/main"),
                         dict(push, event="workflow_dispatch"), dict(push, workflow="flatpak-release.yml")):
            cli(base_obs | identity, identity, "CI_UNVERIFIED")
        for flow, branch in (("flatpak-release.yml", "main"), ("flatpak-preview.yml", "dev")):
            dispatch = dict(push, workflow=flow, ref="refs/heads/" + branch, event="workflow_dispatch")
            cli(base_obs | dispatch, dispatch, "CI_UNVERIFIED")
            cli(dict(dispatch, status="queued"), dispatch, "CI_PENDING")
        cli(base_obs | push, push, "CI_PASS")
        cli(base_obs | push | {"pr_number": 17}, push, "CI_UNVERIFIED")
        cli(dict(base_obs, failed_assertion=True), expected, "CI_NEW_REGRESSION")

    # Persistent state & resume check (P08)
    with tempfile.TemporaryDirectory() as tmp:
        sp_path = Path(tmp) / "ci-wait-state.json"
        snapshot = dict(base_obs, status="queued")
        def observe(seconds, sample=snapshot, identity=expected, *options):
            (sp_path.parent / "obs").write_text(json.dumps(sample))
            (sp_path.parent / "expected").write_text(json.dumps(identity))
            return subprocess.run([sys.executable, "-IB", str(Path(__file__).absolute()), "record",
                                   "--observation-json", str(sp_path.parent / "obs"),
                                   "--expected-json", str(sp_path.parent / "expected"),
                                   "--elapsed-s", str(seconds), "--state-file", str(sp_path), *options],
                                  timeout=12, capture_output=True, text=True)
        normal = sp_path
        sp_path = normal.with_name("discovery.json")
        unbound = {k: v for k, v in expected.items() if k not in ("run_id", "attempt")}
        waiting = dict(status="pending")
        start = json.loads(observe(0, waiting, unbound).stdout)
        assert start["decision"]["delay_s"] == 15 and start["last_classification"]["state"] == "CI_PENDING"
        second = json.loads(observe(15, waiting, unbound).stdout)
        assert second["next_elapsed_s"] == 60 and second["observations_used"] == 2
        frozen = sp_path.read_bytes()
        for bad, identity in ((snapshot, dict(unbound, tested_sha="c"*64)),
                              (dict(snapshot, pr_number=18), unbound),
                              (dict(snapshot, attempt=None), unbound),
                              (dict(waiting, run_id=100), unbound),
                              (dict(waiting, status="completed"), unbound)):
            assert observe(60, bad, identity).returncode != 0 and sp_path.read_bytes() == frozen
        bound = json.loads(observe(60, snapshot, unbound).stdout)
        assert bound["expected"] == expected and bound["observations_used"] == 3 and len(bound["history"]) == 3
        assert bound["deadline_utc_s"] == start["deadline_utc_s"]
        done = json.loads(observe(180, base_obs).stdout)
        assert done["decision"]["state"] == "CI_PASS" and done["observations_used"] == 4
        frozen = sp_path.read_bytes()
        rerun = dict(expected, attempt=3)
        assert observe(181, snapshot | rerun, rerun).returncode != 0 and sp_path.read_bytes() == frozen
        queued = json.loads(observe(181, snapshot | rerun, rerun, "--rebind").stdout)
        assert queued["decision"]["state"] == "CI_PENDING" and queued["next_elapsed_s"] == 301
        assert queued["deadline_utc_s"] == start["deadline_utc_s"] and queued["observations_used"] == 5
        assert queued["archived_attempts"][0]["last_observation"] == base_obs and len(queued["history"]) == 1
        assert observe(182, snapshot | rerun, rerun).returncode != 0
        sp_path = normal.with_name("rate-limited.json")
        throttle = json.loads(observe(0, dict(base_obs, rate_limit_retry_after_s=240)).stdout)
        assert throttle["decision"]["state"] == "CI_PASS"
        assert observe(120, snapshot | rerun, rerun, "--rebind").returncode != 0
        assert json.loads(observe(240, snapshot | rerun, rerun, "--rebind").stdout)["observations_used"] == 2
        sp_path = normal
        first = json.loads(observe(0).stdout)
        assert first["observations_used"] == 1 and (sp_path.stat().st_mode & 0o777) == 0o600
        assert first["decision"]["delay_s"] == 120
        assert observe(10).returncode != 0
        second = json.loads(observe(120).stdout)
        assert second["observations_used"] == 2 and second["deadline_utc_s"] == first["deadline_utc_s"]
        new = dict(expected, attempt=3)
        assert observe(240, snapshot | new, new).returncode != 0
        current = json.loads(observe(240, snapshot | new, new, "--rebind").stdout)
        assert current["attempt_observations"] == 1 and current["observations_used"] == 3
        assert len(current["archived_attempts"][0]["history"]) == 2
        for elapsed in range(360, 1081, 120):
            current = record_observation(sp_path, snapshot | new, new, elapsed_s=elapsed)
        assert current["observations_used"] == 10 and current["decision"]["action"] == "stop_pending"
        blocked = json.loads(observe(1300, base_obs | new, new).stdout)
        assert blocked["observations_used"] == 10 and blocked["decision"]["state"] == "CI_PENDING"
        assert blocked["deadline_utc_s"] == first["deadline_utc_s"]
        final = json.loads(observe(1310, base_obs | new, new, "--event").stdout)
        assert final["observations_used"] == 10 and final["decision"]["state"] == "CI_PASS"
        assert final["decision"]["action"] == "verify_terminal_evidence"
        assert observe(1320, snapshot | new, new).returncode != 0


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description="Offline CI observation helper (T3.5).")
    sub = parser.add_subparsers(dest="cmd", required=True)
    sub.add_parser("self-test")
    p_cls = sub.add_parser("classify")
    p_cls.add_argument("--observation-json", required=True)
    p_cls.add_argument("--expected-json", required=True)
    p_rec = sub.add_parser("record")
    p_rec.add_argument("--state-file", required=True)
    p_rec.add_argument("--observation-json", required=True)
    p_rec.add_argument("--expected-json", required=True)
    p_rec.add_argument("--elapsed-s", type=float, required=True)
    p_rec.add_argument("--event", action="store_true")
    p_rec.add_argument("--rebind", action="store_true")
    p_st = sub.add_parser("status")
    p_st.add_argument("--state-file", required=True)
    args = parser.parse_args(argv)
    if args.cmd == "self-test":
        self_test()
        print(json.dumps({"ok": True, "command": "self-test"}))
        return 0
    if args.cmd == "classify":
        res = classify_observation(_read_json_nofollow(Path(args.observation_json)), _read_json_nofollow(Path(args.expected_json)))
        print(json.dumps(res, sort_keys=True))
        return 0 if res["state"] == "CI_PASS" else 2
    if args.cmd == "record":
        res = record_observation(
            Path(args.state_file),
            _read_json_nofollow(Path(args.observation_json)),
            _read_json_nofollow(Path(args.expected_json)),
            elapsed_s=args.elapsed_s, event=args.event, rebind=args.rebind,
        )
        print(json.dumps(res, sort_keys=True))
        return 0
    print(json.dumps(_read_json_nofollow(Path(args.state_file)), sort_keys=True))
    return 0


if __name__ == "__main__":
    sys.exit(main())
