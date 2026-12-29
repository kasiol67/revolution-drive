"""Shared durable task budget ledger, supervisor, recovery, owner grants, and legacy T2 upgrade (T3.4).

Reuses scripts/review_state.py atomic dirfd, O_NOFOLLOW, locking, and strict JSON primitives.
Never introduces a background daemon, parallel project DB, or publication authority.
"""
from __future__ import annotations

import argparse
import copy
import errno
import fcntl
import hashlib
import json
import math
import os
from pathlib import Path
import re
import signal
import stat
import subprocess as sp
import sys
import tempfile
import time

sys.path.insert(0, str(Path(__file__).resolve().parent))
import review_state as rs

LEDGER_FILE = "task-ledger.json"
RUNS_DIR = "runs"
LEDGER_SCHEMA = 1
WARN_75 = 0.75
WARN_90 = 0.90
LEGACY_ATTEMPT_LIMIT = 3
NORMAL_CI_CEILING_S = 1200.0
FLATPAK_CI_CEILING_S = 2700.0
MAX_LOG_BYTES = 4 * 1024 * 1024

SIZE_LIMITS = {
    "SMALL": {"max_units": 1, "active_minutes": 60.0, "local_test_minutes": 20.0, "local_starts": 12, "full_starts": 5},
    "MEDIUM": {"max_units": 3, "active_minutes": 120.0, "local_test_minutes": 40.0, "local_starts": 24, "full_starts": 8},
    "LARGE": {"max_units": 5, "active_minutes": 180.0, "local_test_minutes": 60.0, "local_starts": 36, "full_starts": 12},
}

GRANT_DECISIONS = ("GRANTED", "CUSTOM", "INSUFFICIENT", "REFUSED", "PAUSE_ONLY", "HANDOFF_NO_PUBLICATION")
GRANT_DELTA_KEYS = ("active_seconds", "local_test_seconds", "local_starts", "full_starts")
GRANT_ALLOWED_KEYS = frozenset({
    "grant_id",
    "task_id",
    "request_id",
    "issued_at_generation",
    "deltas",
    "decision",
    "approved_by",
    "reason",
    "at",
})
RESERVE_PURPOSES = ("discretionary", "final_candidate", "post_publication", "handoff", "owed_verification")
ALLOWED_FILE_MODES = frozenset({"100644", "100755"})
SAFE_CHILD_ENV_KEYS = frozenset({"PATH", "LANG", "LC_ALL", "LC_CTYPE", "TZ", "TERM", "TMPDIR"})
FORBIDDEN_CHILD_ENV_KEYS = frozenset({
    "LD_PRELOAD", "LD_LIBRARY_PATH", "LD_AUDIT", "PYTHONPATH", "PYTHONSTARTUP",
    "PYTHONHOME", "BASH_ENV", "ENV", "HOME", "XDG_STATE_HOME",
})
SECRET_ENV_SUBSTRINGS = ("TOKEN", "SECRET", "KEY", "PASSWD", "PASSWORD", "OAUTH", "CREDENTIAL", "COOKIE", "SESSION", "AUTH")
RUN_EVENT_OPS = frozenset({
    "open", "upgrade_t2", "reserve", "cancel_reservation", "write_intent", "freeze", "suspend_edit", "reclaim_edit",
    "launch", "launch_pid", "complete", "cause_attempt", "transfer", "release", "claim",
    "extension_request", "owner_grant", "pause_begin", "pause_end", "passive_ci_wait",
    "recover_partial", "close", "reconcile_extension", "account_time", "allocate", "verified_cycle", "verified_pilot", "redistribute", "repair_failed", "assign_grant", "publication_control",
    "assign_free", "owner_stop", "resume_wait", "chat_delivery", "transfer_consent", "transfer_revoke", "transfer_start", "transfer_done",
})


class LedgerError(ValueError):
    """Raised on corrupt, forked, stale, over-budget, or conflicting ledger transitions."""


def _require(cond: bool, msg: str) -> None:
    if not cond:
        raise LedgerError(msg)


def _s_to_ms(value: int | float, label: str = "seconds") -> int:
    _require(isinstance(value, (int, float)) and not isinstance(value, bool) and math.isfinite(value) and value >= 0,
             f"invalid {label}: expected finite non-negative number")
    return round(float(value) * 1000.0)


def _ms_to_s(ms: int) -> float:
    return round(ms / 1000.0, 3)


def _add_s(a: int | float, b: int | float) -> float:
    return _ms_to_s(_s_to_ms(a) + _s_to_ms(b))


def _sub_s_clamped(a: int | float, b: int | float) -> float:
    return _ms_to_s(max(0, _s_to_ms(a) - _s_to_ms(b)))


def _require_nonneg_int(val, label: str) -> int:
    _require(isinstance(val, int) and not isinstance(val, bool) and val >= 0, f"invalid {label}: expected non-negative int")
    return val


def _require_nonneg_sec(val, label: str) -> float:
    return _ms_to_s(_s_to_ms(val, label))


def _require_text(val, label: str, *, max_len: int = 1024, allow_empty: bool = False) -> str:
    _require(isinstance(val, str) and "\x00" not in val and len(val) <= max_len, f"invalid {label}")
    if not allow_empty:
        _require(bool(val.strip()), f"empty {label}")
    return val


def current_boot_id() -> str | None:
    try:
        text = Path("/proc/sys/kernel/random/boot_id").read_text(encoding="utf-8").strip()
        return text if re.fullmatch(r"[0-9a-f-]{36}", text) else None
    except OSError:
        return None


def read_process_starttime(pid: int) -> int | None:
    """Read /proc/<pid>/stat field 22 (starttime). Returns None if ESRCH; raises PermissionError on unknown."""
    if not isinstance(pid, int) or isinstance(pid, bool) or pid <= 0:
        return None
    try:
        raw = Path(f"/proc/{pid}/stat").read_text(encoding="utf-8")
    except FileNotFoundError:
        return None
    except OSError as exc:
        if exc.errno == errno.ESRCH:
            return None
        raise PermissionError(f"cannot inspect pid {pid}: {exc.strerror}") from None
    end_comm = raw.rfind(")")
    if end_comm < 0:
        return None
    fields = raw[end_comm + 2:].split()
    if len(fields) <= 19:
        return None
    try:
        return int(fields[19])
    except ValueError:
        return None


def check_worker_liveness(
    recorded_boot_id: str | None,
    recorded_pid: int | None,
    recorded_starttime: int | None,
    *,
    boot_id_fn=current_boot_id,
    starttime_fn=read_process_starttime,
) -> str:
    """Classify worker process as 'alive', 'defunct', or 'unknown' (handles reboot & PID reuse)."""
    if recorded_pid is None or recorded_starttime is None or not recorded_boot_id:
        return "unknown"
    live_boot = boot_id_fn()
    if live_boot is None:
        return "unknown"
    if live_boot != recorded_boot_id:
        return "defunct"
    try:
        live_start = starttime_fn(recorded_pid)
    except PermissionError:
        return "unknown"
    if live_start is None:
        return "defunct"
    if live_start != recorded_starttime:
        return "defunct"
    return "alive"


def _budget_warnings(used: int, reserved: int, limit: int, label: str) -> list[str]:
    if limit <= 0:
        return [f"{label}:invalid_limit"]
    total = used + reserved
    if total >= limit:
        return [f"{label}:ceiling_reached"]
    if total * 100 >= limit * 90:
        return [f"{label}:warn_90"]
    if total * 100 >= limit * 75:
        return [f"{label}:warn_75"]
    return []


def _base_limits_sec(size: str) -> dict[str, float | int]:
    base = SIZE_LIMITS[size]
    return {
        "active_seconds": _ms_to_s(_s_to_ms(base["active_minutes"] * 60.0)),
        "local_test_seconds": _ms_to_s(_s_to_ms(base["local_test_minutes"] * 60.0)),
        "local_starts": int(base["local_starts"]),
        "full_starts": int(base["full_starts"]),
    }


def _validate_grant_entry(entry: dict, *, task_id: str, max_generation: int) -> None:
    _require(isinstance(entry, dict), "grant entry must be an object")
    _require(set(entry) in (GRANT_ALLOWED_KEYS, GRANT_ALLOWED_KEYS | {"choice", "offer_sha256"}),
             "grant entry has unexpected or missing keys")
    if "choice" in entry:
        choice = entry["choice"]
        _require(isinstance(entry["offer_sha256"], str) and re.fullmatch(r"[a-f0-9]{64}", entry["offer_sha256"])
                 and (choice == "custom" or (type(choice) is int and 1 <= choice <= 4)), "invalid owner choice")
    rs.validate_id(entry["grant_id"], "grant_id")
    rs.validate_id(entry["request_id"], "request_id")
    _require(entry["task_id"] == task_id, "cross-task grant rejected")
    igen = _require_nonneg_int(entry["issued_at_generation"], "grant.issued_at_generation")
    _require(1 <= igen <= max_generation, "grant issued_at_generation out of range")
    decision = entry["decision"]
    _require(decision in GRANT_DECISIONS, f"invalid grant decision: {decision}")
    _require_text(entry["approved_by"], "grant.approved_by", max_len=128)
    _require_text(entry["reason"], "grant.reason", max_len=512)
    rs.validate_utc(entry["at"], "grant.at")
    deltas = entry["deltas"]
    _require(isinstance(deltas, dict), "grant.deltas must be an object")
    _require(set(deltas.keys()).issubset(GRANT_DELTA_KEYS), "grant.deltas contains unknown metric")
    positive = False
    for k, v in deltas.items():
        if k in ("local_starts", "full_starts"):
            iv = _require_nonneg_int(v, f"grant.deltas.{k}")
            positive = positive or iv > 0
        else:
            sv = _require_nonneg_sec(v, f"grant.deltas.{k}")
            positive = positive or _s_to_ms(sv) > 0
    if decision in ("GRANTED", "CUSTOM"):
        _require(positive, "granted or custom decision requires at least one positive delta")
    if decision in ("INSUFFICIENT", "REFUSED", "PAUSE_ONLY", "HANDOFF_NO_PUBLICATION"):
        _require(not positive, f"decision {decision} must not add capacity")


def _check_opening(ledger):
    events = ledger.get("events")
    _require(isinstance(events, list) and events and isinstance(events[0], dict)
             and events[0].get("op") == "open", "missing opening event")
    initial = events[0].get("detail")
    size = ledger.get("size")
    _require(isinstance(initial, dict) and type(initial.get("binding", True)) is bool
             and isinstance(size, str) and size in SIZE_LIMITS
             and initial.get("size") == size and initial.get("risk") == ledger.get("risk")
             and ledger.get("limits") == SIZE_LIMITS[size], "size, risk or limits differ from opening")


def binding_limit(ledger):
    """Old openings retain their approved limits. New ones opt in explicitly."""
    return ledger["events"][0]["detail"].get("binding", True)


def suspended_edit(ledger):
    last = next((e for e in reversed(ledger["events"]) if e["op"] in ("suspend_edit", "reclaim_edit")), None)
    return last["detail"] if last and last["op"] == "suspend_edit" else None


def transfer_event(ledger, edit):
    latest = next((e for e in reversed(ledger["events"]) if e["op"].startswith("transfer_")
                   and e["detail"]["edit"] == edit), None)
    return None if latest and latest["op"] == "transfer_revoke" else latest


def transfer_wait(ledger):
    pause = next((e for e in reversed(ledger["events"]) if e["op"] in ("pause_begin", "pause_end")), None)
    if pause and pause["op"] == "pause_begin":
        return pause["detail"].get("transfer")
    return None


def owner_stopped(ledger):
    if not ledger["paused"]:
        return False
    for event in reversed(ledger["events"]):
        if event["op"] == "owner_grant" and event["detail"]["decision"] == "PAUSE_ONLY":
            return True
        if event["op"] in ("pause_begin", "owner_stop"):
            return True
        if event["op"] == "pause_end":
            break
    request = ledger.get("pending_extension_request")
    return not request or request["resolved"]


def effective_limits(ledger: dict) -> dict[str, float | int]:
    """Derive effective limits strictly from immutable SIZE_LIMITS plus verified append-only grants."""
    _check_opening(ledger)
    base = _base_limits_sec(ledger["size"])
    acc_ms = {
        "active_seconds": _s_to_ms(base["active_seconds"]),
        "local_test_seconds": _s_to_ms(base["local_test_seconds"]),
    }
    acc_cnt = {
        "local_starts": int(base["local_starts"]),
        "full_starts": int(base["full_starts"]),
    }
    for g in ledger.get("grants") or []:
        if g["decision"] not in ("GRANTED", "CUSTOM"):
            continue
        deltas = g["deltas"]
        for k in ("active_seconds", "local_test_seconds"):
            if k in deltas:
                acc_ms[k] += _s_to_ms(deltas[k])
        for k in ("local_starts", "full_starts"):
            if k in deltas:
                acc_cnt[k] += int(deltas[k])
    return {
        "active_seconds": _ms_to_s(acc_ms["active_seconds"]),
        "local_test_seconds": _ms_to_s(acc_ms["local_test_seconds"]),
        "active_minutes": round(_ms_to_s(acc_ms["active_seconds"]) / 60.0, 4),
        "local_test_minutes": round(_ms_to_s(acc_ms["local_test_seconds"]) / 60.0, 4),
        "local_starts": acc_cnt["local_starts"],
        "full_starts": acc_cnt["full_starts"],
        "max_units": int(SIZE_LIMITS[ledger["size"]]["max_units"]),
    }


def _zero_seconds_usage() -> dict[str, float | int]:
    return {
        "active_seconds": 0.0,
        "local_test_seconds": 0.0,
        "local_starts": 0,
        "full_starts": 0,
        "passive_ci_seconds": 0.0,
        "owner_pause_seconds": 0.0,
    }


def _zero_reserve() -> dict[str, float | int]:
    return {
        "active_seconds": 0.0,
        "local_test_seconds": 0.0,
        "local_starts": 0,
        "full_starts": 0,
    }


def _normalize_reserve(raw: dict | None, *, movement=False) -> dict[str, float | int]:
    if raw is None:
        return _zero_reserve()
    _require(isinstance(raw, dict), "protected_reserve must be an object")
    allowed = {"active_seconds", "local_test_seconds", "active_minutes", "local_test_minutes", "local_starts", "full_starts"}
    _require(set(raw.keys()).issubset(allowed), "unknown key in protected_reserve")
    active_s = raw["active_seconds"] if "active_seconds" in raw else float(raw.get("active_minutes", 0.0)) * 60.0
    test_s = raw["local_test_seconds"] if "local_test_seconds" in raw else float(raw.get("local_test_minutes", 0.0)) * 60.0
    out = {
        "active_seconds": _require_nonneg_sec(active_s, "protected_reserve.active_seconds"),
        "local_test_seconds": _require_nonneg_sec(test_s, "protected_reserve.local_test_seconds"),
        "local_starts": _require_nonneg_int(raw.get("local_starts", 0), "protected_reserve.local_starts"),
        "full_starts": _require_nonneg_int(raw.get("full_starts", 0), "protected_reserve.full_starts"),
    }
    _require(out["full_starts"] <= out["local_starts"], "protected_reserve full_starts exceeds local_starts")
    # A transfer is a delta. Validate both resulting time allocations in
    # _move_capacity, including when only test seconds change hands.
    if not movement:
        _require(_s_to_ms(out["local_test_seconds"]) <= _s_to_ms(out["active_seconds"]),
                 "protected_reserve local_test_seconds exceeds active_seconds")
    return out


def _usage_view_minutes(section: dict) -> dict[str, float | int]:
    return {
        "active_minutes": round(_ms_to_s(_s_to_ms(section["active_seconds"])) / 60.0, 4),
        "local_test_minutes": round(_ms_to_s(_s_to_ms(section["local_test_seconds"])) / 60.0, 4),
        "local_starts": int(section["local_starts"]),
        "full_starts": int(section["full_starts"]),
    }


def _time_origin(ledger):
    if ledger.get("clock"):
        return ledger["clock"]
    # Recover the agreed anchor, including any intervening supervisor debits.
    events = ledger["events"]
    for i in range(len(events)-1, -1, -1):
        if events[i]["op"] != "reconcile_extension":
            continue
        origin = events[i]["detail"]
        spent = sum(_s_to_ms(_charged_seconds(e["detail"])) for e in events[i+1:] if e["op"] == "complete")
        return dict(boot_id=origin["boot_id"], monotonic=origin["anchor_monotonic"],
                    active_ms=_s_to_ms(ledger["usage"]["active_seconds"]) - spent,
                    excluded_ms=_excluded_ms(ledger))
    return None


def _excluded_ms(ledger):
    return sum(_s_to_ms(ledger["usage"][k]) for k in ("owner_pause_seconds", "passive_ci_seconds"))


def _offset_ms(events):
    for event in reversed(events):
        if event["op"] == "reconcile_extension":
            break
        if event["op"] == "complete" and "clock_charge" in event["detail"]:
            return event["detail"]["clock_charge"]["offset_ms"]
    return 0


def _worker_interval(launch, window, elapsed):
    start = _require_nonneg_int(window["start_ms"], "worker start")
    end = _require_nonneg_int(window["end_ms"], "worker end")
    execution = launch.get("execution") or {}
    _require(window["boot_id"] and window["boot_id"] == (launch["boot_id"] or execution.get("supervisor", {}).get("boot_id"))
             and start >= _s_to_ms(execution.get("started_monotonic", 0))
             and end - start == _s_to_ms(elapsed), "inconsistent worker measurement")
    return start, end


def _overlap_ms(windows, holds):
    """Measure the union of work inside excluded waits, independent of receipt order."""
    segments = sorted((max(a, c), min(b, d)) for a, b in windows for c, d in holds if a < d and c < b)
    total = right = 0
    for start, end in segments:
        total += max(0, end - max(start, right))
        right = max(right, end)
    return total


def _clock_charge(origin, usage, pauses, opened, workers, offset, observed, detail):
    """Compute one incremental charge at completion, or replay it from the event prefix."""
    now = _require_nonneg_int(observed, "completion observation")
    effective = now if opened is None else _s_to_ms(opened)
    excluded = sum(_s_to_ms(usage[k]) for k in ("owner_pause_seconds", "passive_ci_seconds")) - origin["excluded_ms"]
    elapsed = effective - _s_to_ms(origin["monotonic"])
    _require(now >= effective and elapsed >= excluded >= 0, "invalid completion clock")
    wall = origin["active_ms"] + elapsed - excluded
    recorded = _s_to_ms(usage["active_seconds"])
    window = detail.get("worker_clock")
    if window:
        _require(window["boot_id"] == origin["boot_id"] and window["end_ms"] <= now
                 and window["start_ms"] >= _s_to_ms(origin["monotonic"]), "worker outside task clock")
        holds = [(p["start_ms"], p["end_ms"]) for p in pauses if p.get("boot_id") == origin["boot_id"]]
        if opened is not None:
            holds.append((effective, now))
        added = _overlap_ms([*workers, (window["start_ms"], window["end_ms"])], holds) - _overlap_ms(workers, holds)
        required = max(recorded, wall + offset + added)
    else:
        # Missing measurement retains the conservative charge without guessing a worker interval.
        required = max(recorded + _s_to_ms(detail["active_seconds_spent"]), wall + offset)
    required = max(required, _s_to_ms(usage["local_test_seconds"]) + _s_to_ms(detail["test_seconds_spent"]))
    return dict(observed_ms=now, added_ms=required - recorded, offset_ms=required - wall)


def _charged_seconds(detail):
    if "clock_charge" in detail:
        return _ms_to_s(detail["clock_charge"]["added_ms"])
    return detail["active_seconds_spent"]


def _active_ms(ledger, *, now=None, boot=None):
    origin = _time_origin(ledger)
    recorded = _s_to_ms(ledger["usage"]["active_seconds"])
    if not origin or ledger["closed"]:
        return recorded
    boot = current_boot_id() if boot is None else boot
    _require(boot and origin["boot_id"] == boot, "active clock needs reconciliation after reboot")
    end = ledger["active_pause_monotonic"] if ledger["paused"] else (time.monotonic() if now is None else now)
    elapsed = _s_to_ms(end) - _s_to_ms(origin["monotonic"])
    excluded = _excluded_ms(ledger) - origin["excluded_ms"]
    _require(elapsed >= excluded >= 0, "active clock discontinuity")
    return max(recorded, origin["active_ms"] + elapsed - excluded + _offset_ms(ledger["events"]))


def _unused_id(used, name):
    """Choose a bounded, deterministic free name without changing existing records."""
    if name not in used:
        return name
    index = 1
    while f"{name}-{index}" in used:
        index += 1
    return f"{name}-{index}"


def _auto_event(ledger, name, *, pending=None):
    used = {event["event_id"] for event in ledger["events"]}
    if pending is not None:
        used.add(pending)
    return _unused_id(used, name)


def _clock_view(ledger, *, pending=None):
    """Project one clock sample onto a private copy. Never advance the reader's generation."""
    view = copy.deepcopy(ledger)
    _account_time(view, pending=pending)
    return view


def _account_time(ledger, *, pending=None):
    origin = _time_origin(ledger)
    if not origin or ledger["closed"]:
        return
    now = round(time.monotonic(), 3)
    accounted = _active_ms(ledger, now=now)
    delta = accounted - _s_to_ms(ledger["usage"]["active_seconds"])
    if delta or not ledger.get("clock"):
        uid = next((e["detail"]["unit_id"] for e in reversed(ledger["events"])
                    if e["op"] == "reserve" and e["detail"]["unit_id"] in ledger["units"]), None)
        detail = dict(origin=origin, observed_monotonic=now, added_ms=delta, active_ms=accounted, unit_id=uid)
        _append_event(ledger, event_id=_auto_event(ledger, "clock-" + str(ledger["seq"]+1), pending=pending),
                      op="account_time",
                      expected_generation=ledger["generation"], detail=detail)
        ledger["clock"] = dict(origin)
        ledger["usage"]["active_seconds"] = _ms_to_s(accounted)


def _protection(ledger, consume=None, *, estimate=None):
    """Allocate each outstanding gate once, including while its reservation is live."""
    original = ledger.get("protected_reserve") or _zero_reserve()
    reserve = dict(original)
    count = original["full_starts"]
    if not count:
        return reserve
    order = ("post_publication", "final_candidate")[:count]
    used = {}
    for ev in ledger["events"]:
        if ev["op"] == "reconcile_extension":
            used.clear()  # a new candidate obligation was explicitly funded
        if ev["op"] != "reserve":
            continue
        entry = ledger["reservations"].get(ev["detail"]["reservation_id"])
        if entry and entry["status"] != "cancelled" and entry["purpose"] in order:
            used.setdefault(entry["purpose"], entry)
    if consume in order:
        _require(consume not in used, "protected gate already allocated")
        used[consume] = dict(estimate, status="reserved") if estimate else None
    for entry in used.values():
        # A legacy, cancellable unit-funded gate already reduces the unit balance.
        # Its protection must not become available for a second allocation.
        if entry and entry["status"] == "reserved" and entry.get("unit_id") is not None:
            continue
        reserve["local_starts"] -= 1
        reserve["full_starts"] -= 1
        # The post-publication gate retains handoff and CI time in addition to its test.
        seconds = _ms_to_s(_s_to_ms(original["local_test_seconds"]) // count)
        for key, held in (("local_test_seconds", "test_seconds"), ("active_seconds", "active_seconds")):
            covered = seconds
            if entry and entry["status"] in ("reserved", "launched"):
                covered = min(seconds, entry[held])
            reserve[key] = _sub_s_clamped(reserve[key], covered)
    return reserve


def evaluate_budget(ledger: dict) -> dict:
    """Compute exact remaining/usable capacity and 75%/90%/ceiling warnings across effective caps."""
    eff = effective_limits(ledger)
    usage = ledger["usage"]
    reserved = ledger["reserved"]
    prot = _protection(ledger)
    warnings: list[str] = []
    remaining_s: dict[str, float | int] = {}
    usable_s: dict[str, float | int] = {}
    for key in ("active_seconds", "local_test_seconds"):
        lim_ms = _s_to_ms(eff[key])
        u_ms = _s_to_ms(usage[key])
        r_ms = _s_to_ms(reserved[key])
        p_ms = _s_to_ms(prot[key])
        remaining_s[key] = _ms_to_s(lim_ms - u_ms - r_ms)
        usable_s[key] = _ms_to_s(lim_ms - u_ms - r_ms - p_ms)
        label = "active_minutes" if key == "active_seconds" else "local_test_minutes"
        warnings.extend(_budget_warnings(u_ms, r_ms, lim_ms, label))
        if u_ms + r_ms + p_ms > lim_ms:
            warnings.append(f"{label}:protected_reserve_invaded")
    for key in ("local_starts", "full_starts"):
        lim_i = int(eff[key])
        u_i = int(usage[key])
        r_i = int(reserved[key])
        p_i = int(prot[key])
        remaining_s[key] = lim_i - u_i - r_i
        usable_s[key] = lim_i - u_i - r_i - p_i
        warnings.extend(_budget_warnings(u_i, r_i, lim_i, key))
        if u_i + r_i + p_i > lim_i:
            warnings.append(f"{key}:protected_reserve_invaded")
    remaining = {
        "active_minutes": round(remaining_s["active_seconds"] / 60.0, 4),
        "local_test_minutes": round(remaining_s["local_test_seconds"] / 60.0, 4),
        "active_seconds": remaining_s["active_seconds"],
        "local_test_seconds": remaining_s["local_test_seconds"],
        "local_starts": remaining_s["local_starts"],
        "full_starts": remaining_s["full_starts"],
    }
    usable = {
        "active_minutes": round(usable_s["active_seconds"] / 60.0, 4),
        "local_test_minutes": round(usable_s["local_test_seconds"] / 60.0, 4),
        "active_seconds": usable_s["active_seconds"],
        "local_test_seconds": usable_s["local_test_seconds"],
        "local_starts": usable_s["local_starts"],
        "full_starts": usable_s["full_starts"],
    }
    if not binding_limit(ledger):
        warnings.clear()
    allocated = {key: 0 for key in GRANT_DELTA_KEYS}
    for uid, unit in ledger["units"].items():
        if not unit["closed"]:
            for key, value in unit_balance(ledger, uid, sampled=True).items():
                allocated[key] += _metric_units(key, value)
    free = {k: max(0, _metric_units(k, max(0, usable[k])) - v) for k, v in allocated.items()}
    for amounts in (allocated, free):
        for k in ("active_seconds", "local_test_seconds"):
            amounts[k] = _ms_to_s(amounts[k])
    at_ceiling = any(w.endswith(":ceiling_reached") for w in warnings)
    reserve_invaded = any(w.endswith(":protected_reserve_invaded") for w in warnings)
    return {
        "size": ledger["size"],
        "base_limits": copy.deepcopy(SIZE_LIMITS[ledger["size"]]),
        "limits": eff,
        "usage": {
            **_usage_view_minutes(usage),
            "active_seconds": usage["active_seconds"],
            "local_test_seconds": usage["local_test_seconds"],
            "passive_ci_seconds": usage.get("passive_ci_seconds", 0.0),
            "owner_pause_seconds": usage.get("owner_pause_seconds", 0.0),
        },
        "reserved": {
            **_usage_view_minutes(reserved),
            "active_seconds": reserved["active_seconds"],
            "local_test_seconds": reserved["local_test_seconds"],
        },
        "protected_reserve": {
            **_usage_view_minutes(prot),
            "active_seconds": prot["active_seconds"],
            "local_test_seconds": prot["local_test_seconds"],
        },
        "remaining": remaining,
        "usable": usable,
        "binding": binding_limit(ledger),
        "allocated": allocated,
        "free": free if binding_limit(ledger) else None,
        "owner_stop": owner_stopped(ledger),
        "warnings": warnings,
        "at_ceiling": at_ceiling,
        "reserve_invaded": reserve_invaded,
        "prioritize_close": any(w.endswith((":warn_90", ":ceiling_reached", ":protected_reserve_invaded")) for w in warnings),
        "grants_count": len(ledger.get("grants") or []),
        "paused": bool(ledger.get("paused")),
        "pending_extension_request": copy.deepcopy(ledger.get("pending_extension_request")),
    }


def _check_sec_or_min(sec_val, min_val, label: str) -> float:
    if sec_val is not None and min_val is not None:
        raise LedgerError(f"specify either {label}_seconds or {label}_minutes, not both")
    if sec_val is not None:
        return _require_nonneg_sec(sec_val, f"{label}_seconds")
    if min_val is not None:
        _require(isinstance(min_val, (int, float)) and not isinstance(min_val, bool) and math.isfinite(min_val) and min_val >= 0,
                 f"invalid {label}_minutes")
        return _require_nonneg_sec(float(min_val) * 60.0, f"{label}_minutes")
    return 0.0


def _gate_reserve(raw):
    reserve = _normalize_reserve(raw)
    gates = reserve["full_starts"]
    _require(gates >= 2 and _s_to_ms(reserve["local_test_seconds"]) >= gates
             and _s_to_ms(reserve["active_seconds"]) > _s_to_ms(reserve["local_test_seconds"]),
             "fund both FULL gates, their test time and additional handoff time")
    return reserve


def new_ledger(
    *,
    task_id: str,
    size: str,
    risk: str,
    base_commit: str,
    base_tree: str,
    client: str,
    writer_id: str,
    units: list[dict] | None = None,
    protected_reserve: dict | None = None,
    now: str | None = None,
    start_clock: bool = False,
    binding: bool = False,
) -> dict:
    task_id = rs.validate_task_id(task_id)
    _require(size in SIZE_LIMITS, f"invalid size: {size}")
    _require(risk in ("LOW", "MEDIUM", "HIGH"), f"invalid risk: {risk}")
    _require(client in ("codex", "antigravity"), f"invalid client: {client}")
    writer_id = rs.validate_id(writer_id, "writer")
    _require(isinstance(base_commit, str) and re.fullmatch(r"[0-9a-f]{40}|[0-9a-f]{64}", base_commit), "invalid base_commit")
    _require(isinstance(base_tree, str) and re.fullmatch(r"[0-9a-f]{40}|[0-9a-f]{64}", base_tree), "invalid base_tree")
    limits = copy.deepcopy(SIZE_LIMITS[size])
    ts = now or rs.utc_now()
    unit_map: dict[str, dict] = {}
    if units:
        _require(binding, "unit caps require an explicit limit")
        _require(len(units) <= limits["max_units"], "too many units for task size")
        for u in units:
            uid = rs.validate_id(u["id"], "unit id")
            _require(uid not in unit_map, f"duplicate unit id: {uid}")
            a_s = _check_sec_or_min(u.get("active_seconds"), u.get("active_minutes"), "unit.active")
            t_s = _check_sec_or_min(u.get("local_test_seconds"), u.get("local_test_minutes"), "unit.local_test")
            ls = _require_nonneg_int(u.get("local_starts", 0), "unit.local_starts")
            fs = _require_nonneg_int(u.get("full_starts", 0), "unit.full_starts")
            _require(fs <= ls, "unit full_starts exceeds local_starts")
            _require(_s_to_ms(t_s) <= _s_to_ms(a_s), "unit local_test_seconds exceeds active_seconds")
            unit_map[uid] = {
                "id": uid,
                "active_seconds_alloc": a_s,
                "local_test_seconds_alloc": t_s,
                "active_minutes_alloc": round(a_s / 60.0, 4),
                "local_test_minutes_alloc": round(t_s / 60.0, 4),
                "local_starts_alloc": ls,
                "full_starts_alloc": fs,
                "returned": False,
                "closed": False,
            }
    if protected_reserve is None:
        # Two conservative 390 s FULL estimates, plus 510 s for handoff and CI.
        protected_reserve = dict(local_starts=2, full_starts=2, active_seconds=1290, local_test_seconds=780)
    protected = _gate_reserve(protected_reserve)
    if units:
        for key in GRANT_DELTA_KEYS:
            _require(sum(_metric_units(key, u[key + "_alloc"]) for u in unit_map.values())
                     + _metric_units(key, protected[key]) <= _metric_units(key, _base_limits_sec(size)[key]),
                     "unit allocations overlap protected capacity")
    opening = dict(size=size, risk=risk, binding=binding, protected_reserve=copy.deepcopy(protected))
    if units:
        opening["initial_units"] = copy.deepcopy(unit_map)
    if start_clock:
        opening["clock"] = dict(boot_id=current_boot_id(), monotonic=round(time.monotonic(), 3),
                                active_ms=0, excluded_ms=0)
        _require(opening["clock"]["boot_id"], "cannot establish opening clock")
    return {
        **({"clock": dict(opening["clock"])} if start_clock else {}),
        "schema_version": LEDGER_SCHEMA,
        "task_id": task_id,
        "size": size,
        "risk": risk,
        "base_commit": base_commit,
        "base_tree": base_tree,
        "generation": 1,
        "seq": 1,
        "limits": limits,
        "grants": [],
        "protected_reserve": protected,
        "usage": _zero_seconds_usage(),
        "reserved": _zero_reserve(),
        "units": unit_map,
        "pool_credit": _zero_reserve(),
        "transfers": {},
        "reservations": {},
        "write_intents": {},
        "candidates": {},
        "launches": {},
        "causes": {},
        "pauses": [],
        "passive_ci_waits": [],
        "pending_handoff": None,
        "pending_extension_request": None,
        "legacy_refs": None,
        "writer_history": [{"client": client, "id": writer_id}],
        "writer": {
            "client": client,
            "id": writer_id,
            "active": True,
            "boot_id": current_boot_id(),
            "pid": os.getpid(),
            "starttime": read_process_starttime(os.getpid()),
        },
        "paused": False,
        "active_pause_started_at": None,
        "active_pause_monotonic": None,
        "active_pause_boot_id": None,
        "closed": False,
        "publication_authority": False,
        "events": [
            {
                "seq": 1,
                "event_id": "init-1",
                "op": "open",
                "at": ts,
                "client": client,
                "writer": writer_id,
                "detail": opening,
            }
        ],
    }


def _verify_projection(doc):
    """Check durable totals against append-only sources, including legacy imports."""
    spent = dict.fromkeys((*GRANT_DELTA_KEYS, "owner_pause_seconds", "passive_ci_seconds"), 0)
    held = dict.fromkeys(GRANT_DELTA_KEYS, 0)
    reservations = {}
    intents, frozen, causes = {}, {}, {}
    verified = {}
    comparison_debits = {}
    launched = {}
    paused = False
    pauses = []
    opened_at = pause_clock = None
    workers, offset = [], 0
    request = None
    aliases = {}
    allocated = None
    credits = {}
    suspended = None
    transfers = {}
    consent_ids = set()
    protected = origin = None
    expected_gen = len(doc["events"])
    prior_ids = set()
    for event in doc["events"]:
        op, d = event["op"], event["detail"]
        if op == "open":
            _require(event["seq"] == 1, "unexpected opening event")
            protected = d.get("protected_reserve")
            origin = d.get("clock")
            allocated = copy.deepcopy(d.get("initial_units"))
        elif op == "allocate":
            _require(allocated is None, "duplicate allocation")
            allocated = copy.deepcopy(d)
        elif op == "owner_grant" and allocated is not None and d["decision"] in ("GRANTED", "CUSTOM"):
            credits[d["grant_id"]] = d
        elif op == "assign_free":
            _require(allocated and not paused and binding_limit(doc), "unexpected parent allocation")
            prefix = doc["events"][:event["seq"]-1]
            held_now = _zero_reserve()
            for item in reservations.values():
                if item["status"] in ("reserved", "launched"):
                    for k, source in (("active_seconds", "active_seconds"), ("local_test_seconds", "test_seconds")):
                        held_now[k] = _add_s(held_now[k], item[source])
                if item["status"] == "reserved":
                    held_now["local_starts"] += 1
                    held_now["full_starts"] += item["full_inc"]
            prior = dict(doc, events=prefix, usage=spent, reserved=held_now, reservations=reservations,
                         protected_reserve=protected, units=allocated, paused=False,
                         grants=[e["detail"] for e in prefix if e["op"] == "owner_grant"],
                         launches={k: doc["launches"][k] for k in launched})
            _require(evaluate_budget(prior)["free"] == d["free"], "changed parent headroom")
            _increase_allocations(allocated, d["amounts"], d["free"])
            _check_pairs(prior, d["amounts"])
        elif op == "assign_grant":
            grant = credits.pop(d["grant_id"], None)
            _require(allocated and grant, "grant already distributed or unavailable at allocation")
            _assign_resources(allocated, grant, d["starts"])
        elif op == "redistribute":
            _require(allocated is not None, "missing source allocation")
            _move_capacity(allocated, d)
        elif op == "transfer" and allocated is not None:
            unit = allocated[d["from_unit"]]
            _require(not unit["returned"], "repeated return")
            unit["closed"] = unit["returned"] = True
        elif op == "upgrade_t2":
            expected_gen += d["legacy_generation"] - 1
            origin = d.get("clock", origin)
            for cid, attempts in d.get("attempt_streaks", {}).items():
                causes[cid] = dict(attempts=attempts, resolved=False, stop_required=attempts >= LEGACY_ATTEMPT_LIMIT)
            for key, source in zip(GRANT_DELTA_KEYS, ("active_seconds", "test_seconds", "local_starts", "full_starts")):
                spent[key] += d["imported_" + source]
        elif op == "reserve":
            rid = d["reservation_id"]
            _require(rid not in reservations, "duplicate reservation")
            if "for_edit" in d:
                edit = d["for_edit"]
                parent = reservations[edit]
                _require(edit in frozen and parent["status"] == "completed" and d["level"] == "FULL"
                         and d["purpose"] == "owed_verification" and d["cause_id"] == parent["cause_id"]
                         and d["unit_id"] == parent["unit_id"], "invalid replacement")
            if "for_control" in d:
                _control_retry(reservations, doc["launches"], d)
            if "pilot" in d:
                _check_archived_reservation(doc, d, reservations, doc["events"][:event["seq"] - 1])
            reservations[rid] = dict(d, status="reserved")
        elif op == "write_intent":
            key = d["intent_id"]
            _require(key not in intents and key == d["reservation_id"] and reservations[key]["status"] == "reserved"
                     and reservations[key]["level"] == "FULL", "invalid intent history")
            _check_booking(reservations[key], reservations, doc["events"][event["seq"] - 2], d.get("repair_id"))
            intents[key] = dict(d, status="open")
        elif op in ("suspend_edit", "reclaim_edit"):
            key = d["edit"]
            rs.validate_oid(d["image"], "sha256", "suspended checkout")
            _require(key in intents and key not in frozen and key not in transfers
                     and reservations[key]["status"] == "reserved", "invalid suspension")
            if op == "suspend_edit":
                _require(paused and suspended is None, "invalid release")
                suspended = d
            else:
                _require(not paused and suspended == d, "wrong reclaimed checkout")
                suspended = None
        elif op.startswith("transfer_"):
            _require(suspended is None, "reclaim original before transfer")
            edit = d["edit"]
            _require(edit in intents and edit not in frozen and not paused and d["task"] == doc["task_id"]
                     and d["cause"] == intents[edit]["cause_id"] and d["base"] == doc["base_commit"],
                     "unbound transfer history")
            if op == "transfer_consent":
                _require(edit not in transfers and d["approval"] not in consent_ids, "duplicate permission")
                consent_ids.add(d["approval"])
            elif op == "transfer_revoke":
                _require(transfers.pop(edit, None) == ("transfer_consent", d), "cannot revoke a started transfer")
            else:
                previous = "transfer_consent" if op == "transfer_start" else "transfer_start"
                _require(transfers.get(edit) == (previous, d), "wrong transfer sequence")
            if op != "transfer_revoke":
                transfers[edit] = (op, d)
        elif op == "freeze":
            _require(suspended is None, "freeze while suspended")
            key = d["candidate_id"]
            if key in transfers:
                stage, terms = transfers[key]
                _require(stage == "transfer_done" and terms["digest"] == d["candidate_digest"],
                         "unsettled transfer or wrong digest")
            _require(key not in frozen and key in intents and key == d["reservation_id"]
                     and reservations[key]["status"] == "reserved", "invalid freeze history")
            frozen[key] = d
        elif op == "cancel_reservation":
            r = reservations[d["reservation_id"]]
            _require(r["status"] == "reserved", "invalid cancellation")
            r.update(status="cancelled", cancel_reason=d["reason"])
        elif op == "launch":
            rid = d["reservation_id"]
            r = reservations[rid]
            _require(r["status"] == "reserved" and r["level"] == d["level"], "invalid launch")
            _check_archived_execution(doc, r, d)
            _control_binding(doc["launches"], r, d)
            r["status"] = "launched"
            spent["local_starts"] += 1
            spent["full_starts"] += r["full_inc"]
            _require(d["launch_id"] not in launched, "duplicate launch")
            edit = r.get("for_edit", rid)
            if edit in intents:
                _require(frozen[edit]["candidate_digest"] == d["candidate_digest"] and rid == d["launch_id"],
                         "unfrozen launch")
            launched[d["launch_id"]] = rid
            current = doc["launches"][d["launch_id"]]
            _require(all(d.get(k) == current.get(k) for k in ("reservation_id", "candidate_digest", "execution", "level")),
                     "launch drift")
        elif op == "complete":
            r = reservations[launched[d["launch_id"]]]
            _require(r["status"] == "launched", "duplicate completion")
            r["status"] = "completed"
            current = doc["launches"][d["launch_id"]]
            _require(all(d[k] == current[k] for k in ("report_sha256", "outcome")), "completion drift")
            window = d.get("worker_clock")
            _require(window == current.get("worker_clock"), "worker timing drift")
            if (current.get("execution") or {}).get("measure_worker") and current["outcome"] != "INTERRUPTED":
                _require(window, "missing measured worker interval")
            if window:
                _worker_interval(current, window, d["test_seconds_spent"])
            if "clock_charge" in d:
                charge = _clock_charge(origin, spent, pauses, pause_clock["monotonic_s"] if pause_clock else None,
                                       workers, offset, d["clock_charge"]["observed_ms"], d)
                _require(charge == d["clock_charge"], "invalid completion cost")
                offset = charge["offset_ms"]
                if window:
                    workers.append((window["start_ms"], window["end_ms"]))
            else:
                _require(not (origin and (current.get("execution") or {}).get("measure_worker")),
                         "missing clock charge")
            spent["local_test_seconds"] = _add_s(spent["local_test_seconds"], d["test_seconds_spent"])
            spent["active_seconds"] = _add_s(spent["active_seconds"], _charged_seconds(d))
        elif op in ("verified_cycle", "verified_pilot", "publication_control"):
            run = d["launch"]
            post = reservations[launched[run]]["purpose"] == "post_publication"
            _require(post == (op == "publication_control") and
                     ("pilot" in reservations[launched[run]]) == (op == "verified_pilot"),
                     "wrong FULL evidence category")
            if post:
                execution = doc["launches"][run]["execution"]
                bound = execution["publication"]
                _require(bound["proof_sha256"] == d["proof_sha256"] and d["head"] == execution["head"] == bound["head"]
                         and bound["parent"] == doc["base_commit"] and bound["task"] == doc["task_id"]
                         and bound["digest"] == doc["launches"][run]["candidate_digest"]
                         and bound["ci_required"] is True and bound["publication_authorized"] is False,
                         "invalid control link")
            job = doc["launches"][run]
            _require(run not in verified and reservations[launched[run]]["status"] == "completed"
                     and job["level"] == "FULL" and job["status"] == "completed"
                     and job["report_sha256"] and job["report_sha256"] == d["report_sha256"]
                     and d["regression"] in ("PASS", "FAIL") and job["outcome"] in ("PASS", "COVERAGE_GAP", "FAIL")
                     and (d["regression"] == "FAIL" or job["outcome"] != "FAIL"), "invalid FULL settlement")
            _require(all(re.fullmatch(r"[a-f0-9]{64}", d[k])
                         for k in ("receipt_sha256", "summary_sha256", "plan_id")), "incomplete FULL evidence")
            # Old unbound completions remain chargeable. New settlements
            # must keep the selector identity stored in the launch event.
            execution = job.get("execution") or {}
            _require("plan_id" not in execution or execution["plan_id"] == d["plan_id"], "FULL launch plan drift")
            verified[run] = d["regression"]
            source = reservations[launched[run]]
            edit = source.get("for_edit", launched[run])
            if (not post and d["regression"] == "FAIL" and job["outcome"] != "FAIL"
                    and intents.get(edit, {}).get("cycle_required")):
                comparison_debits[_unused_id(prior_ids | {event["event_id"]}, "failed-" + run)] = source["cause_id"]
        elif op == "repair_failed":
            edit, key = d["edit"], d["launch"]
            parent = reservations[edit]
            probe = doc["launches"][key]
            _require(parent["status"] == "reserved" and parent["level"] == "FULL"
                     and probe["level"] == "TARGETED" and probe["reservation_id"] == key
                     and reservations[key]["status"] == "completed" and d["terminal_full_required"] is True
                     and doc["write_intents"][edit]["reservation_id"] == edit
                     and probe["status"] == "completed" and probe["outcome"] == d["verdict"] == "FAIL"
                     and probe["report_sha256"] == d["report"] and probe["execution"]["plan_id"] == d["plan_id"]
                     and probe["candidate_digest"] == d["candidate"] == doc["candidates"][edit]["candidate_digest"]
                     and reservations[key]["cause_id"] == parent["cause_id"] and d["failed"],
                     "invalid failed correction evidence")
        elif op == "account_time":
            if origin is None:
                origin = d["origin"]  # Earlier ledgers recorded their first origin here.
            _require(origin == d["origin"], "active clock origin changed")
            spent["active_seconds"] = _add_s(spent["active_seconds"], _ms_to_s(d["added_ms"]))
            _require(_s_to_ms(spent["active_seconds"]) == d["active_ms"], "clock mismatch")
        elif op in ("pause_begin", "extension_request"):
            if op == "pause_begin" or not paused:
                opened_at = event["at"]
                pause_clock = d if op == "pause_begin" else d.get("pause_clock")
            paused = True
            if op == "extension_request":
                request = d
        elif op == "owner_stop":
            _require(paused and (request or (pause_clock and pause_clock.get("transfer"))) and (not pause_clock or
                     all(d["stop_anchor"][k] == pause_clock[k] for k in ("monotonic_s", "boot_id"))),
                     "unbound owner stop")
            pause_clock = dict(pause_clock or {}, **d["stop_anchor"])
        elif op == "pause_end":
            _require(paused, "orphan pause end")
            if "legacy_clock" in d:
                payment = doc["events"][event["seq"] - 2]
                legacy = d["legacy_clock"]
                _require(pause_clock is None and request and "pause_clock" not in request
                         and legacy["request_id"] == request["request_id"] and opened_at == request["requested_at"]
                         and payment["op"] == "owner_grant" and payment["detail"]["request_id"] == legacy["request_id"]
                         and payment["detail"]["decision"] in ("GRANTED", "CUSTOM")
                         and event["event_id"] == _unused_id(prior_ids, "paid-" + payment["detail"]["grant_id"])
                         and "end_ms" in d, "unbound legacy pause measurement")
                pause_clock = legacy
            if "end_ms" in d:
                _require(pause_clock and d["boot_id"] == pause_clock["boot_id"] and d["boot_id"]
                         and d["start_ms"] == _s_to_ms(pause_clock["monotonic_s"])
                         and d["end_ms"] - d["start_ms"] == _s_to_ms(d["duration_seconds"]),
                         "pause measurement differs from opening")
            pauses.append(dict(started_at=opened_at, **d))
            paused = False
            opened_at = pause_clock = None
            spent["owner_pause_seconds"] = _add_s(spent["owner_pause_seconds"], d["duration_seconds"])
        elif op == "passive_ci_wait":
            spent["passive_ci_seconds"] = _add_s(spent["passive_ci_seconds"], d["duration_seconds"])
        elif op == "cause_attempt":
            cid = d["cause_id"]
            _require(cid not in aliases and isinstance(d["resolved"], bool), "ambiguous cause")
            if event["event_id"] in comparison_debits:
                _require(not d["resolved"] and cid == comparison_debits.pop(event["event_id"]),
                         "wrong comparison debit")
            if d["resolved"] and any(i.get("cycle_required") for i in intents.values()):
                proof = d.get("proof_launch")
                _require(verified.get(proof) == "PASS" and "pilot" not in reservations[launched[proof]]
                         and reservations[launched[proof]].get("cause_id") == cid
                         and reservations[launched[proof]]["purpose"] != "post_publication",
                         "missing settled resolution")
            alias = d.get("alias")
            if alias:
                _require(alias != cid and alias not in causes and aliases.get(alias, cid) == cid,
                         "conflicting cause identity")
                aliases[alias] = cid
            attempts = causes.get(cid, {}).get("attempts", 0) + int(not d["resolved"])
            legacy = "continuous" not in d
            _require(legacy or d["continuous"] is True, "unknown attempt policy")
            if legacy and d["resolved"]:
                attempts = 0
            causes[cid] = dict(attempts=attempts, resolved=d["resolved"],
                               stop_required=legacy and attempts >= LEGACY_ATTEMPT_LIMIT)
        elif op == "reconcile_extension":
            workers, offset = [], 0
            for k, v in d["charges"].items():
                spent[k] = _add_s(spent[k], v) if k.endswith("_seconds") else spent[k] + v
            request = d["request"]
            protected = d["protected_reserve"]
            origin = dict(boot_id=d["boot_id"], monotonic=d["anchor_monotonic"],
                          active_ms=_s_to_ms(spent["active_seconds"]),
                          excluded_ms=sum(_s_to_ms(spent[k]) for k in ("owner_pause_seconds", "passive_ci_seconds")))
        prior_ids.add(event["event_id"])
    _require(not comparison_debits, "missing comparison debit")
    if origin is not None:
        _require(origin == doc.get("clock"), "missing or altered active clock")
    if protected is not None:
        _require(protected == doc["protected_reserve"], "protected gates differ from history")
    for r in reservations.values():
        if r["status"] in ("reserved", "launched"):
            held["active_seconds"] = _add_s(held["active_seconds"], r["active_seconds"])
            held["local_test_seconds"] = _add_s(held["local_test_seconds"], r["test_seconds"])
        if r["status"] == "reserved":
            held["local_starts"] += 1
            held["full_starts"] += r["full_inc"]
    _require(allocated is None or allocated == doc["units"], "unit allocation drift")
    for key, entry in reservations.items():
        if "pilot" in entry:
            _require(entry["status"] == "completed" and key in verified and key not in intents,
                     "unsettled historical measurement")
    _require(expected_gen == doc["generation"] and aliases == doc.get("aliases", {}), "ledger identity mismatch")
    _require(reservations == doc["reservations"] and set(launched) == set(doc["launches"]), "reservation drift")
    _require(intents == doc["write_intents"] and frozen == doc["candidates"], "frozen obligation drift")
    _require(causes == doc["causes"], "correction history mismatch")
    for key, rid in launched.items():
        job = doc["launches"][key]
        expected = ("running" if reservations[rid]["status"] == "launched" else
                    "interrupted" if job["outcome"] == "INTERRUPTED" else "completed")
        _require(job["launch_id"] == key and job["status"] == expected, "worker status mismatch")
    _require(spent == doc["usage"] and held == doc["reserved"], "accounting mismatch")
    _require(doc["paused"] is paused, "pause state differs from history")
    _require(doc["pauses"] == pauses and doc["active_pause_started_at"] == opened_at, "pause history drift")
    if pause_clock:
        _require(doc["active_pause_monotonic"] == pause_clock["monotonic_s"]
                 and doc["active_pause_boot_id"] == pause_clock["boot_id"], "owner pause anchor changed")
    if not paused:
        _require(doc["active_pause_monotonic"] is None and doc["active_pause_boot_id"] is None, "stale pause anchor")
    pending = doc.get("pending_extension_request")
    if request:
        if "proposal" in request or (pending and "proposal" in pending):
            _require(pending and dict(pending, resolved=False) == request and request["resolved"] is False,
                     "altered owner proposal")
            _proposal(request["proposal"], request["minimum_deltas"])
        _require(pending and pending["request_id"] == request["request_id"]
                 and pending["minimum_deltas"] == request["minimum_deltas"], "request drift")
        decisions = [g for g in doc["grants"] if g["request_id"] == request["request_id"]
                     and g["decision"] in ("GRANTED", "CUSTOM")]
        paid = bool(decisions) and all(sum(_s_to_ms(g["deltas"].get(k, 0)) for g in decisions) >= _s_to_ms(v)
                                       for k, v in request["minimum_deltas"].items())
        _require(pending["resolved"] == paid and (paused or paid), "unresolved request outside owner pause")
    else:
        _require(not pending, "unrecorded request")


def _validate_ledger(doc: dict, *, durable=True) -> None:
    _require(isinstance(doc, dict), "ledger must be an object")
    _require(doc.get("schema_version") == LEDGER_SCHEMA, "unsupported ledger schema")
    task_id = rs.validate_task_id(doc.get("task_id", ""))
    size = doc.get("size")
    _require(size in SIZE_LIMITS, "invalid ledger size")
    _require(doc.get("risk") in ("LOW", "MEDIUM", "HIGH"), "invalid ledger risk")
    _require(doc.get("publication_authority") is False, "ledger must not grant publication authority")
    gen = _require_nonneg_int(doc.get("generation"), "generation")
    _require(gen >= 1, "invalid generation")
    _require(isinstance(doc.get("base_commit"), str) and re.fullmatch(r"[0-9a-f]{40}|[0-9a-f]{64}", doc["base_commit"]),
             "invalid base_commit")
    _require(isinstance(doc.get("base_tree"), str) and re.fullmatch(r"[0-9a-f]{40}|[0-9a-f]{64}", doc["base_tree"]),
             "invalid base_tree")
    events = doc.get("events")
    _require(isinstance(events, list) and events, "missing event log")
    seen_ids: set[str] = set()
    for idx, ev in enumerate(events, start=1):
        _require(isinstance(ev, dict), "invalid event entry")
        _require(ev.get("seq") == idx, f"event sequence gap or fork at {idx}")
        eid = ev.get("event_id")
        _require(isinstance(eid, str) and eid and eid not in seen_ids, f"duplicate or invalid event_id: {eid}")
        _require(ev.get("op") in RUN_EVENT_OPS, f"invalid event op: {ev.get('op')}")
        seen_ids.add(eid)
    seq = _require_nonneg_int(doc.get("seq"), "seq")
    _require(seq == len(events), "ledger seq mismatch")
    for section in ("limits", "usage", "reserved"):
        _require(isinstance(doc.get(section), dict), f"missing section: {section}")
    _check_opening(doc)
    expected_limits = SIZE_LIMITS[size]
    _require(set(doc["limits"]) == set(expected_limits), "tampered ledger limits")
    for k, exp in expected_limits.items():
        val = doc["limits"][k]
        _require(type(val) is type(exp) and val == exp, f"tampered ledger limit {k}")
    for key in ("active_seconds", "local_test_seconds"):
        for sec in ("usage", "reserved"):
            _require_nonneg_sec(doc[sec].get(key), f"{sec}.{key}")
    for key in ("passive_ci_seconds", "owner_pause_seconds"):
        if key in doc["usage"]:
            _require_nonneg_sec(doc["usage"][key], f"usage.{key}")
    for key in ("local_starts", "full_starts"):
        for sec in ("usage", "reserved"):
            _require_nonneg_int(doc[sec].get(key), f"{sec}.{key}")
    _require(doc["usage"]["full_starts"] <= doc["usage"]["local_starts"], "usage full_starts exceeds local_starts")
    _require(_s_to_ms(doc["usage"]["local_test_seconds"]) <= _s_to_ms(doc["usage"]["active_seconds"]),
             "usage local_test_seconds exceeds active_seconds")
    _require(doc["reserved"]["full_starts"] <= doc["reserved"]["local_starts"], "reserved full_starts exceeds local_starts")
    _require(_s_to_ms(doc["reserved"]["local_test_seconds"]) <= _s_to_ms(doc["reserved"]["active_seconds"]),
             "reserved local_test_seconds exceeds active_seconds")
    _require(isinstance(doc.get("protected_reserve"), dict) and
             _normalize_reserve(doc["protected_reserve"]) == doc["protected_reserve"], "missing or invalid protection")
    grants = doc.get("grants", [])
    _require(isinstance(grants, list), "grants must be a list")
    grant_ids: set[str] = set()
    grant_events = [ev for ev in events if ev["op"] == "owner_grant"]
    _require(len(grants) == len(grant_events), "grants and owner_grant event count mismatch")
    for g, ev in zip(grants, grant_events):
        _validate_grant_entry(g, task_id=task_id, max_generation=gen)
        _require(g["grant_id"] not in grant_ids, f"duplicate grant_id: {g['grant_id']}")
        grant_ids.add(g["grant_id"])
        _require(ev["detail"] == g, "grant record does not match immutable owner_grant event")
    causes = doc.get("causes", {})
    _require(isinstance(causes, dict), "causes must be an object")
    for cid, cinfo in causes.items():
        rs.validate_id(cid, "cause_id")
        _require(isinstance(cinfo, dict), f"invalid cause entry: {cid}")
        att = _require_nonneg_int(cinfo.get("attempts"), f"causes.{cid}.attempts")
        _require(isinstance(cinfo.get("resolved"), bool), f"invalid causes.{cid}.resolved")
        _require(isinstance(cinfo.get("stop_required"), bool), f"invalid causes.{cid}.stop_required")


    if durable:
        try:
            _verify_projection(doc)
        except (KeyError, TypeError, IndexError) as exc:
            raise LedgerError("invalid event projection") from exc


def _append_event(ledger: dict, *, event_id: str, op: str, detail: dict, expected_generation: int, at: str | None = None) -> bool:
    """Append event atomically with CAS generation and immutable event_id idempotency."""
    _validate_ledger(ledger, durable=False)
    _require(op in RUN_EVENT_OPS, f"invalid event op: {op}")
    _require(op != "verified_pilot" and not (op == "reserve" and "pilot" in detail)
             and not (op == "launch" and "pilot" in (detail.get("execution") or {})),
             "archived measurements are read-only")
    _require_text(event_id, "event_id", max_len=128)
    for existing in ledger["events"]:
        if existing["event_id"] == event_id:
            if existing["op"] == op and existing["detail"] == detail:
                return False
            raise LedgerError(f"conflicting duplicate event_id: {event_id}")
    _require(ledger["generation"] == expected_generation, "stale task generation")
    new_seq = ledger["seq"] + 1
    ledger["seq"] = new_seq
    ledger["generation"] += 1
    ledger["events"].append({
        "seq": new_seq,
        "event_id": event_id,
        "op": op,
        "at": at or rs.utc_now(),
        "client": ledger["writer"]["client"],
        "writer": ledger["writer"]["id"],
        "detail": copy.deepcopy(detail),
    })
    return True


def _require_active_writer(ledger: dict) -> None:
    _require(bool(ledger["writer"].get("active")), "writer is released; claim ownership first")


def unit_balance(ledger, uid, *, sampled=False, omit=None):
    """Subtract incurred time and holds, including elapsed work since the last save."""
    if not sampled and _time_origin(ledger):
        ledger = _clock_view(ledger)
    unit = ledger["units"][uid]
    remaining = {k: unit[k + "_alloc"] for k in GRANT_DELTA_KEYS}
    completed = {e["detail"]["launch_id"]: e["detail"] for e in ledger["events"] if e["op"] == "complete"}
    by_rid = {v["reservation_id"]: v for v in ledger["launches"].values()}
    for rid, item in ledger["reservations"].items():
        if rid == omit or item.get("unit_id") != uid or item["status"] == "cancelled":
            continue
        if unit.get("initial_reservations") and rid in unit["initial_reservations"]:
            continue
        actual = completed.get(by_rid.get(rid, {}).get("launch_id"), {})
        for key, amount in (("active_seconds", _charged_seconds(actual) if actual else item["active_seconds"]),
                            ("local_test_seconds", actual.get("test_seconds_spent", item["test_seconds"]))):
            remaining[key] = _sub_s_clamped(remaining[key], amount)
        remaining["local_starts"] = max(0, remaining["local_starts"] - 1)
        remaining["full_starts"] = max(0, remaining["full_starts"] - item["full_inc"])
    for ev in ledger["events"]:
        if ev["op"] == "account_time" and ev["detail"].get("unit_id") == uid:
            remaining["active_seconds"] = _sub_s_clamped(remaining["active_seconds"], _ms_to_s(ev["detail"]["added_ms"]))
    return remaining


def allocate_units(ledger, *, units, event_id, expected_generation):
    """Allocate the remaining parent pool once, preserving all prior charges."""
    _require_active_writer(ledger)
    _require(binding_limit(ledger) and not ledger["units"] and not any(ledger["reserved"].values()) and not ledger["closed"]
             and not ledger["paused"] and units, "allocation unavailable")
    allocations = {}
    for u in units:
        uid = rs.validate_id(u["id"], "unit")
        _require(uid not in allocations, "duplicate unit")
        cap = _normalize_reserve({k: u[k] for k in GRANT_DELTA_KEYS})
        allocations[uid] = dict(id=uid, objective=_require_text(u["objective"], "objective", max_len=240),
                                exit_condition=_require_text(u["exit_condition"], "exit condition", max_len=240),
                                returned=False, closed=False, initial_reservations=sorted(ledger["reservations"]),
                                **{k + "_alloc": v for k, v in cap.items()})
    _require(len(allocations) <= ledger["limits"]["max_units"], "too many units")
    budget = evaluate_budget(_clock_view(ledger))["usable"]
    for k in GRANT_DELTA_KEYS:
        _require(sum(_metric_units(k, u[k + "_alloc"]) for u in allocations.values())
                 <= _metric_units(k, budget[k]), "unit budget exceeds spendable balance")
    if _append_event(ledger, event_id=event_id, op="allocate", detail=copy.deepcopy(allocations), expected_generation=expected_generation):
        ledger["units"] = allocations


def _metric_units(key, value):
    """Use whole starts and integer milliseconds for sums and comparisons."""
    return _s_to_ms(value, key) if key.endswith("_seconds") else _require_nonneg_int(value, key)


def _check_distribution(starts):
    _require(isinstance(starts, dict) and starts, "invalid distribution")
    for amounts in starts.values():
        _require(isinstance(amounts, dict) and amounts and set(amounts) <= set(GRANT_DELTA_KEYS), "unknown resource")
        for key, value in amounts.items():
            units = _metric_units(key, value)
            if key.endswith("_seconds"):
                _require(_ms_to_s(units) == value, "assignment requires millisecond precision")


def _assign_resources(units, grant, starts):
    # Keep the original payload key for existing commands and immutable events.
    _check_distribution(starts)
    _require(grant["approved_by"] == "owner"
             and grant["decision"] in ("GRANTED", "CUSTOM"), "invalid assignment")
    _increase_allocations(units, starts, grant["deltas"])


def _increase_allocations(units, starts, available):
    _check_distribution(starts)
    totals = dict.fromkeys(GRANT_DELTA_KEYS, 0)
    for uid, amounts in starts.items():
        unit = units.get(uid)
        _require(unit and not unit["closed"] and not unit["returned"], "expected open unit")
        for key, value in amounts.items():
            totals[key] += _metric_units(key, value)
            attr = key + "_alloc"
            unit[attr] = _add_s(unit[attr], value) if key.endswith("_seconds") else unit[attr] + value
        _normalize_reserve({key: unit[key + "_alloc"] for key in totals})
    _require(any(totals.values()) and all(total <= _metric_units(k, available.get(k, 0))
                                         for k, total in totals.items()), "assignment exceeds approved resources")


def _check_pairs(trial, amounts):
    for uid, added in amounts.items():
        balance = unit_balance(trial, uid, sampled=True)
        for key, parent in (("full_starts", "local_starts"), ("local_test_seconds", "active_seconds")):
            _require(not added.get(key) or balance[key] <= balance[parent], "insufficient paired resource")


def assign_free(ledger, *, amounts, event_id, expected_generation):
    """Move uncommitted parent headroom once, without a grant or return credit."""
    _require_active_writer(ledger)
    for event in ledger["events"]:
        if event["event_id"] == event_id:
            _require(event["op"] == "assign_free" and event["detail"]["amounts"] == amounts,
                     "conflicting allocation")
            return
    _require(binding_limit(ledger) and not ledger["paused"] and not ledger["closed"]
             and ledger["generation"] == expected_generation, "allocation unavailable")
    trial = _clock_view(ledger, pending=event_id)
    free = evaluate_budget(trial)["free"]
    _increase_allocations(trial["units"], amounts, free)
    _check_pairs(trial, amounts)
    _append_event(trial, op="assign_free", event_id=event_id, expected_generation=trial["generation"],
                  detail=dict(amounts=amounts, free=free))
    _validate_ledger(trial)
    ledger.update(trial)


def _fundable_units(ledger, *, context=None, moving=False):
    """Allow funding an untouched pre-edit hold or a reconciled frozen retry."""
    _require(not any(x["status"] == "running" for x in ledger["launches"].values()),
             "reconcile pending validation before proposing an extension")
    units = set()
    allowed = set()
    pending = outstanding(ledger)
    for edit, action in pending.items():
        entry = ledger["reservations"][edit]
        if action == "CHECK_EDIT":
            _require(context and len(pending) == 1 and entry["level"] == "FULL"
                     and entry["status"] == "reserved" and edit not in ledger["candidates"]
                     and not ledger["closed"] and not ledger["pending_handoff"], "unverified pre-edit reservation")
            import test_cycle
            td, fd = context
            review = rs.read_state_file(fd)
            repo = Path.cwd()
            _require(td.name == ledger["task_id"] and rs._linked(fd, review) == ledger,
                     "wrong funding checkpoint")
            digest = test_cycle._identity(repo, review)
            _require(test_cycle._check_edit(td, edit, ledger["write_intents"][edit], repo, digest) == "AWAIT_EDIT",
                     "edited inputs require validation")
            allowed.add(edit)
            probe = test_cycle._booked_probe(ledger, edit)
            target = ledger["reservations"].get(probe)
            if target:
                _require(target["status"] == "reserved" and target["level"] == "TARGETED"
                         and target.get("cause_id") == entry.get("cause_id")
                         and target["unit_id"] == entry["unit_id"] and target["purpose"] == "discretionary"
                         and test_cycle._eligible(ledger, review, edit, ledger["write_intents"][edit]["paths"]),
                         "unrelated partial hold")
                allowed.add(probe)
        else:
            _replacement_ready(ledger, edit)
        if entry["unit_id"] is not None:
            units.add(entry["unit_id"])
    if moving or allowed:
        _require({rid for rid, r in ledger["reservations"].items()
                  if r["status"] in ("reserved", "launched")} == allowed, "finish unrelated obligations first")
    return units


def assign_grant(ledger, *, grant_id, starts, event_id, expected_generation, context=None):
    """Distribute an approved increase once after the initial unit allocation."""
    _require_active_writer(ledger)
    _require(not ledger["closed"] and not ledger["paused"], "finish outstanding checks first")
    owed = _fundable_units(ledger, context=context, moving=True)
    grant = next((g for g in ledger["grants"] if g["grant_id"] == grant_id), None)
    _require(grant, "unknown grant")
    trial = copy.deepcopy(ledger)
    _check_distribution(starts)
    _require(owed <= starts.keys(), "include the unit awaiting verification")
    detail = dict(grant_id=grant_id, starts=starts)
    if not _append_event(trial, op="assign_grant", event_id=event_id, expected_generation=expected_generation,
                         detail=detail):
        return
    _assign_resources(trial["units"], grant, starts)
    _validate_ledger(trial)
    # Include active time elapsed since the last durable event when checking headroom.
    current = _clock_view(ledger)
    usable = evaluate_budget(current)["usable"]
    # A previous unattributed interval may already limit a different resource.
    # Check every increase here and all resources again at admission.
    changed = {k for amounts in starts.values() for k, amount in amounts.items() if amount}
    balances = {uid: unit_balance(dict(current, units=trial["units"]), uid, sampled=True)
                for uid, u in trial["units"].items() if not u["closed"]}
    # QUICK and TARGETED spend a local start only. They can leave an unused
    # FULL allowance without a matching local start. Check new FULL capacity
    # where assigned, while retaining the total allocation checks above.
    _require(all(b["full_starts"] <= b["local_starts"] for uid, b in balances.items()
                 if starts.get(uid, {}).get("full_starts"))
             and all(sum(_metric_units(k, b[k]) for b in balances.values()) <= _metric_units(k, usable[k])
                     for k in changed), "assignment would consume protected resources")
    ledger.update(trial)


def _move_capacity(units, detail):
    source, target = units[detail["from_unit"]], units[detail["to_unit"]]
    _require(source is not target and not source["closed"] and not target["closed"], "invalid endpoints")
    amounts = _normalize_reserve(detail["amounts"], movement=True)
    for k, v in amounts.items():
        attr = k + "_alloc"
        _require(source[attr] >= v, "allocation overdrawn")
        if k.endswith("_seconds"):
            source[attr] = _sub_s_clamped(source[attr], v)
            target[attr] = _add_s(target[attr], v)
        else:
            source[attr] -= v
            target[attr] += v
    for unit in (source, target):
        _normalize_reserve({k: unit[k + "_alloc"] for k in GRANT_DELTA_KEYS})


def redistribute(ledger, *, from_unit, to_unit, amounts, reason, event_id, expected_generation, context=None):
    """Move unused capacity between existing open objectives without closing either."""
    _require_active_writer(ledger)
    _require(not ledger["closed"] and not ledger["paused"], "finish obligations first")
    owed = _fundable_units(ledger, context=context, moving=True)
    _require(not owed or to_unit in owed and from_unit not in owed, "fund the unit awaiting verification")
    _require(any(e["op"] == "allocate" for e in ledger["events"]), "requires explicit allocations")
    _require(from_unit in ledger["units"] and to_unit in ledger["units"], "unknown unit")
    amounts = _normalize_reserve(amounts, movement=True)
    _require(any(amounts.values()), "empty transfer")
    detail = dict(from_unit=from_unit, to_unit=to_unit, amounts=amounts,
                  reason=_require_text(reason, "reason", max_len=240))
    # A retry can arrive after the original transfer exhausted the donor.
    for event in ledger["events"]:
        if event["event_id"] == event_id:
            _require(event["op"] == "redistribute" and event["detail"] == detail,
                     "conflicting redistribution replay")
            return
    balance = unit_balance(ledger, from_unit)
    _require(all(amounts[k] <= balance[k] for k in amounts), "cannot redistribute spent capacity")
    # QUICK and TARGETED spend only a local start. Keep any existing
    # mismatch from growing without requiring time transfers to cure it.
    surplus = balance["local_starts"] - balance["full_starts"]
    _require(surplus - amounts["local_starts"] + amounts["full_starts"] >= min(0, surplus),
             "would strand FULL")
    revised = copy.deepcopy(ledger["units"])
    _move_capacity(revised, detail)
    if _append_event(ledger, event_id=event_id, op="redistribute", detail=detail, expected_generation=expected_generation):
        ledger["units"] = revised


def _cause(ledger, key):
    key = rs.validate_id(key, "cause")
    return ledger.get("aliases", {}).get(key, key)


def _admission_history(ledger):
    protected = next((e["detail"].get("protected_reserve") for e in reversed(ledger["events"])
                      if e["op"] in ("open", "reconcile_extension")), None)
    _require(protected is not None and ledger.get("protected_reserve") == protected,
             "reconcile unproven legacy protection before admission")
    _gate_reserve(protected)
    for event in reversed(ledger["events"]):
        detail = event["detail"]
        origin = detail.get("origin") if event["op"] == "account_time" else detail.get("clock")
        if origin is not None:
            _require(ledger.get("clock") == origin, "unverified clock before admission")
            break
        if event["op"] == "reconcile_extension":
            _require(ledger.get("clock") and ledger["clock"]["monotonic"] == detail["anchor_monotonic"],
                     "missing reconciled clock")
            break


def _replacement_ready(ledger, edit):
    """Only a terminal, incomplete attempt permits a new start for the same edit."""
    _require(edit in outstanding(ledger) and edit in ledger["candidates"], "no frozen obligation")
    _require(not any(job["status"] == "running" for job in ledger["launches"].values()), "worker still active")
    for key, row in ledger["reservations"].items():
        if key != edit and (row.get("for_edit") != edit or row["status"] == "cancelled"):
            continue
        previous = ledger["launches"].get(key)
        _require(row["status"] == "completed" and previous
                 and previous["candidate_digest"] == ledger["candidates"][edit]["candidate_digest"]
                 and (previous["outcome"] in ("INTERRUPTED", "BLOCKED")
                      or previous["outcome"] == "FAIL" and not previous["report_sha256"]),
                 "reconnect or verify existing execution first")


def _control_retry(reservations, launches, detail):
    """Only one successor may discharge an incomplete post-publication control."""
    previous = rs.validate_id(detail["for_control"], "prior control")
    parent = reservations.get(previous)
    worker = launches.get(previous)
    _require(detail["purpose"] == "post_publication" and detail["level"] == "FULL"
             and "for_edit" not in detail and detail["reservation_id"] != previous
             and parent and parent["purpose"] == "post_publication" and parent["status"] == "completed"
             and parent.get("cause_id") == detail.get("cause_id") and parent.get("unit_id") == detail.get("unit_id")
             and worker and worker["reservation_id"] == previous and worker["level"] == "FULL"
             and worker["status"] in ("interrupted", "completed") and worker["outcome"] in ("INTERRUPTED", "BLOCKED")
             and (worker.get("execution") or {}).get("publication"), "expected terminal incomplete control")
    _require(not any(r.get("for_control") == previous and r["status"] != "cancelled"
                     for r in reservations.values()), "control already has a successor")


def _control_binding(launches, entry, launch):
    if "for_control" not in entry:
        return
    original = launches[entry["for_control"]]
    execution = launch.get("execution") or {}
    _require(launch["launch_id"] == entry["reservation_id"] and
             launch["candidate_digest"] == original["candidate_digest"]
             and execution.get("publication") == original["execution"]["publication"]
             and execution.get("head") == original["execution"]["head"], "control publication changed")


def _check_archived_reservation(ledger, entry, reservations, events):
    """Read-only compatibility for settled historical measurements, never a launch plan."""
    spec = entry["pilot"]
    ref = spec["reference"]
    last = next((e["detail"] for e in reversed(events) if e["op"] == "verified_cycle"), None)
    prior = [k for k, v in reservations.items() if "pilot" in v and v["status"] != "cancelled"
             and k != entry["reservation_id"]]
    _require(entry["level"] == "FULL" and entry["purpose"] == "discretionary"
             and not {"for_edit", "for_control"} & entry.keys() and spec == {
                 "reference": rs.validate_id(ref, "historical reference"), "profile": "nextest-local",
                 "version": "0.9.143", "sha256": "d97959a56feb7a1297576c1b47d9aaf7b5badd6be596e695ed203fa4490884ea"}
             and last and last["launch"] == ref and last["regression"] == "PASS"
             and ref in ledger["candidates"] and reservations[ref]["status"] == "completed"
             and ledger["launches"][ref]["execution"].get("plan_id") == last["plan_id"]
             and len(prior) < 2 and all(reservations[k]["pilot"] == spec and any(
                 e["op"] == "verified_pilot" and e["detail"]["launch"] == k
                 and e["detail"]["regression"] == "PASS" for e in events) for k in prior),
             "invalid historical measurement reference")


def _check_archived_execution(ledger, entry, job):
    execution = job.get("execution") or {}
    _require(("pilot" in entry) == ("pilot" in execution), "unexpected engine override")
    if "pilot" in entry:
        ref = entry["pilot"]["reference"]
        _require(execution["pilot"] == entry["pilot"] and job["launch_id"] == entry["reservation_id"]
                 and job["candidate_digest"] == ledger["candidates"][ref]["candidate_digest"]
                 and execution.get("plan_id") and execution.get("head") == ledger["base_commit"]
                 and execution.get("argv") == ["bash", "scripts/test-regression.sh"],
                 "pilot launch identity mismatch")


def _unit_required(ledger, purpose, unit_id):
    return unit_id is not None or (purpose == "discretionary" and
                                  any(not u["closed"] and not u["returned"] for u in ledger["units"].values()))


def reserve_validation(
    ledger: dict,
    *,
    reservation_id: str,
    event_id: str,
    expected_generation: int,
    level: str,
    active_minutes: float | None = None,
    test_minutes: float | None = None,
    active_seconds: float | None = None,
    test_seconds: float | None = None,
    unit_id: str | None = None,
    purpose: str = "discretionary",
    cause_id: str | None = None,
    for_edit: str | None = None,
    for_control: str | None = None,
) -> dict:
    _require(level in ("QUICK", "TARGETED", "FULL"), "invalid validation level")
    _require(purpose in RESERVE_PURPOSES, f"invalid reservation purpose: {purpose}")
    _require(not ledger["closed"], "task is closed")
    _require(not ledger.get("paused") or (purpose == "owed_verification" and not owner_stopped(ledger)), "task is paused awaiting owner decision")
    _require_active_writer(ledger)
    rs.validate_id(reservation_id, "reservation_id")
    a_s = _check_sec_or_min(active_seconds, active_minutes, "active")
    t_s = _check_sec_or_min(test_seconds, test_minutes, "local_test")
    _require(_s_to_ms(t_s) <= _s_to_ms(a_s), "reserved test time exceeds reserved active time")
    if level == "FULL":
        _require(_s_to_ms(t_s) > 0, "FULL requires a positive time estimate")
    full_inc = 1 if level == "FULL" else 0
    detail = {
        "reservation_id": reservation_id,
        "level": level,
        "active_seconds": a_s,
        "test_seconds": t_s,
        "full_inc": full_inc,
        "unit_id": unit_id,
        "purpose": purpose,
    }
    if cause_id is not None:
        detail["cause_id"] = _cause(ledger, cause_id)
    if for_edit is not None:
        _require(purpose == "owed_verification" and level == "FULL" and for_edit in ledger["write_intents"],
                 "expected original edit for replacement FULL")
        parent = ledger["reservations"][for_edit]
        _require(cause_id and detail["cause_id"] == parent["cause_id"] and unit_id == parent["unit_id"],
                 "wrong cause or unit for owed checks")
        detail["for_edit"] = for_edit
    if for_control is not None:
        detail["for_control"] = for_control
    # Check idempotency before capacity check.
    for existing in ledger["events"]:
        if existing["event_id"] == event_id:
            if existing["op"] == "reserve" and existing["detail"] == detail:
                return evaluate_budget(ledger)
            raise LedgerError(f"conflicting duplicate event_id: {event_id}")
    _admission_history(ledger)
    _require(reservation_id not in ledger["reservations"], f"duplicate reservation_id: {reservation_id}")
    _require(reservation_id not in ledger["launches"], "reservation ID already used by a worker")
    if for_edit is not None:
        _replacement_ready(ledger, for_edit)
    _require(expected_generation == ledger["generation"], "stale task generation")
    # Account the interval to the previous unit before switching reservations.
    # A rejected request leaves both the in-memory and saved ledger untouched.
    current = _clock_view(ledger, pending=event_id)
    if _unit_required(ledger, purpose, unit_id):
        unit = ledger["units"].get(unit_id)
        _require(unit and not unit["closed"] and not unit["returned"], "active unit required")
        bal = unit_balance(current, unit_id, sampled=True)
        _require(a_s <= bal["active_seconds"] and t_s <= bal["local_test_seconds"]
                 and full_inc <= bal["full_starts"] and bal["local_starts"] >= 1, "unit exhausted")
    eff = effective_limits(ledger)
    usage = current["usage"]
    res = current["reserved"]
    if purpose in ("final_candidate", "post_publication"):
        _require(level == "FULL" and unit_id is None, "reserve protected FULL at task level without a unit")
    if for_control is not None:
        _control_retry(ledger["reservations"], ledger["launches"], detail)
    # The first attempt already consumed this gate. Charge each retry in full
    # against unprotected capacity and leave the other obligations intact.
    prot = _protection(ledger, None if for_control is not None else purpose, estimate=detail)
    if binding_limit(ledger):
        cost = dict(local_starts=1, full_starts=full_inc, active_seconds=a_s, local_test_seconds=t_s)
        assigned = _zero_reserve() if unit_id is not None else evaluate_budget(current)["allocated"]
        for key in cost:
            _require(sum(_metric_units(key, x[key]) for x in (usage, res, prot, cost, assigned))
                     <= _metric_units(key, eff[key]), f"{key} protected_reserve_invaded")
    if _append_event(current, event_id=event_id, op="reserve", detail=detail, expected_generation=current["generation"]):
        current["reservations"][reservation_id] = {**detail, "status": "reserved"}
        res["local_starts"] += 1
        res["full_starts"] += full_inc
        res["active_seconds"] = _add_s(res["active_seconds"], a_s)
        res["local_test_seconds"] = _add_s(res["local_test_seconds"], t_s)
        ledger.update(current)
    return evaluate_budget(ledger)


def _failed_repair(ledger, edit):
    return next((e["detail"] for e in ledger["events"] if e["op"] == "repair_failed"
                 and e["detail"]["edit"] == edit), None)


def terminal_full_pending(ledger):
    for event in reversed(ledger["events"]):
        if event["op"] == "verified_cycle":
            return event["detail"]["regression"] != "PASS"
        # A comparison may reveal a real regression. Only a new passing
        # Classic cycle can clear a failure, never a successful pilot.
        if (event["op"] == "repair_failed" or
                event["op"] == "verified_pilot" and event["detail"]["regression"] == "FAIL"):
            return True
    return False


def cancel_reservation(ledger: dict, *, reservation_id: str, event_id: str, expected_generation: int, reason: str) -> dict:
    _require_text(reason, "cancel reason", max_len=256)
    entry = ledger["reservations"].get(reservation_id)
    _require(entry is not None, f"unknown reservation: {reservation_id}")
    detail = {"reservation_id": reservation_id, "reason": reason}
    for existing in ledger["events"]:
        if existing["event_id"] == event_id:
            if existing["op"] == "cancel_reservation" and existing["detail"] == detail:
                return evaluate_budget(ledger)
            raise LedgerError(f"conflicting duplicate event_id: {event_id}")
    _require_active_writer(ledger)
    _require(entry["status"] == "reserved", "cannot cancel launched or completed reservation")
    _require(_failed_repair(ledger, reservation_id) or
             not any(x["reservation_id"] == reservation_id for x in ledger["write_intents"].values()),
             "cannot cancel an edit obligation")
    if _append_event(ledger, event_id=event_id, op="cancel_reservation", detail=detail, expected_generation=expected_generation):
        res = ledger["reserved"]
        res["local_starts"] = max(0, res["local_starts"] - 1)
        res["full_starts"] = max(0, res["full_starts"] - entry["full_inc"])
        res["active_seconds"] = _sub_s_clamped(res["active_seconds"], entry["active_seconds"])
        res["local_test_seconds"] = _sub_s_clamped(res["local_test_seconds"], entry["test_seconds"])
        entry["status"] = "cancelled"
        entry["cancel_reason"] = reason
    return evaluate_budget(ledger)


def outstanding(ledger):
    """Derive open obligations, including records from before explicit settlement."""
    pending = {}
    for key, intent in ledger["write_intents"].items():
        rid = intent["reservation_id"]
        if _failed_repair(ledger, key):
            continue
        frozen = ledger["candidates"].get(key)
        if not frozen:
            pending[key] = "CHECK_EDIT"
            continue
        valid = [item for item in ledger["launches"].values() if item["level"] == "FULL"
                 and item["status"] == "completed" and item["report_sha256"]
                 and item["candidate_digest"] == frozen["candidate_digest"]
                 and item["outcome"] in ("PASS", "COVERAGE_GAP", "FAIL")
                 and (item["reservation_id"] == rid or
                      ledger["reservations"][item["reservation_id"]].get("for_edit") == key)]
        if intent.get("cycle_required") and valid:
            valid = [item for item in valid if any(
                e["op"] == "verified_cycle" and e["detail"]["launch"] == item["launch_id"]
                and e["detail"]["report_sha256"] == item["report_sha256"] for e in ledger["events"])]
        if not valid:
            pending[key] = "EXECUTE_OWED_CHECKS"
    return pending


def _write_funded(ledger, reservation_id):
    """Check time behind an existing hold, before clamping a negative balance to zero."""
    current = _clock_view(ledger)
    entry = current["reservations"][reservation_id]
    _require(entry["active_seconds"] >= entry["test_seconds"] >= 0
             and (entry["level"] != "FULL" or _s_to_ms(entry["test_seconds"]) > 0),
             "invalid reservation estimate")
    if not binding_limit(current):
        return True
    usable = evaluate_budget(current)["usable"]
    if any(usable[k] < 0 for k in GRANT_DELTA_KEYS):
        return False
    if any(entry[held] == 0 and usable[key] == 0
           for held, key in (("active_seconds", "active_seconds"), ("test_seconds", "local_test_seconds"))):
        return False
    if _unit_required(current, entry["purpose"], entry.get("unit_id")):
        uid = entry["unit_id"]
        if uid not in current["units"]:
            return False
        unit = current["units"][uid]
        before = unit_balance(current, uid, sampled=True, omit=reservation_id)
        return (not unit["closed"] and not unit["returned"] and before["local_starts"] >= 1
                and before["full_starts"] >= entry["full_inc"]
                and before["active_seconds"] >= entry["active_seconds"] and before["active_seconds"] > 0
                and before["local_test_seconds"] >= entry["test_seconds"] and before["local_test_seconds"] > 0)
    return True


def _check_booking(parent, reservations, previous, key):
    _require("pilot" not in parent, "archived measurements cannot authorize edits")
    if key is None:
        return
    rs.validate_receipt_id(key)
    probe = reservations.get(key)
    _require(previous["op"] == "reserve" and previous["detail"]["reservation_id"] == key
             and probe and probe["level"] == "TARGETED" and probe["status"] == "reserved"
             and probe["purpose"] == parent["purpose"] == "discretionary"
             and probe.get("cause_id") == parent["cause_id"] and probe["unit_id"] == parent["unit_id"],
             "repair must be booked with this edit")


def record_write_intent(
    ledger: dict,
    *,
    intent_id: str,
    event_id: str,
    expected_generation: int,
    reservation_id: str,
    paths: list[str],
    backup_sha256: str | None = None,
    repair_id: str | None = None,
) -> dict:
    rs.validate_id(intent_id, "intent_id")
    _require_active_writer(ledger)
    _require(not ledger.get("paused"), "task is paused awaiting owner decision")
    entry = ledger["reservations"].get(reservation_id)
    _require(entry is not None and entry["status"] == "reserved", "write intent requires active unused reservation")
    _admission_history(ledger)
    _require(entry["purpose"] in ("discretionary", "final_candidate") and entry["level"] == "FULL",
             "a new edit needs its own FULL reservation")
    _require(not outstanding(ledger), "prior verification outstanding")
    _require(_write_funded(ledger, reservation_id), "reservation expired before write")
    _require(intent_id == reservation_id and intent_id not in ledger["write_intents"] and backup_sha256,
             "expected fresh intent and backup for reservation")
    _require(entry.get("cause_id"), "a stable cause id is required before editing")
    _require(isinstance(paths, list) and paths, "write intent requires affected paths")
    for p in paths:
        _validate_manifest_rel_path(p)
    if backup_sha256 is not None:
        _require(bool(re.fullmatch(r"[0-9a-f]{64}", backup_sha256)), "invalid backup_sha256")
    detail = {"cycle_required": True, "cause_id": entry["cause_id"], "intent_id": intent_id, "reservation_id": reservation_id, "paths": sorted(set(paths)), "backup_sha256": backup_sha256}
    detail["repair_id"] = repair_id
    _check_booking(entry, ledger["reservations"], ledger["events"][-1], repair_id)
    if _append_event(ledger, event_id=event_id, op="write_intent", detail=detail, expected_generation=expected_generation):
        ledger.setdefault("write_intents", {})[intent_id] = {**detail, "status": "open"}
    return copy.deepcopy(ledger["write_intents"][intent_id])


def record_frozen_candidate(
    ledger: dict,
    *,
    candidate_id: str,
    event_id: str,
    expected_generation: int,
    tree_oid: str,
    candidate_digest: str,
    reservation_id: str | None = None,
) -> dict:
    _require(not owner_stopped(ledger), "owner STOP")
    _require(not suspended_edit(ledger), "reclaim original before freeze")
    transfer = transfer_event(ledger, candidate_id)
    _require(not transfer or (transfer["op"] == "transfer_done"
             and transfer["detail"]["digest"] == candidate_digest), "unsettled or changed transfer")
    rs.validate_id(candidate_id, "candidate_id")
    _require_active_writer(ledger)
    _require(candidate_id not in ledger["candidates"] and candidate_id == reservation_id
             and candidate_id in ledger["write_intents"] and ledger["reservations"][reservation_id]["status"] == "reserved",
             "expected unspent edit reservation")
    _require(bool(re.fullmatch(r"[0-9a-f]{40}|[0-9a-f]{64}", tree_oid)), "invalid tree_oid")
    _require(bool(re.fullmatch(r"[0-9a-f]{64}", candidate_digest)), "invalid candidate_digest")
    detail = {"candidate_id": candidate_id, "tree_oid": tree_oid, "candidate_digest": candidate_digest, "reservation_id": reservation_id}
    if _append_event(ledger, event_id=event_id, op="freeze", detail=detail, expected_generation=expected_generation):
        ledger.setdefault("candidates", {})[candidate_id] = detail
    return copy.deepcopy(ledger["candidates"][candidate_id])


def start_launch(
    ledger: dict,
    *,
    launch_id: str,
    reservation_id: str,
    event_id: str,
    expected_generation: int,
    candidate_digest: str,
    worker_pid: int | None = None,
    worker_starttime: int | None = None,
    worker_boot_id: str | None = None,
    receipt_rel: str | None = None,
    execution: dict | None = None,
    repair_context=None,
    cycle_plan=None,
) -> dict:
    """Persist launch intent and debit start counters BEFORE spawning the worker."""
    rs.validate_id(launch_id, "launch_id")
    _require(bool(re.fullmatch(r"[0-9a-f]{64}", candidate_digest)), "invalid candidate_digest")
    entry = ledger["reservations"].get(reservation_id)
    _require(entry is not None, "invalid or already used reservation")
    detail = {
        "launch_id": launch_id,
        "reservation_id": reservation_id,
        "level": entry["level"],
        "candidate_digest": candidate_digest,
        "pid": worker_pid,
        "starttime": worker_starttime,
        "boot_id": worker_boot_id,
        "receipt_rel": receipt_rel,
        "execution": execution,
    }
    for existing in ledger["events"]:
        if existing["event_id"] == event_id:
            if existing["op"] == "launch" and existing["detail"] == detail:
                return evaluate_budget(ledger)
            raise LedgerError(f"conflicting duplicate event_id: {event_id}")
    _require(entry["status"] == "reserved", "invalid or already used reservation")
    _require(launch_id not in ledger["launches"], f"duplicate launch_id: {launch_id}")
    _require(launch_id == reservation_id or launch_id not in ledger["reservations"],
             "worker ID belongs to another reservation")
    _require_active_writer(ledger)
    _require(not ledger["closed"] and not ledger["pending_handoff"], "task unavailable")
    _require(not owner_stopped(ledger), "task is paused by owner")
    edit = entry.get("for_edit", reservation_id)
    _require(all("pilot" not in row for row in (entry, execution or {}, cycle_plan or {})),
             "archived measurements cannot start workers")
    if entry["purpose"] == "final_candidate" or edit in ledger["write_intents"]:
        rs.check_cycle_plan(ledger, reservation_id, detail, cycle_plan)
    import test_cycle
    probe = entry["level"] == "TARGETED" and any(
        reservation_id == test_cycle._booked_probe(ledger, parent) for parent in ledger["write_intents"])
    if (repair_context is not None or probe or
            (edit not in ledger["write_intents"] and (ledger["paused"] or not _write_funded(ledger, reservation_id)))):
        # A booked probe has one identity, even with ample discretionary funds.
        _require(repair_context is not None, "repair requires the scripted cycle" if probe else
                 "task is paused without a matching verification obligation" if ledger["paused"]
                 else "reservation expired before launch")
        td, repo, plan, task_fd = repair_context
        edit = plan["origin"]["edit"]
        test_cycle._check_probe(td, repo, ledger, edit, detail, plan)
        review = rs.read_state_file(task_fd)
        test_cycle._check_pair(td, ledger["writer"]["id"], ledger, review)
        _require(test_cycle._identity(repo, review) == candidate_digest
                 and plan == test_cycle._repair_plan(repo, td, ledger, review, edit),
                 "repair requires the current verified plan")
    if edit in ledger["write_intents"]:
        _require(outstanding(ledger).get(edit) == "EXECUTE_OWED_CHECKS", "edit already settled or not frozen")
        _require(ledger["candidates"].get(edit, {}).get("candidate_digest") == candidate_digest
                 and launch_id == reservation_id and execution and execution.get("report"),
                 "edit launch must match a frozen candidate and report")
    _control_binding(ledger["launches"], entry, detail)
    if _append_event(ledger, event_id=event_id, op="launch", detail=detail, expected_generation=expected_generation):
        res = ledger["reserved"]
        usage = ledger["usage"]
        res["local_starts"] = max(0, res["local_starts"] - 1)
        res["full_starts"] = max(0, res["full_starts"] - entry["full_inc"])
        usage["local_starts"] += 1
        usage["full_starts"] += entry["full_inc"]
        entry["status"] = "launched"
        ledger["launches"][launch_id] = {
            **detail,
            "status": "running",
            "report_sha256": None,
            "outcome": None,
        }
    return evaluate_budget(ledger)


def record_launch_pid(
    ledger: dict,
    *,
    launch_id: str,
    event_id: str,
    expected_generation: int,
    worker_pid: int,
    worker_starttime: int | None,
    worker_boot_id: str | None,
) -> None:
    launch = ledger["launches"].get(launch_id)
    _require(launch is not None, f"unknown launch: {launch_id}")
    detail = {"launch_id": launch_id, "pid": worker_pid, "starttime": worker_starttime, "boot_id": worker_boot_id}
    if _append_event(ledger, event_id=event_id, op="launch_pid", detail=detail, expected_generation=expected_generation):
        launch["pid"] = worker_pid
        launch["starttime"] = worker_starttime
        launch["boot_id"] = worker_boot_id


def complete_launch(
    ledger: dict,
    *,
    launch_id: str,
    event_id: str,
    expected_generation: int,
    outcome: str,
    active_minutes_spent: float | None = None,
    test_minutes_spent: float | None = None,
    active_seconds_spent: float | None = None,
    test_seconds_spent: float | None = None,
    report_sha256: str | None = None,
    worker_clock=None,
) -> dict:
    """Idempotently reconcile a finished or interrupted launch exactly once."""
    _require(outcome in ("PASS", "COVERAGE_GAP", "FAIL", "BLOCKED", "INTERRUPTED"), "invalid outcome")
    a_s = _check_sec_or_min(active_seconds_spent, active_minutes_spent, "active_spent")
    t_s = _check_sec_or_min(test_seconds_spent, test_minutes_spent, "test_spent")
    _require(_s_to_ms(t_s) <= _s_to_ms(a_s), "test_seconds_spent exceeds active_seconds_spent")
    launch = ledger["launches"].get(launch_id)
    _require(launch is not None, f"unknown launch: {launch_id}")
    if (outcome == "FAIL" and launch["level"] == "FULL"
            and ledger["reservations"][launch["reservation_id"]].get("for_edit", launch["reservation_id"])
            in ledger["write_intents"]):
        _require(report_sha256, "failed edit requires verified FULL report")
    if outcome in ("PASS", "COVERAGE_GAP"):
        _require(bool(report_sha256 and re.fullmatch(r"[0-9a-f]{64}", report_sha256)), "verified outcome requires report_sha256")
    elif report_sha256 is not None:
        _require(bool(re.fullmatch(r"[0-9a-f]{64}", report_sha256)), "invalid report_sha256")
    detail = {
        "launch_id": launch_id,
        "outcome": outcome,
        "active_seconds_spent": a_s,
        "test_seconds_spent": t_s,
        "report_sha256": report_sha256,
    }
    if worker_clock is not None:
        _worker_interval(launch, worker_clock, t_s)
        _require(a_s == t_s, "measured worker cost mismatch")
        detail["worker_clock"] = copy.deepcopy(worker_clock)
    for existing in ledger["events"]:
        if existing["event_id"] == event_id:
            original = {k: v for k, v in existing["detail"].items() if k != "clock_charge"}
            if existing["op"] == "complete" and original == detail:
                return evaluate_budget(ledger)
            raise LedgerError(f"conflicting duplicate event_id: {event_id}")
    _require(launch["status"] == "running", f"launch already reconciled: {launch_id}")
    origin = _time_origin(ledger)
    if origin and (worker_clock is not None or (launch.get("execution") or {}).get("measure_worker") or ledger["paused"]):
        _require(origin["boot_id"] == current_boot_id(), "reconcile clock before worker completion")
        workers = [(w["start_ms"], w["end_ms"]) for e in ledger["events"] if e["op"] == "complete"
                   and "clock_charge" in e["detail"] and (w := e["detail"].get("worker_clock"))
                   and w["boot_id"] == origin["boot_id"] and w["start_ms"] >= _s_to_ms(origin["monotonic"])]
        detail["clock_charge"] = _clock_charge(origin, ledger["usage"], ledger["pauses"],
                                               ledger["active_pause_monotonic"], workers, _offset_ms(ledger["events"]),
                                               _s_to_ms(time.monotonic()), detail)
    if _append_event(ledger, event_id=event_id, op="complete", detail=detail, expected_generation=expected_generation):
        if worker_clock is not None:
            launch["worker_clock"] = copy.deepcopy(worker_clock)
        entry = ledger["reservations"][launch["reservation_id"]]
        res = ledger["reserved"]
        usage = ledger["usage"]
        res["active_seconds"] = _sub_s_clamped(res["active_seconds"], entry["active_seconds"])
        res["local_test_seconds"] = _sub_s_clamped(res["local_test_seconds"], entry["test_seconds"])
        usage["active_seconds"] = _add_s(usage["active_seconds"], _charged_seconds(detail))
        usage["local_test_seconds"] = _add_s(usage["local_test_seconds"], t_s)
        entry["status"] = "completed"
        launch["status"] = "completed" if outcome != "INTERRUPTED" else "interrupted"
        launch["outcome"] = outcome
        launch["report_sha256"] = report_sha256
        if (outcome == "FAIL" and entry.get("cause_id")
                and report_sha256 and entry.get("for_edit", entry["reservation_id"]) in ledger["write_intents"]
                and entry["purpose"] in ("discretionary", "final_candidate", "owed_verification")):
            record_cause_attempt(ledger, cause_id=entry["cause_id"], resolved=False,
                                 event_id=_auto_event(ledger, "failed-" + launch_id), expected_generation=ledger["generation"],
                                 note="verified failure " + launch_id)
    return evaluate_budget(ledger)


def settle_cycle(ledger, category, detail, expected_generation):
    """Persist comparison and any additional debit in a single ledger save."""
    run = detail["launch"]
    execution = ledger["launches"][run].get("execution") or {}
    _require(execution.get("plan_id") and execution["plan_id"] == detail["plan_id"], "unbound FULL settlement")
    _require(category in ("verified_cycle", "publication_control") and "pilot" not in execution,
             "expected a current FULL settlement")
    # Reconnect by operation and launch, then compare the entire payload via
    # _append_event. A different user event may own the conventional name.
    recorded = next((e["event_id"] for e in ledger["events"]
                     if e["op"] == category and e["detail"]["launch"] == run), None)
    if not _append_event(ledger, event_id=recorded or _auto_event(ledger, "verified-" + run),
                         op=category, detail=detail,
                         expected_generation=expected_generation):
        return False
    job = ledger["launches"][run]
    rid = job["reservation_id"]
    source = ledger["reservations"][rid]
    edit = source.get("for_edit", rid)
    if (category == "verified_cycle" and detail["regression"] == "FAIL"
            and job["outcome"] in ("PASS", "COVERAGE_GAP")
            and ledger["write_intents"].get(edit, {}).get("cycle_required")):
        record_cause_attempt(ledger, cause_id=source["cause_id"], resolved=False,
                             event_id=_auto_event(ledger, "failed-" + run), expected_generation=ledger["generation"],
                             note="verified failure " + run)
    return True


def record_cause_attempt(
    ledger: dict,
    *,
    cause_id: str,
    event_id: str,
    expected_generation: int,
    resolved: bool,
    note: str = "",
    alias: str | None = None,
    proof_launch: str | None = None,
) -> dict:
    """Retain cumulative failures and resolution evidence across sessions and aliases."""
    _require_active_writer(ledger)
    cid = _cause(ledger, cause_id)
    if alias:
        rs.validate_id(alias, "alias")
        _require(alias != cid and alias not in ledger["causes"] and ledger.get("aliases", {}).get(alias, cid) == cid,
                 "conflicting cause identity")
    if resolved:
        run = ledger["launches"].get(proof_launch)
        _require(run and run["status"] == "completed" and run["level"] == "FULL" and run["report_sha256"]
                 and run["outcome"] in ("PASS", "COVERAGE_GAP") and note.strip(), "resolution requires verified evidence")
        source = ledger["reservations"][run["reservation_id"]]
        _require(source.get("cause_id") == cid and source["purpose"] != "post_publication",
                 "proof belongs to another cause or control")
        if any(i.get("cycle_required") for i in ledger["write_intents"].values()):
            edit = source.get("for_edit", run["reservation_id"])
            _require(ledger["candidates"].get(edit, {}).get("candidate_digest") == run["candidate_digest"]
                     and any(e["op"] == "verified_cycle" and e["detail"]["launch"] == proof_launch
                             and e["detail"]["regression"] == "PASS"
                             and e["detail"]["report_sha256"] == run["report_sha256"] for e in ledger["events"]),
                     "resolution requires a passing comparison for this frozen edit")
        last_failure = max((e["seq"] for e in ledger["events"] if e["op"] == "cause_attempt"
                            and e["detail"]["cause_id"] == cid and not e["detail"]["resolved"]), default=0)
        _require(any(e["seq"] > last_failure and e["op"] == "complete" and e["detail"]["launch_id"] == proof_launch
                     for e in ledger["events"]), "resolution predates latest failure")
    _require_text(note, "cause note", max_len=256, allow_empty=True)
    detail = {"cause_id": cid, "resolved": bool(resolved), "note": note}
    if alias:
        detail["alias"] = alias
    detail["continuous"] = True
    if proof_launch:
        detail["proof_launch"] = proof_launch
    if _append_event(ledger, event_id=event_id, op="cause_attempt", detail=detail, expected_generation=expected_generation):
        if alias:
            ledger.setdefault("aliases", {})[alias] = cid
        cause = ledger["causes"].setdefault(cid, {"attempts": 0, "resolved": False, "stop_required": False})
        cause.update(attempts=cause["attempts"] + int(not resolved), resolved=resolved, stop_required=False)
    return copy.deepcopy(ledger["causes"][cid])


def transfer_unused_allocation(
    ledger: dict,
    *,
    transfer_id: str,
    from_unit: str,
    event_id: str,
    expected_generation: int,
    unused_active_minutes: float | None = None,
    unused_test_minutes: float | None = None,
    unused_active_seconds: float | None = None,
    unused_test_seconds: float | None = None,
    unused_local_starts: int = 0,
    unused_full_starts: int = 0,
) -> dict:
    """Return a unit's unused allocation to the common pool at most once without changing parent caps."""
    _require(not ledger["paused"] and not ledger["closed"], "unit return unavailable")
    rs.validate_id(transfer_id, "transfer_id")
    _require(transfer_id not in ledger["transfers"], f"duplicate transfer rejected: {transfer_id}")
    unit = ledger["units"].get(from_unit)
    _require(unit is not None, f"unknown unit: {from_unit}")
    _require(not unit["returned"], f"unit allocation already returned: {from_unit}")
    a_s = _check_sec_or_min(unused_active_seconds, unused_active_minutes, "unused_active")
    t_s = _check_sec_or_min(unused_test_seconds, unused_test_minutes, "unused_local_test")
    ls = _require_nonneg_int(unused_local_starts, "unused_local_starts")
    fs = _require_nonneg_int(unused_full_starts, "unused_full_starts")
    _require_active_writer(ledger)
    _require(not any(r["unit_id"] == from_unit and r["status"] in ("reserved", "launched")
                     for r in ledger["reservations"].values()), "unit still in use")
    _require(not any(ledger["reservations"][edit]["unit_id"] == from_unit for edit in outstanding(ledger)),
             "unit owes a frozen check")
    balance = unit_balance(ledger, from_unit)
    _require(a_s <= balance["active_seconds"] and t_s <= balance["local_test_seconds"]
             and ls <= balance["local_starts"] and fs <= balance["full_starts"] and fs <= ls,
             "transfer exceeds actual unused allocation")
    detail = {
        "transfer_id": transfer_id,
        "from_unit": from_unit,
        "active_seconds": a_s,
        "local_test_seconds": t_s,
        "local_starts": ls,
        "full_starts": fs,
    }
    if _append_event(ledger, event_id=event_id, op="transfer", detail=detail, expected_generation=expected_generation):
        unit["returned"] = unit["closed"] = True
        ledger["transfers"][transfer_id] = detail
        pool = ledger["pool_credit"]
        pool["active_seconds"] = _add_s(pool["active_seconds"], a_s)
        pool["local_test_seconds"] = _add_s(pool["local_test_seconds"], t_s)
        pool["local_starts"] += ls
        pool["full_starts"] += fs
    return {
        **copy.deepcopy(ledger["pool_credit"]),
        "active_minutes": round(ledger["pool_credit"]["active_seconds"] / 60.0, 4),
        "local_test_minutes": round(ledger["pool_credit"]["local_test_seconds"] / 60.0, 4),
    }


OWNER_CHOICES = (
    "Dodaj domyślny budżet",
    "Zatwierdź zalecany budżet LLM (rekomendowane)",
    "Zatwierdź minimalny budżet LLM",
    "Pozostaw zadanie w pauzie",
)


def default_extension(size):
    """Fixed half of opening capacity. Never include a prior grant or a unit count."""
    return {k: (v + 1) // 2 if k.endswith("_starts") else _ms_to_s(_s_to_ms(v) // 2)
            for k, v in _base_limits_sec(size).items()}


def _resources(raw):
    _require(isinstance(raw, dict) and set(raw) <= set(GRANT_DELTA_KEYS), "invalid budget metrics")
    out = _zero_reserve()
    for k, v in raw.items():
        amount = _metric_units(k, v)
        out[k] = _ms_to_s(amount) if k.endswith("_seconds") else amount
        _require(out[k] == v, "budget amounts require millisecond precision")
    return out


def _proposal(raw, threshold):
    texts = ("done_pl", "remaining_pl", "reason_pl", "eta_pl", "margin_pl")
    _require(isinstance(raw, dict) and set(raw) == set(texts) | {"minimum", "recommended"},
             "expected a complete owner proposal")
    result = {k: _require_text(raw[k], k, max_len=320) for k in texts}
    for key in ("minimum", "recommended"):
        result[key] = _resources(raw[key])
    _require(any(result["minimum"].values()) and all(
        result["recommended"][k] >= result["minimum"][k] >= threshold.get(k, 0)
        for k in GRANT_DELTA_KEYS), "owner options do not cover the next safe step")
    return result


def _offer_origin(ledger):
    # A chat receipt changes only event history. Retain the exact offered terms and generation.
    if ledger["events"][-1]["op"] != "chat_delivery":
        return ledger
    origin = copy.deepcopy(ledger)
    while origin["events"][-1]["op"] == "chat_delivery":
        origin["events"].pop()
        origin["generation"] -= 1
        origin["seq"] -= 1
    return origin


def _owner_offer(ledger):
    ledger = _offer_origin(ledger)
    req = ledger.get("pending_extension_request")
    _require(ledger["paused"] and req and not req["resolved"] and "proposal" in req, "no pending offer")
    proposal = _proposal(req["proposal"], req["minimum_deltas"])
    budget = evaluate_budget(ledger)
    if "binding" not in ledger["events"][0]["detail"]:
        # Preserve the exact bytes of offers already shown under the earlier format.
        for key in ("owner_stop", "allocated", "free", "binding"):
            budget.pop(key)
    keys = GRANT_DELTA_KEYS
    prior = [g["deltas"] for g in ledger["grants"] if g["request_id"] == req["request_id"]
             and g["decision"] in ("GRANTED", "CUSTOM")]

    def remaining(amounts):
        out = {}
        for k in keys:
            rest = max(0, _metric_units(k, amounts.get(k, 0)) - sum(_metric_units(k, p.get(k, 0)) for p in prior))
            out[k] = _ms_to_s(rest) if k.endswith("_seconds") else rest
        return out

    needed = remaining(req["minimum_deltas"])
    minimum = remaining(proposal["minimum"])
    additions = [default_extension(ledger["size"]), remaining(proposal["recommended"]), minimum, _zero_reserve()]
    options = []
    for label, delta in zip(OWNER_CHOICES, additions):
        limits = {k: _add_s(budget["limits"][k], delta[k]) if k.endswith("_seconds")
                  else budget["limits"][k] + delta[k] for k in keys}
        options.append(dict(label=label, deltas=delta, limits=limits))
    return dict(task_id=ledger["task_id"], request_id=req["request_id"], generation=ledger["generation"],
                ledger_sha256=rs.sha256_bytes(rs.bounded_state_bytes(ledger, ledger=True)),
                options=options, next_step=needed, proposal=proposal, budget=budget)


def _amount(key, value):
    if key.endswith("_starts"):
        return str(value)
    ms = _s_to_ms(value)
    minutes, rest = divmod(ms, 60000)
    if not rest:
        return f"{minutes} min"
    seconds = f"{rest / 1000:g}".replace(".", ",") + " s"
    return f"{minutes} min {seconds}" if minutes else seconds


def owner_message(offer):
    p, b, options = offer["proposal"], offer["budget"], offer["options"]
    keys = GRANT_DELTA_KEYS
    lines = ["Praca została wstrzymana. " + p["done_pl"], p["reason_pl"] + " Postęp zapisano i sprawdzono.",
             "Pozostało " + p["remaining_pl"], "Przewiduję jeszcze " + p["eta_pl"] + ".",
             "Zalecam opcję 2. " + p["margin_pl"]]
    if not options[1]["deltas"]["active_seconds"]:
        lines.append("Nie potrzeba dodatkowego czasu aktywnego.")
    names = ("Czas aktywny", "W tym testy", "Starty lokalne", "W tym FULL")
    lines += ["| Zasób | Zużycie / limit | Zarezerwowano | Chronione | Brakuje do minimum |",
              "|---|---:|---:|---:|---:|"]
    for k, name in zip(keys, names):
        used, cap, reserved, protected = [_amount(k, b[field][k]) for field in
                                          ("usage", "limits", "reserved", "protected_reserve")]
        lines.append(f"| {name} | {used} / {cap} | {reserved} | {protected} | {_amount(k, options[2]['deltas'][k])} |")
    if b.get("free") is not None:
        for label, field in (("Przypisano", "allocated"), ("Wolne", "free")):
            lines.append(label + " · " + " · ".join(_amount(k, b[field][k]) for k in keys))
    if any(options[0]["deltas"][k] < offer["next_step"][k] for k in keys):
        lines.append("Opcja 1 nie wystarczy do wznowienia pracy. Zadanie pozostanie w pauzie.")
    elif any(options[0]["deltas"][k] < options[2]["deltas"][k] for k in keys):
        lines.append("Opcja 1 nie wystarczy na cały pozostały zakres.")
    lines += ["Wybierz sposób kontynuowania pracy", "Przyrost → nowy limit. Kolejność jak w tabeli."]
    for index, option in enumerate(options, 1):
        amounts = [f"+{_amount(k, option['deltas'][k])} → {_amount(k, option['limits'][k])}" for k in keys]
        lines.append(f"{index}. {option['label']} — " + " · ".join(amounts))
    lines.append("Możesz też podać własne wartości. Minimum nie obejmuje kolejnych poprawek.")
    return "\n\n".join(lines[:4]) + "\n\n" + "\n".join(lines[4:])


def _offer_receipt(fd, doc, *, create=False):
    """Publish choices only from a persisted, verified checkpoint under the task lock."""
    offer = _owner_offer(doc)
    name = f"budget-offer-{_offer_origin(doc)['generation']}.json"
    raw = rs.canonical_json_bytes(offer)
    if create and name not in os.listdir(fd):
        rs._atomic_write_dirfd(fd, name, raw, allow_replace=False)
    _require(rs._read_private_file_dirfd(fd, name) == raw, "offer changed, do not apply")
    return dict(offer=offer, offer_sha256=rs.sha256_bytes(raw), message_pl=owner_message(offer))


def _validate_choice(ledger, grant):
    offer = _owner_offer(ledger)
    _require(grant.get("offer_sha256") == rs.sha256_bytes(rs.canonical_json_bytes(offer)),
             "stale or missing offer, obtain a fresh decision")
    choice = grant.get("choice")
    if choice == "custom":
        _require(grant["decision"] == "CUSTOM", "custom choice requires explicit custom amounts")
        _resources(grant["deltas"])
        return
    _require(type(choice) is int and 1 <= choice <= 4, "choose one available option")
    expected = offer["options"][choice-1]
    _require(grant["decision"] == ("PAUSE_ONLY" if choice == 4 else "GRANTED")
             and _resources(grant["deltas"]) == expected["deltas"], "decision differs from saved offer")


def format_polish_extension_question(ledger: dict, req: dict, *, state_dir: str = "") -> str:
    b = evaluate_budget(ledger)
    mins = req["minimum_deltas"]
    need_parts = []
    if mins.get("full_starts"):
        need_parts.append(f"+{mins['full_starts']} FULL")
    if mins.get("local_starts"):
        need_parts.append(f"+{mins['local_starts']} startów lokalnych")
    if mins.get("local_test_seconds"):
        need_parts.append(f"+{mins['local_test_seconds']} s testów")
    if mins.get("active_seconds"):
        need_parts.append(f"+{mins['active_seconds']} s czasu aktywnego")
    need_str = ", ".join(need_parts) or "brak dodatkowych limitów"
    loc = state_dir or f"<private-state>/{ledger['task_id']}"
    return (
        f"Wstrzymuję nowe zmiany przed naruszeniem rezerwy. "
        f"Zakończono [{', '.join(req['completed_ids']) or 'brak'}]. "
        f"Pozostało [{', '.join(req['remaining_ids']) or 'brak'}]. "
        f"Wykorzystano [active={b['usage']['active_seconds']}s, test={b['usage']['local_test_seconds']}s, "
        f"starts={b['usage']['local_starts']}, FULL={b['usage']['full_starts']}], "
        f"zarezerwowano [active={b['reserved']['active_seconds']}s, test={b['reserved']['local_test_seconds']}s, "
        f"starts={b['reserved']['local_starts']}, FULL={b['reserved']['full_starts']}; "
        f"rezerwa chroniona: active={b['protected_reserve']['active_seconds']}s, "
        f"test={b['protected_reserve']['local_test_seconds']}s, "
        f"starts={b['protected_reserve']['local_starts']}, FULL={b['protected_reserve']['full_starts']}], "
        f"dostępne [active={b['usable']['active_seconds']}s, test={b['usable']['local_test_seconds']}s, "
        f"starts={b['usable']['local_starts']}, FULL={b['usable']['full_starts']}]. "
        f"Na najbliższy zakres potrzeba dodatkowo [{need_str}; {req['reason']}]. "
        f"Stan zapisany w [{loc}] (request_id={req['request_id']}, generation={ledger['generation']}). "
        f"Czy przyznajesz wskazane rozszerzenie, wybierasz własną kwotę, pozostawiasz zadanie w pauzie "
        f"czy zlecasz przekazanie dotychczasowej pracy bez publikacji?"
    )


def _validate_id_list(values, label: str) -> list[str]:
    _require(isinstance(values, list) and len(values) <= 128, f"invalid {label}")
    return [_require_text(v, f"{label}[]", max_len=256) for v in values]


def request_extension(
    ledger: dict,
    *,
    request_id: str,
    event_id: str,
    expected_generation: int,
    completed_ids: list[str],
    remaining_ids: list[str],
    minimum_deltas: dict,
    reason: str,
    state_dir: str = "",
    at: str | None = None,
    proposal: dict | None = None,
    context=None,
) -> dict:
    """Prepare a pause. Only the durable transaction may expose the saved offer."""
    _require_active_writer(ledger)
    _require(not ledger["closed"], "closed task")
    _require(binding_limit(ledger),
             "no extension for estimates")
    rs.validate_id(request_id, "request_id")
    _require_text(reason, "extension reason", max_len=512)
    comp = _validate_id_list(completed_ids, "completed_ids")
    rem = _validate_id_list(remaining_ids, "remaining_ids")
    _require(isinstance(minimum_deltas, dict) and set(minimum_deltas.keys()).issubset(GRANT_DELTA_KEYS),
             "invalid minimum_deltas")
    norm_min: dict[str, float | int] = {}
    for k, v in minimum_deltas.items():
        norm_min[k] = _require_nonneg_int(v, f"minimum_deltas.{k}") if k in ("local_starts", "full_starts") else _require_nonneg_sec(v, f"minimum_deltas.{k}")
    ts = at or rs.utc_now()
    existing_pending = ledger.get("pending_extension_request")
    opening = None
    for e in ledger["events"]:
        if e["op"] == "extension_request" and e["detail"]["request_id"] == request_id:
            _require(e["event_id"] == event_id, "duplicate extension request")
            ts = e["at"]
            opening = e["detail"]
    if existing_pending and not existing_pending.get("resolved"):
        is_replay = any(ev["event_id"] == event_id and ev["op"] == "extension_request" for ev in ledger["events"])
        _require(is_replay, "unresolved pending_extension_request already exists")
    req = {
        "request_id": request_id,
        "task_id": ledger["task_id"],
        "requested_at_generation": expected_generation,
        "completed_ids": comp,
        "remaining_ids": rem,
        "minimum_deltas": norm_min,
        "reason": reason,
        "state_dir": state_dir,
        "requested_at": ts,
        "resolved": False,
    }
    if opening is not None:
        if "pause_clock" in opening:
            req["pause_clock"] = copy.deepcopy(opening["pause_clock"])
    elif not ledger["paused"]:
        req["pause_clock"] = dict(monotonic_s=round(time.monotonic(), 3), boot_id=current_boot_id())
        _require(req["pause_clock"]["boot_id"], "missing owner pause clock")
    if proposal is not None:
        owed = _fundable_units(ledger, context=context)
        if ledger["units"] and opening is None:
            view = _clock_view(ledger)
            available = evaluate_budget(view)["free"]
            targets = [unit_balance(view, uid, sampled=True) for uid in (owed or ledger["units"])
                       if not ledger["units"][uid]["closed"] and not ledger["units"][uid]["returned"]]
            for child, parent in (("full_starts", "local_starts"), ("local_test_seconds", "active_seconds")):
                if not any(_metric_units(parent, b[parent]) + _metric_units(parent, available[parent])
                           > _metric_units(child, b[child]) for b in targets):
                    available[child] = 0
            _require(not targets or not any(value and available[k] for k, value in norm_min.items()),
                     "apply free parent capacity first and recalculate the remaining shortfall")
        req["proposal"] = _proposal(proposal, norm_min)
    if _append_event(ledger, event_id=event_id, op="extension_request", detail=req, expected_generation=expected_generation, at=ts):
        ledger["pending_extension_request"] = req
        if not ledger.get("paused"):
            ledger["paused"] = True
            ledger["active_pause_started_at"] = ts
            ledger["active_pause_monotonic"] = req["pause_clock"]["monotonic_s"]
            ledger["active_pause_boot_id"] = req["pause_clock"]["boot_id"]
    return {"request": copy.deepcopy(req)}


def apply_owner_grant(
    ledger: dict,
    *,
    grant: dict,
    event_id: str,
    expected_generation: int,
    at: str | None = None,
) -> dict:
    """Apply an explicit owner budget decision at most once under exclusive active ownership.

    Never alters immutable SIZE_LIMITS, never clears 3-attempt cause streaks, never resets spend,
    and never grants publication authority.
    """
    _require_active_writer(ledger)
    _require(isinstance(grant, dict), "grant must be an object")
    ts = at or rs.utc_now()
    # Replay check before generation check.
    for existing in ledger["events"]:
        if existing["event_id"] == event_id:
            if existing["op"] == "owner_grant" and existing["detail"] == grant:
                return evaluate_budget(ledger)
            raise LedgerError(f"conflicting duplicate event_id: {event_id}")
    _validate_grant_entry(grant, task_id=ledger["task_id"], max_generation=expected_generation)
    offered = _offer_origin(ledger)["generation"] if "choice" in grant else expected_generation
    _require(grant["issued_at_generation"] == offered, "stale or mismatched grant generation")
    existing_ids = {g["grant_id"] for g in ledger.get("grants") or []}
    _require(grant["grant_id"] not in existing_ids, f"duplicate grant_id rejected: {grant['grant_id']}")
    pending = ledger.get("pending_extension_request")
    _require(ledger.get("paused") and pending and not pending["resolved"], "no outstanding owner question")
    _require(grant["approved_by"] == "owner", "unverified approver")
    if pending is not None and not pending.get("resolved"):
        _require(grant["request_id"] == pending["request_id"], "grant request_id does not match pending extension request")
    if "proposal" in pending or "choice" in grant:
        _validate_choice(ledger, grant)
    minimum = pending["minimum_deltas"]
    paid = {k: sum(_s_to_ms(g["deltas"].get(k, 0)) for g in [*ledger["grants"], grant]
                   if g["request_id"] == pending["request_id"]) for k in minimum}
    covered = (grant["decision"] in ("GRANTED", "CUSTOM")
               and all(paid[k] >= _s_to_ms(v) for k, v in minimum.items()))
    # A request can share the active pause clock with an independent hold.
    # Older ledgers have no separate hold field. Read the actual transition.
    manual = next((e["op"] != "pause_end" for e in reversed(ledger["events"])
                   if e["op"] in ("pause_begin", "owner_stop", "pause_end")), False)
    if covered and not manual:
        measurement = _measure_pause(ledger, None, None)
        if "pause_clock" not in pending:
            # Older automatic requests stored their anchors only on the active ledger.
            # Carry them forward in the new closing event, never rewrite the opening.
            measurement["legacy_clock"] = _legacy_pause_clock(ledger)
    if _append_event(ledger, event_id=event_id, op="owner_grant", detail=grant, expected_generation=expected_generation, at=ts):
        ledger.setdefault("grants", []).append(copy.deepcopy(grant))
        if covered:
            pending["resolved"] = True
        if covered and not manual:
            _record_pause_end(ledger, _auto_event(ledger, "paid-" + grant["grant_id"]), ledger["generation"], ts, measurement)
    return evaluate_budget(ledger)


def _legacy_pause_clock(ledger):
    pending = ledger["pending_extension_request"]
    _require(ledger["paused"] and pending and not pending["resolved"] and "pause_clock" not in pending
             and ledger["active_pause_started_at"] == pending["requested_at"], "not an open legacy budget pause")
    return dict(request_id=pending["request_id"], boot_id=ledger["active_pause_boot_id"],
                monotonic_s=ledger["active_pause_monotonic"])


def _measure_pause(ledger, duration_seconds, monotonic_s):
    # A caller estimate may corroborate this clock but cannot replace it.
    boot = current_boot_id()
    start = _s_to_ms(ledger["active_pause_monotonic"])
    end = _s_to_ms(time.monotonic() if monotonic_s is None else monotonic_s)
    _require(boot and boot == ledger["active_pause_boot_id"] and end >= start,
             "pause clock unavailable or changed, reconcile before resuming")
    if duration_seconds is not None:
        _require(_s_to_ms(duration_seconds) == end - start, "supplied duration differs from measured owner pause")
    return dict(duration_seconds=_ms_to_s(end - start), boot_id=boot, start_ms=start, end_ms=end)


def begin_owner_pause(ledger: dict, *, event_id: str, expected_generation: int, reason: str, at: str | None = None, monotonic_s: float | None = None) -> None:
    _require_active_writer(ledger)
    _require(not ledger["pending_handoff"] and not ledger["closed"], "pause requires active ownership")
    _require_text(reason, "pause reason", max_len=256)
    if ledger["paused"]:
        last = next((e for e in reversed(ledger["events"]) if e["op"] in ("pause_begin", "owner_stop", "resume_wait", "pause_end")), None)
        if last and last["op"] in ("pause_begin", "resume_wait") and last["detail"].get("transfer"):
            _append_event(ledger, event_id=event_id, op="owner_stop", detail=dict(reason=reason, stop_anchor=dict(
                boot_id=ledger["active_pause_boot_id"], monotonic_s=ledger["active_pause_monotonic"])),
                expected_generation=expected_generation, at=at)
            return
        _require(last is None or last["op"] == "pause_end", "task is already paused")
        _append_event(ledger, event_id=event_id, op="owner_stop", detail=dict(reason=reason, stop_anchor=dict(boot_id=ledger["active_pause_boot_id"],
                      monotonic_s=ledger["active_pause_monotonic"])),
                      expected_generation=expected_generation, at=at)
        return
    ts = at or rs.utc_now()
    mono = round(time.monotonic() if monotonic_s is None else float(monotonic_s), 3)
    bid = current_boot_id()
    _require(bid, "missing owner pause clock")
    detail = {"reason": reason, "started_at": ts, "monotonic_s": mono, "boot_id": bid}
    if _append_event(ledger, event_id=event_id, op="pause_begin", detail=detail, expected_generation=expected_generation, at=ts):
        ledger["paused"] = True
        ledger["active_pause_started_at"] = ts
        ledger["active_pause_monotonic"] = mono
        ledger["active_pause_boot_id"] = bid


def end_owner_pause(ledger: dict, *, transfer=None, event_id: str, expected_generation: int, at: str | None = None, monotonic_s: float | None = None, duration_seconds: float | None = None) -> float:
    _require_active_writer(ledger)
    _require(not ledger["pending_handoff"] and not ledger["closed"], "pause requires active ownership")
    _require(bool(ledger.get("paused")), "task is not paused")
    _require(transfer_wait(ledger) == transfer, "specific transfer decision required")
    pending = ledger.get("pending_extension_request")
    _require(not (pending and not pending.get("resolved")),
             "cannot unpause while an extension request is unresolved")
    ts = at or rs.utc_now()
    measurement = _measure_pause(ledger, duration_seconds, monotonic_s)
    return _record_pause_end(ledger, event_id, expected_generation, ts, measurement)


def _record_pause_end(ledger, event_id, expected_generation, ts, measurement):
    dur_s = measurement["duration_seconds"]
    detail = {"ended_at": ts, **measurement}
    if _append_event(ledger, event_id=event_id, op="pause_end", detail=detail, expected_generation=expected_generation, at=ts):
        ledger["paused"] = False
        ledger.setdefault("pauses", []).append({"started_at": ledger.get("active_pause_started_at"), **detail})
        ledger["usage"]["owner_pause_seconds"] = _add_s(ledger["usage"].get("owner_pause_seconds", 0.0), dur_s)
        ledger["active_pause_started_at"] = None
        ledger["active_pause_monotonic"] = None
        ledger["active_pause_boot_id"] = None
    return dur_s


def _reconciled_copy(original, proof, digest):
    """Import one independently witnessed decision at its original generation.

    Historical requests and grants are immutable. The new owner question was
    recorded separately during a manual pause because the old CLI could not
    express the corrected minimum. Never expose a partially migrated object.
    """
    ledger = copy.deepcopy(original)
    _validate_ledger(ledger)
    _require_active_writer(ledger)
    _require(not ledger["closed"] and not ledger["pending_handoff"], "task unavailable")
    _require(set(proof) == {"schema", "writer", "ledger_sha256", "review_sha256", "review_generation",
             "prior_limits", "prior_request", "corrected_minimum", "prior_grant", "sources", "grant",
             "minimum", "pause_seconds", "anchor_monotonic", "charges", "consumed_final", "protected_reserve"}
             and proof["schema"] == 1 and proof["writer"] == ledger["writer"]["id"], "wrong reconciliation scope")
    grant = proof["grant"]
    gen = ledger["generation"]
    _validate_grant_entry(grant, task_id=ledger["task_id"], max_generation=gen)
    _require(grant["issued_at_generation"] == gen and grant["decision"] in ("CUSTOM", "GRANTED")
             and grant["approved_by"] == "owner", "missing or stale owner decision")
    _require(proof["prior_limits"] == {k: effective_limits(ledger)[k] for k in GRANT_DELTA_KEYS},
             "unexpected prior limits")
    pending = ledger["pending_extension_request"]
    _require(pending and not pending["resolved"] and pending["request_id"] == proof["prior_request"]
             and pending["task_id"] == ledger["task_id"] and grant["request_id"] != pending["request_id"],
             "old request mismatch")
    old = [g for g in ledger["grants"] if g["request_id"] == pending["request_id"]]
    _require(len(old) == 1 and old[0]["grant_id"] == proof["prior_grant"]
             and old[0]["approved_by"] == "owner" and old[0]["deltas"].keys() == {"full_starts"}
             and any(e["op"] == "extension_request" and e["detail"] == pending for e in ledger["events"]),
             "unproven historical request or grant")
    corrected = proof["corrected_minimum"]
    _require(set(corrected) == {"full_starts", "local_test_seconds"} and corrected["local_test_seconds"] == 0
             and 0 < _require_nonneg_int(corrected["full_starts"], "minimum") <= old[0]["deltas"]["full_starts"]
             and pending["minimum_deltas"]["local_test_seconds"] > 0, "uncovered historical minimum")
    _require(ledger["paused"] and ledger["events"][-1]["op"] == "pause_begin"
             and grant["request_id"] in ledger["events"][-1]["detail"]["reason"]
             and not any(g["request_id"] == grant["request_id"] for g in ledger["grants"]),
             "no matching manual pause")
    _require(not any(ledger["reserved"].values()) and all(x["status"] != "running" for x in ledger["launches"].values()),
             "pending work during migration")
    final = ledger["launches"][proof["consumed_final"]]
    _require(final["status"] == "completed" and final["level"] == "FULL"
             and final["outcome"] in ("PASS", "COVERAGE_GAP") and final["report_sha256"]
             and ledger["reservations"][final["reservation_id"]]["purpose"] == "final_candidate",
             "missing previous final")
    reserve = _gate_reserve(proof["protected_reserve"])
    _require(all(reserve[k] >= ledger["protected_reserve"][k] for k in reserve), "protection reduced")
    charges = _normalize_reserve(proof["charges"])
    pause = _require_nonneg_sec(proof["pause_seconds"], "pause")
    anchor = _require_nonneg_sec(proof["anchor_monotonic"], "anchor")
    _require(_s_to_ms(anchor) >= _s_to_ms(ledger["active_pause_monotonic"]) + _s_to_ms(pause), "invalid pause")
    minimum = proof["minimum"]
    _require(isinstance(minimum, dict) and set(minimum).issubset(GRANT_DELTA_KEYS), "invalid minimum")
    for k, v in minimum.items():
        (_require_nonneg_int if k.endswith("_starts") else _require_nonneg_sec)(v, k)
    _require(any(minimum.values()) and all(grant["deltas"].get(k, 0) >= v for k, v in minimum.items()),
             "insufficient extension")
    # We keep the original owner decision intact, including its issued generation.
    # The correction and pause disposition are committed in the same CAS write.
    ledger["pending_extension_request"] = dict(
        request_id=grant["request_id"], task_id=ledger["task_id"], requested_at_generation=gen,
        minimum_deltas=minimum, resolved=True, reason=grant["reason"], requested_at=ledger["active_pause_started_at"],
        completed_ids=pending["completed_ids"], remaining_ids=pending["remaining_ids"], state_dir="")
    _append_event(ledger, event_id="import-" + grant["grant_id"], op="owner_grant", detail=grant,
                  expected_generation=gen, at=grant["at"])
    ledger["grants"].append(copy.deepcopy(grant))
    # The separately witnessed historical interval predates the new live clock.
    _record_pause_end(ledger, _auto_event(ledger, "paid-" + grant["grant_id"]), ledger["generation"], grant["at"],
                      dict(duration_seconds=pause))
    detail = dict(proof_sha256=digest, previous_request=pending["request_id"], corrected_minimum=corrected,
                  resolved_by=old[0]["grant_id"], request=ledger["pending_extension_request"], sources=proof["sources"],
                  prior_limits=proof["prior_limits"], prior_ledger=proof["ledger_sha256"], charges=charges,
                  consumed_final=proof["consumed_final"], protected_reserve=reserve, anchor_monotonic=anchor,
                  boot_id=original["active_pause_boot_id"])
    _append_event(ledger, event_id="reconcile-" + pending["request_id"], op="reconcile_extension",
                  detail=detail, expected_generation=ledger["generation"])
    ledger["protected_reserve"] = reserve
    for k, v in charges.items():
        ledger["usage"][k] = _add_s(ledger["usage"][k], v) if k.endswith("_seconds") else ledger["usage"][k] + v
    ledger["clock"] = dict(boot_id=detail["boot_id"], monotonic=anchor,
                           active_ms=_s_to_ms(ledger["usage"]["active_seconds"]), excluded_ms=_excluded_ms(ledger))
    _validate_ledger(ledger)
    return ledger


def reconcile_extension(task_dir: Path, *, proof_rel: str, proof_sha256: str) -> dict:
    """One offline import. The coordinator must verify the proof digest independently."""
    task_fd, lock = _open_checked_task_dir(task_dir, write=True)
    try:
        proof = rs.strict_json_loads(rs.verify_evidence_file(task_fd, proof_rel, proof_sha256))
        raw = rs._read_private_file_dirfd(task_fd, LEDGER_FILE)
        old = rs.strict_json_loads(raw)
        _validate_ledger(old)
        review = rs.read_state_file(task_fd)
        _require(old["task_id"] == review["task_id"] == task_dir.name and old["writer"]["active"]
                 and all(old["writer"][k] == v for k, v in review["writer"].items())
                 and not review["closed"] and review["generation"] == proof["review_generation"]
                 and hashlib.sha256(rs._read_private_file_dirfd(task_fd, rs.STATE_FILE)).hexdigest() == proof["review_sha256"],
                 "review authority mismatch")
        _require(set(proof["sources"]) == {"historic", "question", "decision"}, "incomplete owner evidence")
        for item in proof["sources"].values():
            rs.verify_evidence_file(task_fd, item["path"], item["sha256"])
        prior = [e for e in old["events"] if e["op"] == "reconcile_extension"
                 and e["detail"]["previous_request"] == proof["prior_request"]]
        if prior:
            _require(len(prior) == 1 and prior[0]["detail"]["proof_sha256"] == proof_sha256
                     and proof["grant"] in old["grants"], "conflicting reconciliation")
            updated = old
        else:
            _require(hashlib.sha256(raw).hexdigest() == proof["ledger_sha256"], "ledger changed before import")
            updated = _reconciled_copy(old, proof, proof_sha256)
        _save_ledger_locked(task_fd, updated, expected_on_disk_generation=old["generation"])
        return {"generation": updated["generation"], "applied": not prior, "budget": evaluate_budget(updated)}
    finally:
        os.close(lock)
        os.close(task_fd)


def record_passive_ci_wait(
    ledger: dict,
    *,
    event_id: str,
    expected_generation: int,
    duration_seconds: float,
    kind: str = "normal",
    run_id: str = "",
) -> dict:
    _require(kind in ("normal", "flatpak"), "invalid passive CI wait kind")
    dur_s = _require_nonneg_sec(duration_seconds, "passive CI duration_seconds")
    ceiling = FLATPAK_CI_CEILING_S if kind == "flatpak" else NORMAL_CI_CEILING_S
    total_s = _add_s(ledger["usage"].get("passive_ci_seconds", 0.0), dur_s)
    _require(_s_to_ms(total_s) <= _s_to_ms(ceiling), f"passive CI wait ceiling exceeded ({ceiling}s)")
    detail = {"kind": kind, "duration_seconds": dur_s, "run_id": run_id}
    if _append_event(ledger, event_id=event_id, op="passive_ci_wait", detail=detail, expected_generation=expected_generation):
        ledger["usage"]["passive_ci_seconds"] = total_s
        ledger.setdefault("passive_ci_waits", []).append(detail)
    return {"passive_ci_seconds": total_s, "ceiling_seconds": ceiling}


def release_writer(ledger: dict, *, event_id: str, expected_generation: int, to_client: str | None = None) -> None:
    _require_active_writer(ledger)
    _require(not ledger["closed"] and to_client, "explicit recipient required")
    if to_client is not None:
        _require(to_client in ("codex", "antigravity"), "invalid to_client")
    detail = {"prev_writer": ledger["writer"]["id"], "to_client": to_client}
    if _append_event(ledger, event_id=event_id, op="release", detail=detail, expected_generation=expected_generation):
        ledger["writer"]["active"] = False
        if to_client is not None:
            ledger["pending_handoff"] = {
                "expected_generation": ledger["generation"],
                "from_client": ledger["writer"]["client"],
                "from_id": ledger["writer"]["id"],
                "to_client": to_client,
                "released_at": ledger["events"][-1]["at"],
            }


def claim_writer(
    ledger: dict,
    *,
    client: str,
    writer_id: str,
    event_id: str,
    expected_generation: int,
    boot_id_fn=current_boot_id,
    starttime_fn=read_process_starttime,
) -> None:
    """Only a released coordinator can be succeeded. CLI process lifetimes are incidental."""
    _require(client in ("codex", "antigravity"), "invalid client")
    writer_id = rs.validate_id(writer_id, "writer")
    ph = ledger.get("pending_handoff")
    if isinstance(ph, dict) and ph.get("to_client"):
        _require(ph["to_client"] == client, f"pending handoff targets {ph['to_client']}, not {client}")
    prev = ledger["writer"]
    _require(not prev.get("active"), "cannot take an active coordinator's task")
    _require(not ledger["closed"] and ph, "a released handoff is required")
    detail = {"client": client, "writer": writer_id}
    if _append_event(ledger, event_id=event_id, op="claim", detail=detail, expected_generation=expected_generation):
        ledger["writer"] = {
            "client": client,
            "id": writer_id,
            "active": True,
            "boot_id": boot_id_fn(),
            "pid": os.getpid(),
            "starttime": starttime_fn(os.getpid()),
        }
        ledger["pending_handoff"] = None
        ledger.setdefault("writer_history", []).append({"client": client, "id": writer_id})


def decide_resume(
    *,
    writer_liveness: str,
    has_reservation: bool,
    edited: bool,
    launched: bool,
    report_complete: bool,
    counters_behind: bool,
    worker_alive: bool,
    evidence_corrupt: bool,
    disk_error: bool,
) -> str:
    """Implement the T3.4 durable resume decision table."""
    if evidence_corrupt or disk_error or writer_liveness == "unknown":
        return "BLOCKED_RECONCILE"
    if writer_liveness == "alive" or worker_alive:
        return "READ_ONLY_WAIT_LIVE"
    if report_complete and counters_behind:
        return "RECONCILE_ONCE_NO_RERUN"
    if launched and not worker_alive and not report_complete:
        return "RECORD_INTERRUPTED_RESERVE_FRESH"
    if edited and not report_complete:
        return "EXECUTE_OWED_CHECKS"
    if has_reservation and not edited and not launched:
        return "RESUME_OR_CANCEL_RESERVATION"
    return "READY"


def _validate_manifest_rel_path(rel_path: str) -> str:
    _require(isinstance(rel_path, str) and bool(rel_path) and "\x00" not in rel_path, "invalid manifest path")
    _require(not any(ord(ch) < 0x20 or ord(ch) == 0x7F for ch in rel_path), f"control character rejected in path: {rel_path!r}")
    _require(not rel_path.startswith(('"', "/")) and "\\" not in rel_path, f"absolute, quoted, or backslash path rejected: {rel_path}")
    parts = rel_path.split("/")
    _require(all(p not in ("", ".", "..", ".git") for p in parts), f"unsafe manifest path segment: {rel_path}")
    return "/".join(parts)


def decide_partial_patch_recovery(
    manifest: list[dict],
    observed_states: dict[str, dict],
    *,
    exclusive_lock: bool,
    has_verified_backup: bool,
    has_reservation: bool,
) -> dict:
    """Classify half-applied patch safely. Any third state/user edit/missing proof blocks."""
    if not (exclusive_lock and has_verified_backup and has_reservation):
        return {"action": "conflict_stop", "reason": "missing_lock_backup_or_reservation", "paths": []}
    to_complete: list[str] = []
    started = False
    conflicts: list[str] = []
    seen: set[str] = set()
    for entry in manifest:
        path = _validate_manifest_rel_path(entry["path"])
        if path in seen:
            return {"action": "conflict_stop", "reason": "duplicate_manifest_path", "paths": [path]}
        seen.add(path)
        for side in ("old", "new"):
            mode = entry[side].get("mode")
            if entry[side].get("exists") and mode not in ALLOWED_FILE_MODES:
                conflicts.append(path)
        if path in conflicts:
            continue
        obs = observed_states.get(path)
        if obs is None or obs.get("is_symlink") or obs.get("unsupported"):
            conflicts.append(path)
            continue
        if obs.get("exists") and obs.get("mode") not in ALLOWED_FILE_MODES:
            conflicts.append(path)
            continue
        work = (obs["exists"], obs["mode"], obs["sha256"])
        staged = (obs.get("index_mode"), obs["index_oid"])
        sides = (entry["old"], entry["new"])
        known_work = [(s["exists"], s["mode"], s["sha256"]) for s in sides]
        known_index = [(s["mode"], s["index_oid"]) for s in sides]
        if work not in known_work or staged not in known_index:
            conflicts.append(path)
        else:
            # One side alone can prove that this edit has started, even if every path needs work.
            if work != known_work[0] or staged != known_index[0]:
                started = True
            if work != known_work[1] or staged != known_index[1]:
                to_complete.append(path)
    if conflicts:
        return {"action": "conflict_stop", "reason": "third_state_or_user_edit_detected", "paths": sorted(set(conflicts))}
    return {"action": "complete_owned_fragments", "reason": "all_paths_proven_old_or_new",
            "paths": sorted(to_complete), "started": started}


def _clean_git_env() -> dict[str, str]:
    env = {"PATH": os.environ.get("PATH", "/usr/bin:/bin"), "LC_ALL": "C.UTF-8", "GIT_TERMINAL_PROMPT": "0"}
    return env


def _git_index_map(repo_root: Path) -> tuple[dict[str, tuple[str, str]], list[str]]:
    """Read Git index entries safely via clean env. Returns (path -> (mode, oid), unmerged_paths)."""
    res = sp.run(["git", "-C", str(repo_root), "ls-files", "-s", "-z"], env=_clean_git_env(), capture_output=True, check=True)
    entries: dict[str, tuple[str, str]] = {}
    unmerged: list[str] = []
    for rec in res.stdout.split(b"\0"):
        if not rec:
            continue
        meta, raw_path = rec.split(b"\t", 1)
        mode, oid, stage = meta.decode("ascii").split()
        path = raw_path.decode("utf-8")
        if stage != "0":
            unmerged.append(path)
        else:
            entries[path] = (mode, oid)
    return entries, unmerged


def _inspect_repo_file_nofollow(repo_root: Path, rel_path: str, index_map: dict[str, tuple[str, str]], *, capture=False) -> dict:
    parts = _validate_manifest_rel_path(rel_path).split("/")
    dir_fd = os.open(repo_root, os.O_RDONLY | os.O_DIRECTORY | os.O_NOFOLLOW | getattr(os, "O_CLOEXEC", 0))
    idx_entry = index_map.get(rel_path)
    idx_oid = idx_entry[1] if idx_entry else None
    idx_mode = idx_entry[0] if idx_entry else None
    try:
        for seg in parts[:-1]:
            try:
                nxt = os.open(seg, os.O_RDONLY | os.O_DIRECTORY | os.O_NOFOLLOW | getattr(os, "O_CLOEXEC", 0), dir_fd=dir_fd)
            except FileNotFoundError:
                return {"exists": False, "mode": None, "sha256": None, "index_oid": idx_oid, "index_mode": idx_mode}
            except OSError as exc:
                if exc.errno in (errno.ELOOP, errno.ENOTDIR):
                    return {"exists": True, "mode": "120000", "sha256": None, "index_oid": idx_entry[1] if idx_entry else None, "is_symlink": True, "unsupported": True}
                raise
            os.close(dir_fd)
            dir_fd = nxt
            ast = os.fstat(dir_fd)
            amode = stat.S_IMODE(ast.st_mode)
            _require(not ((amode & 0o022) and not (amode & stat.S_ISVTX)),
                     f"unsafe writable ancestor directory: {seg}")
        leaf = parts[-1]
        try:
            st = os.lstat(leaf, dir_fd=dir_fd)
        except FileNotFoundError:
            return {"exists": False, "mode": None, "sha256": None, "index_oid": idx_oid, "index_mode": idx_mode}
        if stat.S_ISLNK(st.st_mode):
            return {"exists": True, "mode": "120000", "sha256": None, "index_oid": idx_oid, "is_symlink": True, "unsupported": True}
        if not stat.S_ISREG(st.st_mode):
            return {"exists": True, "mode": oct(stat.S_IFMT(st.st_mode)), "sha256": None, "index_oid": idx_oid, "unsupported": True}
        if idx_entry and idx_entry[0] not in ALLOWED_FILE_MODES:
            return {"exists": True, "mode": idx_entry[0], "sha256": None, "index_oid": idx_oid, "unsupported": True}
        mode_str = "100755" if (st.st_mode & 0o111) else "100644"
        fd = os.open(leaf, os.O_RDONLY | os.O_NOFOLLOW | getattr(os, "O_CLOEXEC", 0), dir_fd=dir_fd)
        try:
            data = bytearray()
            while True:
                chunk = os.read(fd, 65536)
                if not chunk:
                    break
                data.extend(chunk)
        finally:
            os.close(fd)
        result = dict(exists=True, mode=mode_str, sha256=hashlib.sha256(data).hexdigest(),
                      index_oid=idx_oid, index_mode=idx_mode)
        if capture:
            result["data_hex"] = data.hex()
            result["permissions"] = stat.S_IMODE(st.st_mode)
        return result
    finally:
        os.close(dir_fd)


def _reconstruct(repo, manifest, payloads, original, index_map, observed):
    """Prove the old tree and every target byte privately, without mutating Git."""
    info = rs.inspect_repo(str(repo))
    fmt = info["object_format"]
    tree = rs.validate_oid(original["tree"], fmt, "backup tree")
    before = {}
    for line in rs.git_bytes(repo, "ls-tree", "-r", "-z", tree).split(b"\0"):
        if not line:
            continue
        meta, name = line.split(b"\t", 1)
        mode, kind, oid = meta.decode().split()
        _require(kind == "blob" and mode in ALLOWED_FILE_MODES, "unsupported recovery tree")
        before[os.fsdecode(name)] = (mode, oid)
    paths = {m["path"] for m in manifest}
    _require(original["paths"] == sorted(paths) and len(paths) == len(manifest) and paths,
             "recovery scope mismatch")
    _require(original.get("manifest_sha256") == rs.sha256_bytes(rs.canonical_json_bytes(manifest)),
             "manifest was not bound before editing")
    extras = {os.fsdecode(p) for p in rs.git_bytes(repo, "ls-files", "--others", "--exclude-standard", "-z").split(b"\0") if p}
    _require(extras <= paths, "unrelated untracked change")
    _require(all(not p or p.startswith(b"H ") for p in rs.git_bytes(repo, "ls-files", "-v", "-z").split(b"\0")),
             "unsupported index flags")
    for p in (before.keys() | index_map.keys()) - paths:
        _require(before.get(p) == index_map.get(p), "unrelated staged change")
        cur = _inspect_repo_file_nofollow(repo, p, index_map)
        mode, oid = before[p]
        _require(cur["mode"] == mode and cur["sha256"] == rs.sha256_bytes(rs.git_bytes(repo, "cat-file", "blob", oid)),
                 "unrelated worktree change")
    for item in manifest:
        p = item["path"]
        old, new = item["old"], item["new"]
        for side in (old, new):
            if not side["exists"]:
                _require(all(side[k] is None for k in ("mode", "sha256", "index_oid")), "invalid absent file")
                continue
            data = rs.git_bytes(repo, "cat-file", "blob", rs.validate_oid(side["index_oid"], fmt, "original blob")) if side is old else payloads.get(p)
            _require(isinstance(data, bytes) and side["sha256"] == rs.sha256_bytes(data)
                     and rs._blob_oid_bytes(data, fmt) == side["index_oid"], "reconstructed content mismatch")
        _require(before.get(p) == ((old["mode"], old["index_oid"]) if old["exists"] else None), "wrong original state")
    snapshot = {}
    for p, expected in observed.items():
        current = _inspect_repo_file_nofollow(repo, p, index_map, capture=True)
        _require(all(current.get(k) == v for k, v in expected.items()), "input drift during backup")
        if current["index_oid"]:
            current["index_hex"] = rs.git_bytes(repo, "cat-file", "blob", current["index_oid"]).hex()
        snapshot[p] = current
    return snapshot


def execute_partial_patch_recovery(task_dir, repo_root, manifest, **kwargs):
    import checkpoint
    with checkpoint.exclusive(Path(repo_root).absolute(), Path(task_dir)):
        return _recover(task_dir, repo_root, manifest, **kwargs)


def _recover(
    task_dir: Path,
    repo_root: Path,
    manifest: list[dict],
    *,
    payloads: dict[str, bytes],
    backup_path: Path,
    expected_backup_sha256: str,
    reservation_id: str,
    event_id: str,
    expected_generation: int,
    apply_changes: bool = True,
) -> dict:
    """Safely complete proven old->new fragments on real files and Git index; stop on any third state."""
    repo_root = Path(repo_root).absolute()
    _require(repo_root.is_dir() and not repo_root.is_symlink(), "invalid repo_root")
    rs._ensure_not_overlapping(task_dir, [repo_root, repo_root / ".git"])
    # Verify backup hash via ancestor + O_NOFOLLOW private read before locking/writing.
    bp = Path(backup_path).absolute()
    _require(bp.is_absolute() and ".." not in bp.parts, "unsafe backup path")
    try:
        rs._check_ancestor_permissions(bp.parent)
    except rs.ReviewError as exc:
        raise LedgerError(str(exc)) from None
    bp_fd = rs._open_dir_nofollow(bp.parent)
    try:
        backup_bytes = rs._read_private_file_dirfd(bp_fd, bp.name, max_bytes=rs.MAX_REPORT_BYTES)
    finally:
        os.close(bp_fd)
    has_backup = hashlib.sha256(backup_bytes).hexdigest() == expected_backup_sha256
    # Hold exclusive task lock across ledger read, inspection, mutations, update-index, and save.
    task_fd, lock_fd = _open_checked_task_dir(task_dir, write=True, repo_root=repo_root)
    try:
        raw_led = rs._read_private_file_dirfd(task_fd, LEDGER_FILE)
        ledger = rs.strict_json_loads(raw_led)
        _validate_ledger(ledger)
        _require(ledger["generation"] == expected_generation, "stale task generation")
        _require_active_writer(ledger)
        res_entry = ledger["reservations"].get(reservation_id)
        _require(rs.STATE_FILE in os.listdir(task_fd), "paired review required for recovery")
        review = rs.read_state_file(task_fd)
        _require(review["checkout_path"] == str(repo_root) and not review["pending_handoff"]
                 and not review["closed"], "wrong recovery owner or checkout")

        def confirm_checkout():
            _require(rs.read_state_file(task_fd) == review and rs._linked(task_fd, review) == ledger,
                     "recovery identity changed")

        confirm_checkout()
        _require(rs.HANDOFF_TX not in os.listdir(task_fd) and not ledger["paused"], "recovery unavailable")
        intent = ledger["write_intents"].get(reservation_id)
        has_res = bool(res_entry and res_entry.get("status") == "reserved" and res_entry["level"] == "FULL"
                       and intent and reservation_id not in ledger["candidates"])
        _require(not suspended_edit(ledger), "reclaim original before recovery")
        _require(not transfer_event(ledger, reservation_id), "use transfer recovery")
        _require(has_res and has_backup and intent["backup_sha256"] == expected_backup_sha256,
                 "missing pre-edit recovery proof")
        original = rs.strict_json_loads(backup_bytes)
        info = rs.inspect_repo(str(repo_root))
        _require(original["reservation"] == reservation_id and original["paths"] == intent["paths"]
                 and original["checkout"] == str(repo_root) and info["head"] == ledger["base_commit"]
                 and info["head_tree"] == ledger["base_tree"], "wrong recovery checkout")
        index_map, unmerged = _git_index_map(repo_root)
        if unmerged:
            return {"action": "conflict_stop", "reason": "unmerged_index_entries", "paths": sorted(unmerged)}
        observed: dict[str, dict] = {}
        for entry in manifest:
            rel = _validate_manifest_rel_path(entry["path"])
            observed[rel] = _inspect_repo_file_nofollow(repo_root, rel, index_map)
        decision = decide_partial_patch_recovery(
            manifest, observed, exclusive_lock=True, has_verified_backup=has_backup, has_reservation=has_res,
        )
        if decision["action"] != "complete_owned_fragments":
            return decision
        snapshot = _reconstruct(repo_root, manifest, payloads, original, index_map, observed)

        def require_first_write():
            if not decision["started"]:
                _require(_write_funded(ledger, reservation_id), "reservation expired before write")

        require_first_write()
        if not apply_changes or not decision["paths"]:
            return decision
        rs.validate_receipt_id(event_id)
        _require(not any(e["event_id"] == event_id for e in ledger["events"]), "duplicate recovery event")
        name = "recovery-" + event_id + ".json"
        data = rs.canonical_json_bytes(dict(reservation=reservation_id, manifest=manifest, observed=snapshot))
        _require(len(data) <= rs.MAX_REPORT_BYTES, "backup too large")
        if name not in os.listdir(task_fd):
            _write_immutable_private_file(task_fd, name, data)
        _require(rs._read_private_file_dirfd(task_fd, name, max_bytes=rs.MAX_REPORT_BYTES) == data, "backup drift")
        _require(_git_index_map(repo_root) == (index_map, []) and
                 _reconstruct(repo_root, manifest, payloads, original, index_map, observed) == snapshot, "recovery drift")
        backup_digest = rs.sha256_bytes(data)
        by_path = {_validate_manifest_rel_path(e["path"]): e for e in manifest}
        applied: list[str] = []
        index_records: list[bytes] = []
        for rel in decision["paths"]:
            confirm_checkout()
            entry = by_path[rel]
            cur = _inspect_repo_file_nofollow(repo_root, rel, _git_index_map(repo_root)[0])
            _require(cur == observed[rel], f"concurrent modification on {rel}")
            if not applied:
                # The verified backup and second reconstruction may have consumed the remaining time.
                require_first_write()
            import checkpoint
            target = entry["new"]
            old = [snapshot[rel]["permissions"], cur["sha256"]] if cur["exists"] else None
            new = None
            if target["exists"]:
                content = payloads[rel]
                oid = rs.git_bytes(repo_root, "hash-object", "-w", "--stdin", input_bytes=content).decode().strip()
                _require(oid == target["index_oid"], "blob drift")
                index_records.append(f"{target['mode']} {oid}\t{rel}".encode() + b"\0")
                permissions = old[0] if old else 0o600
                if target["mode"] == "100644":
                    permissions &= ~0o111
                elif not permissions & 0o111:
                    permissions |= 0o100
                new = [permissions, checkpoint._put(task_fd, content)]
            else:
                index_records.append(f"0 {'0' * len(entry['old']['index_oid'])}\t{rel}".encode() + b"\0")
            if old != new:
                checkpoint._replace(repo_root, rel, old, new, task_fd)
            applied.append(rel)
        confirm_checkout()
        _require(_git_index_map(repo_root) == (index_map, []), "concurrent index change")
        if index_records:
            import checkpoint
            checkpoint.verify_exchanges(task_fd)
            checkpoint.update_index(repo_root, index_map, b"".join(index_records), confirm_checkout, task_dir)
        rs.verify_index_matches_worktree(repo_root, Path(info["git_dir"]), info["object_format"])
        final_map = _git_index_map(repo_root)[0]
        for path, entry in by_path.items():
            _require(final_map.get(path) == ((entry["new"]["mode"], entry["new"]["index_oid"])
                     if entry["new"]["exists"] else None), "recovery readback drift")
        confirm_checkout()
        detail = {"paths": applied, "backup_sha256": expected_backup_sha256, "reservation_id": reservation_id,
                  "observed_backup": name, "observed_sha256": backup_digest}
        if _append_event(ledger, event_id=event_id, op="recover_partial", detail=detail, expected_generation=expected_generation):
            _save_ledger_locked(task_fd, ledger, expected_on_disk_generation=expected_generation)
        return {"action": "completed_owned_fragments", "reason": "all_paths_proven_old_or_new", "paths": applied}
    finally:
        if lock_fd >= 0:
            try:
                fcntl.flock(lock_fd, fcntl.LOCK_UN)
            except OSError:
                pass
            os.close(lock_fd)
        os.close(task_fd)


def upgrade_from_t2_state(
    t2_state: dict,
    *,
    size: str = "SMALL",
    bootstrap_test_minutes: float | None = None,
    bootstrap_test_seconds: float | None = None,
    bootstrap_active_seconds: float | None = None,
    bootstrap_local_starts: int | None = None,
    bootstrap_full_starts: int = 0,
    bootstrap_sources: list[str] | None = None,
    held_uncertainty_seconds: float = 0.0,
    protected_reserve: dict | None = None,
    now: str | None = None,
) -> dict:
    """Losslessly import legacy T2 review-state.json preserving released writer, generation, handoff, and refs."""
    _require(isinstance(t2_state, dict) and t2_state.get("schema_version") == 1, "unexpected legacy schema version")
    _require(size in SIZE_LIMITS, "invalid target size")
    counters = t2_state.get("counters")
    _require(isinstance(counters, dict), "missing legacy counters")
    legacy_local = _require_nonneg_int(counters.get("local_runs_started", 0), "counters.local_runs_started")
    legacy_elapsed_min = counters.get("elapsed_minutes", 0.0)
    _require(isinstance(legacy_elapsed_min, (int, float)) and not isinstance(legacy_elapsed_min, bool)
             and math.isfinite(legacy_elapsed_min) and legacy_elapsed_min >= 0, "invalid counters.elapsed_minutes")
    boot_full = _require_nonneg_int(bootstrap_full_starts, "bootstrap_full_starts")
    boot_local = legacy_local if bootstrap_local_starts is None else _require_nonneg_int(bootstrap_local_starts, "bootstrap_local_starts")
    # Never silently inflate full_starts or allow full_starts > local_starts.
    local_starts = max(legacy_local, boot_local)
    _require(boot_full <= local_starts, "bootstrap_full_starts exceeds local_starts")
    test_s = _check_sec_or_min(bootstrap_test_seconds, bootstrap_test_minutes, "bootstrap_test")
    legacy_active_s = _require_nonneg_sec(float(legacy_elapsed_min) * 60.0, "counters.elapsed_minutes")
    boot_active_s = 0.0 if bootstrap_active_seconds is None else _require_nonneg_sec(bootstrap_active_seconds, "bootstrap_active_seconds")
    active_s = _ms_to_s(max(_s_to_ms(legacy_active_s), _s_to_ms(boot_active_s)))
    _require(_s_to_ms(test_s) <= _s_to_ms(active_s), "bootstrap test time exceeds active time")
    unc_s = _require_nonneg_sec(held_uncertainty_seconds, "held_uncertainty_seconds")
    writer_in = t2_state.get("writer")
    _require(isinstance(writer_in, dict), "missing legacy writer")
    _require(writer_in.get("client") in ("codex", "antigravity"), "invalid legacy writer.client")
    writer_active = writer_in.get("active", False)
    _require(isinstance(writer_active, bool), "invalid legacy writer.active")
    legacy_gen = _require_nonneg_int(t2_state.get("generation", 1), "legacy generation")
    _require(legacy_gen >= 1, "invalid legacy generation")

    ledger = new_ledger(binding=True,
        task_id=t2_state["task_id"],
        size=size,
        risk=t2_state["highest_risk"],
        base_commit=t2_state["base_commit"],
        base_tree=t2_state["base_tree"],
        client=writer_in["client"],
        writer_id=writer_in["id"],
        protected_reserve=protected_reserve,
        now=now,
    )
    # Preserve exact released/active writer state, handoff, history, generation, and references.
    ledger["generation"] = legacy_gen
    ledger["writer"] = {
        "client": writer_in["client"],
        "id": writer_in["id"],
        "active": writer_active,
        "boot_id": None,
        "pid": None,
        "starttime": None,
    }
    ledger["pending_handoff"] = copy.deepcopy(t2_state.get("pending_handoff"))
    ledger["writer_history"] = copy.deepcopy(t2_state.get("writer_history") or [{"client": writer_in["client"], "id": writer_in["id"]}])
    ledger["usage"]["local_starts"] = local_starts
    ledger["usage"]["full_starts"] = boot_full
    ledger["usage"]["active_seconds"] = active_s
    ledger["usage"]["local_test_seconds"] = test_s
    ledger["clock"] = dict(boot_id=current_boot_id(), monotonic=round(time.monotonic(), 3),
                           active_ms=_s_to_ms(active_s), excluded_ms=_excluded_ms(ledger))
    _require(ledger["clock"]["boot_id"], "cannot establish migration clock")
    ledger["legacy_refs"] = {
        "source_schema": 1,
        "source_generation": legacy_gen,
        "policy_id": t2_state.get("policy_id"),
        "candidate": copy.deepcopy(t2_state.get("candidate")),
        "receipts": copy.deepcopy(t2_state.get("receipts") or []),
        "refs": copy.deepcopy(t2_state.get("refs") or {}),
        "open_findings": copy.deepcopy(t2_state.get("findings") or {}),
        "bootstrap_sources": list(bootstrap_sources or []),
        "held_uncertainty_seconds": unc_s,
    }
    streaks = counters.get("attempt_streaks") or {}
    _require(isinstance(streaks, dict), "invalid legacy attempt_streaks")
    for cause_id, streak in streaks.items():
        cid = rs.validate_id(cause_id, "cause_id")
        att = _require_nonneg_int(streak, f"attempt_streaks.{cid}")
        ledger["causes"][cid] = {
            "attempts": att,
            "resolved": False,
            "stop_required": att >= LEGACY_ATTEMPT_LIMIT,
        }
    _append_event(
        ledger,
        event_id="upgrade-t2-1",
        op="upgrade_t2",
        detail={
            "legacy_generation": legacy_gen,
            "attempt_streaks": copy.deepcopy(streaks),
            "clock": dict(ledger["clock"]),
            "writer_active_preserved": writer_active,
            "imported_local_starts": local_starts,
            "imported_full_starts": boot_full,
            "imported_active_seconds": active_s,
            "imported_test_seconds": test_s,
            "held_uncertainty_seconds": unc_s,
        },
        expected_generation=ledger["generation"],
        at=now,
    )
    return ledger


def _scrub_child_env(extra: dict[str, str] | None = None) -> dict[str, str]:
    env: dict[str, str] = {}
    for k in SAFE_CHILD_ENV_KEYS:
        if k in os.environ and "\x00" not in os.environ[k]:
            env[k] = os.environ[k]
    env.setdefault("PATH", "/usr/bin:/bin")
    env["PYTHONDONTWRITEBYTECODE"] = "1"
    if extra:
        for k, v in extra.items():
            uk = k.upper()
            _require(isinstance(k, str) and isinstance(v, str) and "\x00" not in k and "\x00" not in v, "invalid child env")
            _require(uk not in FORBIDDEN_CHILD_ENV_KEYS, f"forbidden child env key: {k}")
            for prefix in rs.FORBIDDEN_GIT_ENV_PREFIXES:
                _require(k != prefix and not k.startswith(prefix + "_"), f"forbidden child git env: {k}")
            _require(not any(sub in uk for sub in SECRET_ENV_SUBSTRINGS), f"secret-like env rejected for child: {k}")
            env[k] = v
    return env


def _write_immutable_private_file(dir_fd: int, name: str, data: bytes) -> str:
    _require(name not in ("", ".", "..") and "/" not in name and "\x00" not in name, "invalid receipt filename")
    temporary = ".launch-" + os.urandom(12).hex()
    rs._atomic_write_dirfd(dir_fd, temporary, data, allow_replace=False)
    try:
        os.link(temporary, name, src_dir_fd=dir_fd, dst_dir_fd=dir_fd, follow_symlinks=False)
    finally:
        os.unlink(temporary, dir_fd=dir_fd)
        rs._fsync_dir(dir_fd)
    return hashlib.sha256(data).hexdigest()


def _read_bounded_dirfd(dir_fd: int, name: str, max_bytes: int = MAX_LOG_BYTES) -> tuple[bytes, bool]:
    fd = os.open(name, os.O_RDONLY | getattr(os, "O_NOFOLLOW", 0) | getattr(os, "O_CLOEXEC", 0), dir_fd=dir_fd)
    try:
        st = os.fstat(fd)
        rs._check_private_file_stat(st, name)
        truncated = st.st_size > max_bytes
        chunks: list[bytes] = []
        total = 0
        while total < max_bytes:
            chunk = os.read(fd, min(65536, max_bytes - total))
            if not chunk:
                break
            chunks.append(chunk)
            total += len(chunk)
        return b"".join(chunks), truncated
    finally:
        os.close(fd)


def _worker_event(ledger, operation, worker):
    """Reuse recorded IDs, including legacy names. Never claim another event's ID."""
    prefix = {"launch": "launch", "launch_pid": "worker-pid", "complete": "complete"}[operation]
    used = set()
    for event in ledger["events"]:
        if event["op"] == operation and event["detail"].get("launch_id") == worker:
            return event["event_id"]
        used.add(event["event_id"])
    return _unused_id(used, f"{prefix}-{worker}")


_CYCLE_OUTPUTS = ("-report.json", "-plan.json", "-before.json", "-verified.json")


def _check_worker_files(task_fd, ledger, workers, *, launching=False):
    """Check new obligations and launch destinations while holding the task lock."""
    if not workers:
        return
    folders = os.listdir(task_fd)
    for folder, suffixes in ((rs.EVIDENCE_DIR, ("-report.json", "-verified.json") if launching
                              else ("-report.json", "-verified.json", "-plan.json")),
                             (RUNS_DIR, (".out", ".err", ".receipt.json"))):
        if folder not in folders:
            continue
        sub = rs._open_sub_dir_nofollow(task_fd, folder)
        try:
            occupied = set(os.listdir(sub))
            if folder == rs.EVIDENCE_DIR:
                # A legacy worker can still own the destination before it
                # creates the report, or after a report has gone missing.
                for job in ledger["launches"].values():
                    report = (job.get("execution") or {}).get("report")
                    if report and Path(report).parent.name == folder:
                        occupied.add(Path(report).name)
            for worker in workers:
                _require(all(worker + suffix not in occupied for suffix in suffixes),
                         "worker evidence destination already claimed")
        finally:
            os.close(sub)


def _check_report_destination(task_fd, ledger, path, original_parent, cycle):
    parent = rs._open_dir_nofollow(path.parent)
    try:
        actual = os.fstat(parent)
        _require(os.path.samestat(original_parent, actual) and not os.path.lexists(path),
                 "report destination changed")
        _require(all((row.get("execution") or {}).get("report") != str(path)
                     for row in ledger["launches"].values()), "report already claimed")
        for folder in (rs.EVIDENCE_DIR, RUNS_DIR):
            same = False
            if folder in os.listdir(task_fd):
                sub = rs._open_sub_dir_nofollow(task_fd, folder)
                try:
                    same = os.path.samestat(os.fstat(sub), actual)
                finally:
                    os.close(sub)
            if cycle:
                if folder == rs.EVIDENCE_DIR:
                    _require(same, "cycle report outside task evidence")
            elif same or path.parent.name == folder:
                _require(folder == rs.EVIDENCE_DIR and not path.name.endswith(_CYCLE_OUTPUTS),
                         "diagnostic cannot occupy a cycle or worker file")
    finally:
        os.close(parent)


def run_supervised_launch(
    task_dir: Path,
    *,
    launch_id: str,
    reservation_id: str,
    candidate_digest: str,
    argv: list[str],
    cwd: Path,
    timeout_s: float = 3600.0,
    extra_env: dict[str, str] | None = None,
    report_path: Path | None = None,
    publication=None,
    cycle_plan=None,
) -> dict:
    """Durable supervisor: debit start BEFORE spawn, isolate env, track boot/pid/starttime, immutable receipt."""
    _require(isinstance(argv, list) and argv and all(isinstance(a, str) and a and "\x00" not in a for a in argv),
             "argv must be a non-empty list of strings without NUL")
    _require(isinstance(timeout_s, (int, float)) and not isinstance(timeout_s, bool)
             and math.isfinite(timeout_s) and timeout_s > 0, "timeout_s must be finite positive number")
    cwd_abs = Path(cwd).absolute()
    _require(cwd_abs.is_dir() and not cwd_abs.is_symlink(), "invalid child cwd")
    rs._ensure_not_overlapping(task_dir, [cwd_abs])
    _require(report_path is not None, "validation requires a fresh external report")
    rp_abs = Path(report_path).absolute()
    _require(".." not in rp_abs.parts and not os.path.lexists(rp_abs) and rp_abs.parent.resolve() == rp_abs.parent
             and not rp_abs.is_relative_to(cwd_abs.resolve()), "expected a fresh external report")
    parent_fd = rs._open_dir_nofollow(rp_abs.parent)
    try:
        parent = os.fstat(parent_fd)
        _require(parent.st_uid == os.geteuid() and not parent.st_mode & 0o077, "expected private report directory")
    finally:
        os.close(parent_fd)
    child_env = _scrub_child_env(extra_env)
    _require(child_env.get("RD_REPORT", str(rp_abs)) == str(rp_abs), "report destination mismatch")
    child_env["RD_REPORT"] = str(rp_abs)
    # 1. Persist launch intent & debit start BEFORE spawning worker.
    ledger = load_ledger(task_dir)
    _require_active_writer(ledger)
    gen_before = ledger["generation"]
    entry = ledger["reservations"].get(reservation_id)
    _require(entry and entry["status"] == "reserved", "reservation unavailable")
    full = entry["level"] == "FULL"
    post = entry["purpose"] == "post_publication"
    _require(post == (publication is not None), "publication proof belongs only to a protected control")
    head = ledger["base_commit"]
    if post:
        bound = rs.publication_control(task_dir, cwd_abs, ledger, reservation_id, **publication)
        _require(candidate_digest == bound["digest"] and launch_id == reservation_id, "wrong control inputs")
        head = bound["head"]
    if full:
        _require(argv == ["bash", "scripts/test-regression.sh"], "invalid FULL command")
        _require(cwd_abs.resolve() == cwd_abs and not os.path.lexists(rp_abs), "invalid execution path")
        repo_info = rs.inspect_repo(str(cwd_abs))
        _require(repo_info["head"] == head, "unexpected FULL head")
        _require(rs.verify_index_matches_worktree(cwd_abs, Path(repo_info["git_dir"]), repo_info["object_format"])
                 == candidate_digest, "FULL input drift")
    execution = dict(argv=argv, cwd=str(cwd_abs), report=str(rp_abs), measure_worker=True,
                     supervisor=dict(boot_id=current_boot_id(), pid=os.getpid(), starttime=read_process_starttime(os.getpid())),
                     started_monotonic=round(time.monotonic(), 3), head=head)
    repair_plan = None
    planned = (post or entry["purpose"] == "final_candidate"
               or entry.get("for_edit", reservation_id) in ledger["write_intents"])
    if planned:
        execution["environment_digest"] = rs.validation_environment(cwd_abs)
        evidence = task_dir / rs.EVIDENCE_DIR
        _require(cycle_plan and full and rp_abs == evidence / (reservation_id + "-report.json"),
                 "frozen FULL or protected final requires the candidate cycle and its report")
        execution["plan_id"] = cycle_plan["plan_id"]
        if post:
            import test_cycle
            _require(cycle_plan == test_cycle._control_plan(bound, reservation_id), "control plan drift")
    if post:
        execution["publication"] = bound
    if not full:
        import test_plan
        _require(len(argv) == 11 and Path(argv[5]).is_absolute() and argv[8] in ("--allow-isolated-fixture", "--repair-scope") and
                 argv == [sys.executable, "-IB", "scripts/test_plan.py", "execute",
                 "--plan", argv[5], "--repo", str(cwd_abs), argv[8],
                 "--receipt-out", str(rp_abs)], "invalid partial command")
        plan = rs.strict_json_loads(rs.read_private_input(argv[5]))
        core = {k: v for k, v in plan.items() if k not in ("plan_id", "volatile")}
        _require(plan.get("plan_id") == rs.sha256_bytes(test_plan._canonical_bytes(core))
                 and not plan.get("blocked") and entry["level"] == plan.get("chosen_level")
                 and plan.get("task_id") == ledger["task_id"], "wrong partial plan, level or task")
        if argv[8] == "--repair-scope":
            edit = plan["origin"]["edit"]
            _require(plan["origin"]["candidate"] == ledger["candidates"][edit]
                     and ledger["candidates"][edit]["candidate_digest"] == candidate_digest
                     and ledger["reservations"][edit]["status"] == "reserved"
                     and entry["cause_id"] == ledger["reservations"][edit]["cause_id"]
                     and plan["chosen_level"] == "TARGETED", "invalid repair identity")
            repair_plan = plan
        execution["plan_id"] = plan["plan_id"]
    receipt_rel = f"{RUNS_DIR}/{launch_id}.receipt.json"
    # Charge under the task lock, after checking the exact snapshot and sampling
    # current funding. No worker files or process precede durable admission.
    task_fd, lock_fd = _open_checked_task_dir(task_dir, write=True)
    runs_fd = -1
    out_fd = -1
    err_fd = -1
    out_name = f"{launch_id}.out"
    err_name = f"{launch_id}.err"
    try:
        _require(rs.strict_json_loads(rs._read_private_file_dirfd(task_fd, LEDGER_FILE)) == ledger,
                 "ledger changed before launch")
        _check_report_destination(task_fd, ledger, rp_abs, parent, planned or repair_plan)
        _check_worker_files(task_fd, ledger, {launch_id}, launching=True)
        if planned or repair_plan:
            plans = rs._open_sub_dir_nofollow(task_fd, rs.EVIDENCE_DIR)
            try:
                saved = rs._read_private_file_dirfd(plans, reservation_id + "-plan.json")
                _require(saved == rs.canonical_json_bytes(repair_plan or cycle_plan) and not os.path.lexists(rp_abs),
                         "candidate plan or report drift")
            finally:
                os.close(plans)
        repair_context = (task_dir, cwd_abs, repair_plan, task_fd) if repair_plan else None
        start_launch(ledger, launch_id=launch_id, reservation_id=reservation_id, event_id=_worker_event(ledger, "launch", launch_id),
                     expected_generation=gen_before, candidate_digest=candidate_digest, receipt_rel=receipt_rel,
                     execution=execution, repair_context=repair_context, cycle_plan=cycle_plan)
        _save_ledger_locked(task_fd, ledger, expected_on_disk_generation=gen_before)
        try:
            os.mkdir(RUNS_DIR, mode=0o700, dir_fd=task_fd)
        except FileExistsError:
            pass
        runs_fd = rs._open_sub_dir_nofollow(task_fd, RUNS_DIR, create=False)
        out_fd = os.open(out_name, os.O_WRONLY | os.O_CREAT | os.O_EXCL | os.O_NOFOLLOW | getattr(os, "O_CLOEXEC", 0), mode=0o600, dir_fd=runs_fd)
        err_fd = os.open(err_name, os.O_WRONLY | os.O_CREAT | os.O_EXCL | os.O_NOFOLLOW | getattr(os, "O_CLOEXEC", 0), mode=0o600, dir_fd=runs_fd)
        started_ms = _s_to_ms(time.monotonic())
        timed_out = False
        rc = None
        boot_id = current_boot_id()
        pid = None
        try:
            proc = sp.Popen(argv, shell=False, cwd=str(cwd_abs), env=child_env, stdin=sp.DEVNULL,
                            stdout=out_fd, stderr=err_fd, close_fds=True, start_new_session=True)
            pid = proc.pid
            starttime = read_process_starttime(pid)
            gen_pid = ledger["generation"]
            record_launch_pid(ledger, launch_id=launch_id, event_id=_worker_event(ledger, "launch_pid", launch_id),
                              expected_generation=gen_pid, worker_pid=pid, worker_starttime=starttime, worker_boot_id=boot_id)
            _save_ledger_locked(task_fd, ledger, expected_on_disk_generation=gen_pid)
        except OSError as exc:
            if pid is not None:
                raise
            spawn_error = exc
        else:
            spawn_error = None
    except Exception:
        for fd in (err_fd, out_fd, runs_fd):
            if fd >= 0:
                os.close(fd)
        raise
    finally:
        os.close(lock_fd)
        os.close(task_fd)
    if spawn_error:
        exc = spawn_error
        os.close(out_fd)
        os.close(err_fd)
        os.close(runs_fd)
        window = dict(start_ms=started_ms, end_ms=_s_to_ms(time.monotonic()), boot_id=boot_id)
        elapsed_s = _ms_to_s(window["end_ms"] - started_ms)
        ledger = load_ledger(task_dir)
        gen_err = ledger["generation"]
        complete_launch(
            ledger, launch_id=launch_id, event_id=_worker_event(ledger, "complete", launch_id),
            expected_generation=gen_err, outcome="BLOCKED",
            active_seconds_spent=elapsed_s, test_seconds_spent=elapsed_s, report_sha256=None, worker_clock=window,
        )
        save_ledger(task_dir, ledger, expected_on_disk_generation=gen_err)
        return {"launch_id": launch_id, "outcome": "BLOCKED", "error": exc.strerror, "elapsed_seconds": elapsed_s}
    os.close(out_fd)
    os.close(err_fd)
    try:
        # 3. Wait for child safely; on timeout verify incarnation before killing process group.
        try:
            rc = proc.wait(timeout=timeout_s)
        except sp.TimeoutExpired:
            timed_out = True
            if check_worker_liveness(boot_id, pid, starttime) == "alive":
                try:
                    os.killpg(pid, signal.SIGTERM)
                except OSError:
                    pass
                try:
                    rc = proc.wait(timeout=2.0)
                except sp.TimeoutExpired:
                    if check_worker_liveness(boot_id, pid, starttime) == "alive":
                        try:
                            os.killpg(pid, signal.SIGKILL)
                        except OSError:
                            pass
                    rc = proc.wait(timeout=2.0)
        window = dict(start_ms=started_ms, end_ms=_s_to_ms(time.monotonic()), boot_id=boot_id)
        elapsed_s = _ms_to_s(window["end_ms"] - started_ms)
        out_bytes, out_trunc = _read_bounded_dirfd(runs_fd, out_name)
        err_bytes, err_trunc = _read_bounded_dirfd(runs_fd, err_name)
        rep_sha: str | None = None
        try:
            rp_parent_fd = rs._open_dir_nofollow(rp_abs.parent)
            try:
                rp_data, rp_trunc = _read_bounded_dirfd(rp_parent_fd, rp_abs.name, max_bytes=rs.MAX_REPORT_BYTES)
                if not rp_trunc:
                    rep_sha = hashlib.sha256(rp_data).hexdigest()
            finally:
                os.close(rp_parent_fd)
        except (FileNotFoundError, rs.ReviewError, OSError):
            rep_sha = None
        receipt_doc = {
            "schema_version": 1,
            "launch_id": launch_id,
            "reservation_id": reservation_id,
            "candidate_digest": candidate_digest,
            "boot_id": boot_id,
            "pid": pid,
            "starttime": starttime,
            "returncode": rc,
            "timed_out": timed_out,
            "elapsed_seconds": elapsed_s,
            "worker_clock": window,
            "stdout_sha256": hashlib.sha256(out_bytes).hexdigest(),
            "stderr_sha256": hashlib.sha256(err_bytes).hexdigest(),
            "stdout_truncated": out_trunc,
            "stderr_truncated": err_trunc,
            "report_sha256": rep_sha,
            "execution": execution,
            "finished_at": rs.utc_now(),
        }
        outcome = _verified_process_outcome(ledger["launches"][launch_id], receipt_doc, runs_fd)
        receipt_doc["outcome"] = outcome
        receipt_sha = _write_immutable_private_file(runs_fd, f"{launch_id}.receipt.json", rs.canonical_json_bytes(receipt_doc))
    finally:
        os.close(runs_fd)
    ledger = load_ledger(task_dir)
    gen_fin = ledger["generation"]
    complete_launch(
        ledger, launch_id=launch_id, event_id=_worker_event(ledger, "complete", launch_id),
        expected_generation=gen_fin, outcome=outcome,
        active_seconds_spent=elapsed_s, test_seconds_spent=elapsed_s,
        report_sha256=rep_sha, worker_clock=window,
    )
    save_ledger(task_dir, ledger, expected_on_disk_generation=gen_fin)
    return {**receipt_doc, "receipt_sha256": receipt_sha}


def _verified_process_outcome(launch, receipt, runs_fd, *, frozen_tree=None):
    """Derive a result from original evidence. Never promote a child status or receipt digest."""
    try:
        exec_info = launch["execution"]
        for key in ("launch_id", "candidate_digest", "reservation_id", "execution", "pid", "starttime", "boot_id"):
            _require(launch[key] == receipt[key], "process identity mismatch")
        _require_nonneg_sec(receipt["elapsed_seconds"], "elapsed")
        if exec_info.get("measure_worker"):
            _worker_interval(launch, receipt["worker_clock"], receipt["elapsed_seconds"])
            if launch["status"] != "running":
                _require(receipt["worker_clock"] == launch["worker_clock"], "worker measurement mismatch")
        for suffix, key in (("out", "stdout"), ("err", "stderr")):
            raw, truncated = _read_bounded_dirfd(runs_fd, launch["launch_id"] + "." + suffix)
            _require(not truncated and receipt[key + "_truncated"] is False
                     and rs.sha256_bytes(raw) == receipt[key + "_sha256"], "invalid log")
        if receipt["timed_out"] is True:
            return "INTERRUPTED"
        rc = receipt["returncode"]
        _require(type(rc) is int and receipt["timed_out"] is False, "invalid return status")
        if launch["level"] in ("QUICK", "TARGETED") and exec_info.get("report"):
            import test_plan
            path = Path(exec_info["report"])
            argv = exec_info["argv"]
            _require(len(argv) == 11 and argv[8] in ("--allow-isolated-fixture", "--repair-scope") and
                     argv == [sys.executable, "-IB", "scripts/test_plan.py", "execute",
                     "--plan", argv[5], "--repo", exec_info["cwd"], argv[8],
                     "--receipt-out", str(path)], "wrong partial invocation")
            plan = rs.strict_json_loads(rs.read_private_input(argv[5]))
            raw = rs.read_external_report(str(path))
            doc = rs.strict_json_loads(raw)
            _require(launch["level"] == doc["level"] and plan["plan_id"] == launch["execution"]["plan_id"]
                     and rs.sha256_bytes(raw) == receipt["report_sha256"]
                     and doc["source"]["digest"] == launch["candidate_digest"]
                     and test_plan.verify_partial_receipt(doc, plan)["ok"]
                     and rc == {"PASS": 0, "FAIL": 1, "BLOCKED": 2}[doc["verdict"]], "unverified partial")
            return doc["verdict"]
        if launch["level"] != "FULL" and rc not in (0, 2):
            return "FAIL"
        if launch["level"] != "FULL":
            # A diagnostic worker without a typed plan has only a process result.
            return "BLOCKED"
        repo = Path(exec_info["cwd"])
        info = rs.inspect_repo(str(repo))
        _require(exec_info["argv"] == ["bash", "scripts/test-regression.sh"]
                 and info["head"] == exec_info["head"] and exec_info["report"], "wrong command")
        actual = launch["candidate_digest"]
        if frozen_tree is None:
            _require(actual == rs.verify_index_matches_worktree(repo, Path(info["git_dir"]), info["object_format"]),
                     "changed inputs")
        data = rs.read_external_report(exec_info["report"])
        _require(rs.sha256_bytes(data) == receipt["report_sha256"], "missing or changed report")
        _require("pilot" not in exec_info, "archived measurement is not a current worker")
        verified = rs.verify_regression_report(repo, data, exec_info["head"], actual, rc, frozen_tree=frozen_tree)
        if rc == 1 and verified["regression_verdict"] == "FAIL":
            # A failed build can prevent test enumeration and the private bus rerun.
            # Keep all omissions in the report. They never qualify for reduced verification.
            import evidence
            observed = evidence.parse(data)["observed"]
            omissions = {"missing isolated D-Bus rerun", "unexpected workspace ignores"}
            errors = observed["errors"]
            if set(observed["blocked"]) - (omissions if errors else set()):
                return "BLOCKED"
            if errors and "incomplete or unexpected command inventory" in verified["problems"]:
                return "BLOCKED"
            if errors or observed["failed"] or verified["regressions"]:
                return "FAIL"
        if verified["coverage_only_block"]:
            return "COVERAGE_GAP"
        return "PASS" if verified["regression_passed"] and rc == 0 else "BLOCKED"
    except (OSError, KeyError, TypeError, ValueError, rs.ReviewError, sp.SubprocessError):
        return "BLOCKED"


def _read_launch_receipt_nofollow(task_dir: Path, launch: dict) -> tuple[dict | None, str | None]:
    receipt_rel = launch.get("receipt_rel") or f"{RUNS_DIR}/{launch['launch_id']}.receipt.json"
    parts = receipt_rel.split("/")
    if len(parts) != 2 or parts[0] != RUNS_DIR:
        return None, None
    task_fd, lock_fd = _open_checked_task_dir(task_dir, write=False)
    try:
        try:
            runs_fd = rs._open_sub_dir_nofollow(task_fd, RUNS_DIR, create=False)
        except (FileNotFoundError, rs.ReviewError, OSError):
            return None, None
        try:
            raw = rs._read_private_file_dirfd(runs_fd, parts[1])
            doc = rs.strict_json_loads(raw)
            if not (isinstance(doc, dict) and doc.get("schema_version") == 1
                    and doc.get("launch_id") == launch["launch_id"]
                    and doc.get("reservation_id") == launch["reservation_id"]
                    and doc.get("candidate_digest") == launch["candidate_digest"]):
                return None, None
            return doc, hashlib.sha256(raw).hexdigest()
        except (FileNotFoundError, rs.ReviewError, OSError, ValueError):
            return None, None
        finally:
            os.close(runs_fd)
    finally:
        if lock_fd >= 0:
            os.close(lock_fd)
        os.close(task_fd)


def reconcile_launch(task_dir: Path, launch_id: str, *, active_seconds_fallback: float | None = None, test_seconds_fallback: float | None = None) -> dict:
    """Reattach to a live worker (no new start) or idempotently reconcile a finished/dead launch.

    When a dead worker lacks a valid receipt, retain the reserved duration rather than charging 0s.
    """
    ledger = load_ledger(task_dir)
    launch = ledger["launches"].get(launch_id)
    _require(launch is not None, f"unknown launch: {launch_id}")
    if launch["status"] != "running":
        return {"action": "already_reconciled", "launch": copy.deepcopy(launch), "new_start_debited": False}
    liveness = check_worker_liveness(launch.get("boot_id"), launch.get("pid"), launch.get("starttime"))
    if liveness == "alive":
        return {"action": "reattached_live", "liveness": liveness, "launch": copy.deepcopy(launch), "new_start_debited": False}
    supervisor = (launch.get("execution") or {}).get("supervisor")
    if supervisor:
        supervisor_state = check_worker_liveness(supervisor["boot_id"], supervisor["pid"], supervisor["starttime"])
        if supervisor_state != "defunct":
            action = "reattached_live" if supervisor_state == "alive" else "blocked_unknown_liveness"
            return {"action": action, "new_start_debited": False}
    receipt_doc, receipt_sha = _read_launch_receipt_nofollow(task_dir, launch)
    gen = ledger["generation"]
    if receipt_doc is not None and receipt_sha is not None:
        el = _require_nonneg_sec(receipt_doc.get("elapsed_seconds"), "receipt.elapsed_seconds")
        fd, lock_fd = _open_checked_task_dir(task_dir, write=False)
        try:
            runs_fd = rs._open_sub_dir_nofollow(fd, RUNS_DIR, create=False)
            try:
                outcome = _verified_process_outcome(launch, receipt_doc, runs_fd)
            finally:
                os.close(runs_fd)
        finally:
            os.close(fd)
            if lock_fd >= 0:
                os.close(lock_fd)
        if (launch.get("execution") or {}).get("measure_worker"):
            try:
                _worker_interval(launch, receipt_doc["worker_clock"], el)
            except (TypeError, KeyError, ValueError):
                return {"action": "blocked_inconsistent_receipt", "new_start_debited": False}
        if outcome != receipt_doc.get("outcome"):
            return {"action": "blocked_inconsistent_receipt", "new_start_debited": False}
        complete_launch(
            ledger, launch_id=launch_id, event_id=_worker_event(ledger, "complete", launch_id),
            expected_generation=gen, outcome=outcome,
            active_seconds_spent=el, test_seconds_spent=el,
            report_sha256=receipt_doc.get("report_sha256"), worker_clock=receipt_doc.get("worker_clock"),
        )
        save_ledger(task_dir, ledger, expected_on_disk_generation=gen)
        return {"action": "reconciled_receipt", "outcome": outcome, "elapsed_seconds": el, "new_start_debited": False}
    if liveness == "unknown":
        return {"action": "blocked_unknown_liveness", "liveness": liveness, "new_start_debited": False}
    # Retain at least the reserved duration when measured elapsed time is unavailable.
    res_entry = ledger["reservations"][launch["reservation_id"]]
    a_fb = res_entry["active_seconds"] if active_seconds_fallback is None else _ms_to_s(max(_s_to_ms(res_entry["active_seconds"]), _s_to_ms(active_seconds_fallback)))
    t_fb = res_entry["test_seconds"] if test_seconds_fallback is None else _ms_to_s(max(_s_to_ms(res_entry["test_seconds"]), _s_to_ms(test_seconds_fallback)))
    complete_launch(
        ledger, launch_id=launch_id, event_id=_worker_event(ledger, "complete", launch_id),
        expected_generation=gen, outcome="INTERRUPTED",
        active_seconds_spent=a_fb, test_seconds_spent=t_fb, report_sha256=None,
    )
    save_ledger(task_dir, ledger, expected_on_disk_generation=gen)
    return {"action": "recorded_interrupted", "outcome": "INTERRUPTED", "active_seconds_retained": a_fb,
            "test_seconds_retained": t_fb, "new_start_debited": False}


def close_task(ledger: dict, *, event_id: str, expected_generation: int) -> None:
    _require_active_writer(ledger)
    _require(expected_generation == ledger["generation"], "stale close")
    _account_time(ledger)
    expected_generation = ledger["generation"]
    _require(not terminal_full_pending(ledger), "terminal regression outstanding")
    _validate_ledger(ledger)
    controls = {run for run, job in ledger["launches"].items()
                if ledger["reservations"][job["reservation_id"]]["purpose"] == "post_publication"}
    for event in ledger["events"]:
        if event["op"] != "publication_control" or event["detail"]["regression"] != "PASS":
            continue
        run = event["detail"]["launch"]
        while run in controls:
            controls.remove(run)
            entry = ledger["reservations"][ledger["launches"][run]["reservation_id"]]
            run = entry.get("for_control")
    _require(not controls, "post-publication control outstanding")
    _require(not ledger["paused"] and not any(ledger["reserved"].values()) and not outstanding(ledger),
             "cannot close pending task obligations")
    running = [lid for lid, info in ledger["launches"].items() if info["status"] == "running"]
    _require(not running, f"cannot close task with running launches: {running}")
    pending = ledger.get("pending_extension_request")
    _require(not (pending and not pending.get("resolved")), "cannot close task with unresolved extension request")
    if _append_event(ledger, event_id=event_id, op="close", detail={"closed": True}, expected_generation=expected_generation):
        ledger["closed"] = True
        ledger["writer"]["active"] = False


def chat_status(ledger, *, now, opened, verified, activity):
    """Compute a preview. Append chat_delivery only after the client actually delivered it."""
    last = next((e["detail"] for e in reversed(ledger["events"]) if e["op"] == "chat_delivery"), None)
    old = set(last["open"]) if last else set()
    seen = set(last["seen"]) if last else set()
    opened, verified = ({rs.validate_id(x, "defect") for x in group} for group in (opened, verified))
    _require(not verified - (old | opened) and (not last or now >= last["at"]), "invalid reporting interval")
    active = (old | opened) - verified
    due = last["next"] if last else now
    reopened = (opened & seen) - old
    delta = [len(active), len(opened - seen) if last else 0, len(verified) if last else 0]
    message = [f"Ogólna liczba otwartych błędów — {delta[0]}",
               f"Nowe błędy od poprzedniego raportu — {delta[1]}",
               f"Potwierdzone naprawy od poprzedniego raportu — {delta[2]}",
               "Aktualnie pracuję nad " + _require_text(activity, "activity", max_len=280)]
    if reopened:
        message.append("Ponownie otwarte — " + ", ".join(sorted(reopened)))
    return dict(at=now, due=now >= due, next=due + max(0, (now-due)//900+1)*900,
                opened=sorted(opened), verified=sorted(verified), activity=activity,
                open=sorted(active), seen=sorted(seen | opened), counts=delta, message="\n".join(message))


def render_progress_md(ledger: dict) -> str:
    """Deterministically generate private POSTEP-PL.md from authoritative ledger state."""
    b = evaluate_budget(ledger)
    last_ev = next(e for e in reversed(ledger["events"]) if e["op"] != "account_time")
    lines = [
        f"# POSTEP-PL · {ledger['task_id']}",
        "",
        f"- Zaległy FULL po błędzie: {terminal_full_pending(ledger)}",
        f"- Rozmiar / ryzyko: `{ledger['size']}` / `{ledger['risk']}`",
        f"- Generacja / sekwencja: `{ledger['generation']}` / `{ledger['seq']}`",
        f"- Baza: `{ledger['base_commit']}`",
        f"- Koordynator: `{ledger['writer']['client']}` / `{ledger['writer']['id']}` (aktywny=`{ledger['writer']['active']}`)",
        f"- Pauza: `{b['paused']}`",
        f"- Ostatnie zdarzenie: `{last_ev['event_id']}` (`{last_ev['op']}` @ `{last_ev['at']}`)",
        f"- Czas aktywny w s: `{b['usage']['active_seconds']}` zużyte, `{b['reserved']['active_seconds']}` zarezerwowane, `{b['protected_reserve']['active_seconds']}` chronione, `{b['usable']['active_seconds']}` dostępne / `{b['limits']['active_seconds']}`",
        f"- Testy w s: `{b['usage']['local_test_seconds']}` zużyte, `{b['reserved']['local_test_seconds']}` zarezerwowane, `{b['protected_reserve']['local_test_seconds']}` chronione, `{b['usable']['local_test_seconds']}` dostępne / `{b['limits']['local_test_seconds']}`",
        f"- Starty lokalne: `{b['usage']['local_starts']}` zużyte, `{b['reserved']['local_starts']}` zarezerwowane, `{b['protected_reserve']['local_starts']}` chronione, `{b['usable']['local_starts']}` dostępne / `{b['limits']['local_starts']}`",
        f"- Starty FULL: `{b['usage']['full_starts']}` zużyte, `{b['reserved']['full_starts']}` zarezerwowane, `{b['protected_reserve']['full_starts']}` chronione, `{b['usable']['full_starts']}` dostępne / `{b['limits']['full_starts']}`",
        f"- Zgody: `{b['grants_count']}` (pierwotne wartości: `{SIZE_LIMITS[ledger['size']]}`)",
        f"- Ostrzeżenia: `{', '.join(b['warnings']) if b['warnings'] else 'brak'}`",
        "- Uprawnienia: `publication_authority=false` (tylko stan lokalny).",
    ]
    lines.append(f"- Wiążący limit — {b['binding']}. Przydzielono {b['allocated']}. Wolne {b['free']}.")
    pending = outstanding(ledger)
    lines.append(f"- Zaległe operacje zapisu i testy: {pending or 'brak'}")
    last = next((e["detail"] for e in reversed(ledger["events"]) if e["op"] == "verified_cycle"), None)
    if last:
        lines.append(f"- Ostatni zweryfikowany wynik w evidence/{last['launch']}-verified.json")
    if b.get("pending_extension_request") and not b["pending_extension_request"].get("resolved"):
        lines.append(f"- Wniosek o zwiększenie przydziału: `{b['pending_extension_request']['request_id']}`")
    return "\n".join(lines) + "\n"


def _open_checked_task_dir(task_dir: Path, *, write: bool, repo_root: Path | None = None) -> tuple[int, int]:
    """Validate task dir ancestors (no symlinks, sticky/writable check), euid, exact 0700 mode, and flock."""
    raw = str(task_dir)
    _require(bool(raw) and "\x00" not in raw and task_dir.is_absolute() and ".." not in task_dir.parts,
             "unsafe task directory path")
    if repo_root is not None:
        rp = Path(repo_root).absolute()
        rs._ensure_not_overlapping(task_dir, [rp, rp / ".git"])
    try:
        rs._check_ancestor_permissions(task_dir)
    except rs.ReviewError as exc:
        raise LedgerError(str(exc)) from None
    # Walk root-down via openat + O_NOFOLLOW to avoid symlink races.
    dir_fd = os.open(task_dir.anchor, os.O_RDONLY | os.O_DIRECTORY | os.O_NOFOLLOW | getattr(os, "O_CLOEXEC", 0))
    try:
        for part in task_dir.parts[1:]:
            try:
                nxt = os.open(part, os.O_RDONLY | os.O_DIRECTORY | os.O_NOFOLLOW | getattr(os, "O_CLOEXEC", 0), dir_fd=dir_fd)
            except OSError as exc:
                if exc.errno == errno.ELOOP:
                    raise LedgerError(f"symlink rejected in task dir path: {part}") from None
                raise LedgerError(f"cannot open task dir component {part}: {exc.strerror}") from None
            os.close(dir_fd)
            dir_fd = nxt
            ast = os.fstat(dir_fd)
            amode = stat.S_IMODE(ast.st_mode)
            _require(not ((amode & 0o022) and not (amode & stat.S_ISVTX)),
                     f"unsafe writable ancestor directory: {part}")
    except Exception:
        os.close(dir_fd)
        raise
    task_fd = dir_fd
    lock_fd = -1
    try:
        st = os.fstat(task_fd)
        _require(stat.S_ISDIR(st.st_mode), "task path is not a directory")
        _require(st.st_uid == os.geteuid(), "task directory not owned by current euid")
        _require((stat.S_IMODE(st.st_mode) & 0o777) == 0o700, "task directory must have mode 0700")
        o_cloexec = getattr(os, "O_CLOEXEC", 0)
        if write:
            lock_fd = os.open(rs.LOCK_FILE, os.O_CREAT | os.O_RDWR | os.O_NOFOLLOW | o_cloexec, mode=0o600, dir_fd=task_fd)
            rs._check_private_file_stat(os.fstat(lock_fd), rs.LOCK_FILE)
            try:
                fcntl.flock(lock_fd, fcntl.LOCK_EX | fcntl.LOCK_NB)
            except BlockingIOError:
                raise LedgerError("competing writer holds task lock") from None
        else:
            try:
                lock_fd = os.open(rs.LOCK_FILE, os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK | o_cloexec, dir_fd=task_fd)
                rs._check_private_file_stat(os.fstat(lock_fd), rs.LOCK_FILE)
            except FileNotFoundError:
                lock_fd = -1
        return task_fd, lock_fd
    except Exception:
        if lock_fd >= 0:
            os.close(lock_fd)
        os.close(task_fd)
        raise


def _pair_identity(doc):
    return rs.canonical_json_bytes(dict(task=doc["task_id"], base=doc["base_commit"], tree=doc["base_tree"],
                                        opening=rs.sha256_bytes(rs.canonical_json_bytes(doc["events"][0]))))


def _matching_review(fd, doc):
    names = set(os.listdir(fd))
    if rs.PAIR_FILE in names:
        _require(rs.STATE_FILE in names and LEDGER_FILE in names
                 and rs._read_private_file_dirfd(fd, rs.PAIR_FILE) == _pair_identity(doc),
                 "missing or different paired task history")
    if rs.STATE_FILE not in names:
        return
    review = rs.read_state_file(fd)
    for field in ("task_id", "base_tree", "base_commit", "closed"):
        _require(review[field] == doc[field], "review ledger mismatch " + field)
    _require(all(doc["writer"].get(k) == v for k, v in review["writer"].items()), "coordinator mismatch")
    for field in ("from_client", "from_id", "to_client"):
        _require((doc["pending_handoff"] or {}).get(field) == (review["pending_handoff"] or {}).get(field),
                 "handoff mismatch")


def _save_ledger_locked(task_fd: int, ledger: dict, *, expected_on_disk_generation: int | None = None) -> None:
    _validate_ledger(ledger)
    _require(rs.HANDOFF_TX not in os.listdir(task_fd), "finish interrupted handoff")
    _matching_review(task_fd, ledger)
    try:
        os.lstat(LEDGER_FILE, dir_fd=task_fd)
    except FileNotFoundError:
        _require(expected_on_disk_generation is None, "expected existing ledger missing on disk")
        rs._check_budget_continuity(task_fd)
        if rs.STATE_FILE in os.listdir(task_fd) and not ledger.get("legacy_refs"):
            prior = rs.read_state_file(task_fd)
            _require(prior["generation"] == 1 and not prior["candidate"] and not prior["receipts"],
                     "prior review activity requires reconciliation")
        existing_doc = None
    else:
        existing_raw = rs._read_private_file_dirfd(task_fd, LEDGER_FILE)
        existing_doc = rs.strict_json_loads(existing_raw)
        _validate_ledger(existing_doc)
    if existing_doc is not None:
        disk_gen = existing_doc["generation"]
        if expected_on_disk_generation is not None:
            _require(disk_gen == expected_on_disk_generation, "on-disk ledger CAS generation mismatch")
        _require(existing_doc["task_id"] == ledger["task_id"], "on-disk task_id mismatch")
        _require(existing_doc["base_commit"] == ledger["base_commit"], "on-disk base_commit mismatch")
        _require(existing_doc["base_tree"] == ledger["base_tree"], "on-disk base_tree mismatch")
        _require(existing_doc["size"] == ledger["size"], "on-disk task size is immutable")
        _require(existing_doc["risk"] == ledger["risk"], "on-disk task risk cannot be silently altered")
        _require(ledger["generation"] >= disk_gen, "refusing to overwrite newer on-disk ledger generation")
        _require(ledger["seq"] >= existing_doc["seq"], "refusing to truncate on-disk event sequence")
        _require(ledger["events"][:len(existing_doc["events"])] == existing_doc["events"],
                 "refusing to rewrite immutable event history")
        for event in ledger["events"][len(existing_doc["events"]):]:
            if event["op"] == "pause_end" and "legacy_clock" in event["detail"]:
                _require(event["detail"]["legacy_clock"] == _legacy_pause_clock(existing_doc),
                         "legacy pause differs from saved anchors")
    previous = existing_doc or {}
    new_ids = set(ledger["reservations"]).difference(previous.get("reservations", {}))
    for section in ("write_intents", "candidates"):
        new_ids.update(set(ledger[section]).difference(previous.get(section, {})))
    slots = {key for key in new_ids if ledger["reservations"][key]["status"] == "reserved"
             and ledger["reservations"][key]["level"] in ("FULL", "TARGETED")}
    _check_worker_files(task_fd, ledger, slots)
    if existing_doc is None or existing_doc["generation"] != ledger["generation"]:
        _account_time(ledger)
    else:
        _require(existing_doc == ledger, "change without new event")
    _validate_ledger(ledger)
    encoded = rs.bounded_state_bytes(ledger, ledger=True)
    # Install the binding first. Interruption before the ledger write must
    # require reconciliation, never reopen the review with fresh capacity.
    names = set(os.listdir(task_fd))
    if rs.STATE_FILE in names and rs.PAIR_FILE not in names:
        rs._atomic_write_dirfd(task_fd, rs.PAIR_FILE, _pair_identity(ledger), allow_replace=False)
    rs._atomic_write_dirfd(task_fd, LEDGER_FILE, encoded, allow_replace=True)
    rs._atomic_write_dirfd(task_fd, rs.PROGRESS_FILE, render_progress_md(ledger).encode("utf-8"), allow_replace=True)


def save_ledger(task_dir: Path, ledger: dict, *, expected_on_disk_generation: int | None = None, repo_root: Path | None = None) -> None:
    _validate_ledger(ledger)
    task_fd, lock_fd = _open_checked_task_dir(task_dir, write=True, repo_root=repo_root)
    try:
        _save_ledger_locked(task_fd, ledger, expected_on_disk_generation=expected_on_disk_generation)
    finally:
        if lock_fd >= 0:
            try:
                fcntl.flock(lock_fd, fcntl.LOCK_UN)
            except OSError:
                pass
            os.close(lock_fd)
        os.close(task_fd)


def restore_progress(task_dir, writer):
    fd, lock = _open_checked_task_dir(task_dir, write=True)
    try:
        _require(rs.HANDOFF_TX not in os.listdir(fd), "interrupted handoff")
        doc = rs.strict_json_loads(rs._read_private_file_dirfd(fd, LEDGER_FILE))
        _validate_ledger(doc)
        _matching_review(fd, doc)
        _require(doc["writer"]["active"] and doc["writer"]["id"] == writer, "wrong coordinator")
        rs._atomic_write_dirfd(fd, rs.PROGRESS_FILE, render_progress_md(doc).encode())
    finally:
        os.close(lock)
        os.close(fd)


def load_ledger(task_dir: Path, *, repo_root: Path | None = None) -> dict:
    task_fd, lock_fd = _open_checked_task_dir(task_dir, write=False, repo_root=repo_root)
    try:
        _require(rs.HANDOFF_TX not in os.listdir(task_fd), "finish interrupted handoff")
        raw = rs._read_private_file_dirfd(task_fd, LEDGER_FILE)
        _matching_review(task_fd, rs.strict_json_loads(raw))
    finally:
        if lock_fd >= 0:
            os.close(lock_fd)
        os.close(task_fd)
    doc = rs.strict_json_loads(raw)
    _validate_ledger(doc)
    return doc


def _expect_fail(fn, *args, **kwargs) -> None:
    try:
        fn(*args, **kwargs)
    except (LedgerError, rs.ReviewError, OSError):
        return
    raise AssertionError(f"expected failure for {getattr(fn, '__name__', fn)}")


def _fixture_cycle_fields(doc, key):
    import test_plan
    entry = doc["reservations"][key]
    plan = dict(task_id=doc["task_id"], base_commit=doc["base_commit"], policy_id="fixture", chosen_level="FULL",
                flags=dict(purpose=entry["purpose"], reservation=key), blocked=False)
    plan["plan_id"] = rs.sha256_bytes(test_plan._canonical_bytes(plan))
    return dict(cycle_plan=plan, execution=dict(report=key + "-report.json", plan_id=plan["plan_id"]))


def _final_fixture(doc, key, *, outcome="PASS", active=0, tests=0):
    """Model the full protected obligation in isolated accounting fixtures."""
    record_write_intent(doc, intent_id=key, reservation_id=key, event_id="intent-" + key,
                        expected_generation=doc["generation"], paths=["README.md"], backup_sha256="b"*64)
    record_frozen_candidate(doc, candidate_id=key, reservation_id=key, event_id="freeze-" + key,
                            expected_generation=doc["generation"], tree_oid="a"*64, candidate_digest="c"*64)
    plan = _fixture_cycle_fields(doc, key)["cycle_plan"]
    fields = dict(launch_id=key, reservation_id=key, event_id="start-" + key, expected_generation=doc["generation"],
                  candidate_digest="c"*64, execution=dict(report=key + "-report.json", plan_id=plan["plan_id"]))
    _expect_fail(start_launch, doc, **fields)
    _expect_fail(start_launch, doc, cycle_plan=dict(plan, blocked=True), **fields)
    _expect_fail(start_launch, doc, cycle_plan=plan, **dict(fields, execution=dict(fields["execution"], pilot={})))
    start_launch(doc, cycle_plan=plan, **fields)
    complete_launch(doc, launch_id=key, event_id="end-" + key, expected_generation=doc["generation"],
                    outcome=outcome, active_seconds_spent=active, test_seconds_spent=tests, report_sha256="d"*64)
    _expect_fail(settle_cycle, doc, "verified_pilot", dict(launch=key, plan_id=plan["plan_id"]), doc["generation"])
    settle_cycle(doc, "verified_cycle", dict(launch=key, regression="FAIL" if outcome == "FAIL" else "PASS", report_sha256="d"*64,
                 receipt_sha256="e"*64, summary_sha256="f"*64, plan_id=plan["plan_id"]), doc["generation"])


def _owner_choice_tests():
    base = dict(task_id="owner-fixture", risk="HIGH", client="codex", writer_id="first",
                base_commit="a"*64, base_tree="b"*64)
    expected = {"SMALL": (1800, 600, 6, 3), "MEDIUM": (3600, 1200, 12, 4), "LARGE": (5400, 1800, 18, 6)}
    plan = dict(done_pl="Sprawdzono poprzednią wersję.", remaining_pl="sprawdzenie zmian.",
                reason_pl="Kończy się budżet.", eta_pl="15–20 min pracy", margin_pl="Obejmuje dodatkową poprawkę.",
                minimum=dict(full_starts=2), recommended=dict(full_starts=3, local_starts=1))
    request = dict(completed_ids=["checked"], remaining_ids=["work"], reason="fixture",
                   minimum_deltas=dict(full_starts=2), proposal=plan)
    def grant_for(offer, choice, number, custom=None):
        amounts = custom if choice == "custom" else offer["options"][choice-1]["deltas"]
        return dict(task_id=base["task_id"], grant_id=f"decision-{number}", request_id=offer["request_id"],
                    issued_at_generation=offer["generation"], decision="CUSTOM" if choice == "custom" else
                    "PAUSE_ONLY" if choice == 4 else "GRANTED", at=rs.utc_now(), reason="fixture", approved_by="owner",
                    deltas=amounts, choice=choice, offer_sha256=rs.sha256_bytes(rs.canonical_json_bytes(offer)))

    for size, fixed in expected.items():
        doc = new_ledger(binding=True, size=size, **base)
        assert default_extension(size) == dict(zip(GRANT_DELTA_KEYS, fixed))
        for i in range(2):
            request_extension(doc, request_id=f"need-{i}", event_id=f"ask-{i}",
                              expected_generation=doc["generation"], **request)
            choice = grant_for(_owner_offer(doc), 1, i)
            apply_owner_grant(doc, grant=choice, event_id=f"pay-{i}", expected_generation=doc["generation"])
            assert all(effective_limits(doc)[k] == _base_limits_sec(size)[k] + (i+1)*v
                       for k, v in zip(GRANT_DELTA_KEYS, fixed))
            assert not doc["paused"] and not doc["publication_authority"] and doc["limits"] == SIZE_LIMITS[size]
            _validate_ledger(doc)

    held = new_ledger(binding=True, size="SMALL", **base)
    request_extension(held, request_id="offer", event_id="ask", expected_generation=1, **request)
    apply_owner_grant(held, grant=grant_for(_owner_offer(held), 4, 1), event_id="defer",
                      expected_generation=held["generation"])
    begin_owner_pause(held, event_id="independent", expected_generation=held["generation"], reason="STOP")
    apply_owner_grant(held, grant=grant_for(_owner_offer(held), 2, 2), event_id="finance",
                      expected_generation=held["generation"])
    _validate_ledger(held)
    assert held["pending_extension_request"]["resolved"] and owner_stopped(held)
    end_owner_pause(held, event_id="release", expected_generation=held["generation"])

    closed = new_ledger(binding=True, size="SMALL", units=[dict(id="ended", local_starts=1)], **base)
    transfer_unused_allocation(closed, from_unit="ended", transfer_id="close", event_id="close",
                               unused_local_starts=1, expected_generation=closed["generation"])
    needed = dict(active_seconds=60, local_starts=1)
    request_extension(closed, request_id="final", event_id="ask-final", expected_generation=closed["generation"],
                      **dict(request, minimum_deltas=needed, proposal=dict(plan, minimum=needed, recommended=needed)))
    apply_owner_grant(closed, grant=grant_for(_owner_offer(closed), 3, 1), event_id="fund-final",
                      expected_generation=closed["generation"])
    for run, purpose, outcome in (("closing", "final_candidate", "FAIL"), ("correction", "discretionary", "PASS")):
        reserve_validation(closed, reservation_id=run, level="FULL", event_id="reserve-" + run,
                           purpose=purpose, cause_id="continued", expected_generation=closed["generation"],
                           active_seconds=100, test_seconds=90)
        assert _write_funded(closed, run)
        _final_fixture(closed, run, outcome=outcome, active=90, tests=80)
    assert closed["causes"]["continued"]["attempts"] == 1 and not terminal_full_pending(closed)
    _validate_ledger(closed)

    # No extra FULL can be assigned while all local slots have been spent.
    wanted = dict(local_starts=4, full_starts=1)
    held = new_ledger(binding=True, size="SMALL", units=[dict(id="unit", local_starts=10, active_seconds=100, local_test_seconds=100)], **base)
    for i in range(10):
        run = f"quick-{i}"
        reserve_validation(held, reservation_id=run, level="QUICK", unit_id="unit", event_id="r-" + run,
                           expected_generation=held["generation"], active_seconds=2, test_seconds=1)
        start_launch(held, launch_id=run, reservation_id=run, event_id="l-" + run, candidate_digest="a"*64,
                     expected_generation=held["generation"])
        complete_launch(held, launch_id=run, outcome="PASS", report_sha256="b"*64, event_id="c-" + run,
                        expected_generation=held["generation"], active_seconds_spent=1, test_seconds_spent=1)
    assert evaluate_budget(held)["free"]["full_starts"] == 3
    request_extension(held, request_id="paired", event_id="unpaired", expected_generation=held["generation"],
                      **dict(request, minimum_deltas=wanted, proposal=dict(plan, minimum=wanted, recommended=wanted)))
    _validate_ledger(held)

    # A separate owner hold spans a budget decision, restart and replay.
    with tempfile.TemporaryDirectory() as tmp:
        td = Path(tmp)
        held = new_ledger(binding=True, size="SMALL", **base)
        begin_owner_pause(held, event_id="hold", expected_generation=held["generation"], reason="owner hold")
        start = held["active_pause_monotonic"]
        request_extension(held, request_id="fund", event_id="ask-held", expected_generation=held["generation"], **request)
        _expect_fail(end_owner_pause, held, event_id="early", expected_generation=held["generation"])
        choice = grant_for(_owner_offer(held), 2, 1)
        gen = held["generation"]
        apply_owner_grant(held, grant=choice, event_id="paid-on-hold", expected_generation=gen)
        save_ledger(td, held)
        resumed = load_ledger(td)
        apply_owner_grant(resumed, grant=choice, event_id="paid-on-hold", expected_generation=gen)
        assert resumed == held and held["pending_extension_request"]["resolved"] and held["paused"]
        assert held["active_pause_monotonic"] == start and not held["pauses"]
        _expect_fail(reserve_validation, resumed, reservation_id="new", event_id="extra", level="FULL",
                     active_seconds=100, test_seconds=90, expected_generation=resumed["generation"])
        end_owner_pause(resumed, event_id="released", expected_generation=resumed["generation"])
        assert len(resumed["pauses"]) == 1 and not resumed["paused"]
        request_extension(resumed, request_id="normal", event_id="ask-next",
                          expected_generation=resumed["generation"], **request)
        wrong = copy.deepcopy(resumed)
        wrong["active_pause_monotonic"] += 1
        _expect_fail(_validate_ledger, wrong)
        from unittest.mock import patch
        with patch.object(time, "monotonic", side_effect=[resumed["active_pause_monotonic"] + 1.125]):
            apply_owner_grant(resumed, grant=grant_for(_owner_offer(resumed), 2, 2), event_id="normal-payment",
                              expected_generation=resumed["generation"])
        assert resumed["pauses"][-1]["duration_seconds"] == 1.125
        assert len(resumed["pauses"]) == 2 and not resumed["paused"]
        _validate_ledger(resumed)

    # Reach each boundary independently, then all four using isolated accounting only.
    for exhausted in [(key,) for key in GRANT_DELTA_KEYS] + [GRANT_DELTA_KEYS]:
        doc = new_ledger(binding=True, size="SMALL", **base)
        full = "full_starts" in exhausted
        count = 12 if "local_starts" in exhausted else 5 if full else 1
        for i in range(count):
            key = f"charge-{i}"
            purpose = ("final_candidate", "post_publication")[i] if i < 2 else "discretionary"
            level = "FULL" if i < 2 or (full and i < 5) else "QUICK"
            # Local-only exhaustion uses QUICK throughout and preserves both gates.
            if not full:
                purpose, level = "discretionary", "QUICK"
                if i == 10:
                    break
            reserve_validation(doc, reservation_id=key, event_id="fund-"+key, expected_generation=doc["generation"],
                               level=level, purpose=purpose, active_seconds=1, test_seconds=1, cause_id=key)
            test = 1200 if "local_test_seconds" in exhausted and i == count-1 else 0
            active = 3600 if "active_seconds" in exhausted and i == count-1 else test
            if purpose == "final_candidate":
                _final_fixture(doc, key, active=active, tests=test)
                continue
            start_launch(doc, launch_id=key, reservation_id=key, event_id="start-"+key,
                         expected_generation=doc["generation"], candidate_digest="c"*64)
            complete_launch(doc, launch_id=key, event_id="end-"+key, expected_generation=doc["generation"],
                            outcome="PASS", active_seconds_spent=active, test_seconds_spent=test, report_sha256="d"*64)
        _expect_fail(reserve_validation, doc, reservation_id="extra", event_id="extra", level="FULL",
                     active_seconds=1, test_seconds=1, expected_generation=doc["generation"])
        needed = {k: 1 for k in exhausted}
        proposal = dict(plan, minimum=needed, recommended=needed)
        request_extension(doc, request_id="limit", event_id="limit", expected_generation=doc["generation"],
                          **dict(request, minimum_deltas=needed, proposal=proposal))
        offer = _owner_offer(doc)
        assert {k for k in GRANT_DELTA_KEYS if offer["budget"]["usable"][k] <= 0} == set(exhausted)
        assert offer["options"][2]["deltas"] == _resources(needed)

    # Reopen a pre-measurement automatic hold, both before and after the offer feature.
    from unittest.mock import patch
    for use_offer in (False, True):
        with tempfile.TemporaryDirectory() as tmp, patch.object(time, "monotonic", return_value=100) as clock:
            folder = Path(tmp)
            doc = new_ledger(binding=True, size="SMALL", start_clock=True, **base)
            clock.return_value = 110
            options = dict(request, proposal=plan if use_offer else None)
            request_extension(doc, request_id="legacy", event_id="ask", expected_generation=doc["generation"], **options)
            # Construct historical input before any durable save. Preserve both live anchors.
            del doc["events"][-1]["detail"]["pause_clock"]
            del doc["pending_extension_request"]["pause_clock"]
            save_ledger(folder, doc)
            previous = load_ledger(folder)
            gen = previous["generation"]
            clock.return_value = 140
            if use_offer:
                consent = grant_for(_owner_offer(previous), 2, 1)
            else:
                consent = dict(task_id=base["task_id"], grant_id="legacy-payment", request_id="legacy",
                               issued_at_generation=gen, decision="GRANTED", at=rs.utc_now(), reason="fixture",
                               approved_by="owner", deltas=dict(full_starts=2))
            pay = dict(grant=consent, event_id="pay", expected_generation=gen)
            with patch.dict(globals(), current_boot_id=lambda: "different"):
                _expect_fail(apply_owner_grant, doc, **pay)
            assert doc == previous
            if not use_offer:
                wrong = copy.deepcopy(previous)
                wrong["active_pause_monotonic"] += 1
                apply_owner_grant(wrong, **pay)
                _expect_fail(save_ledger, folder, wrong, expected_on_disk_generation=gen)
                assert load_ledger(folder) == previous
            apply_owner_grant(doc, **pay)
            save_ledger(folder, doc, expected_on_disk_generation=gen)
            restored = load_ledger(folder)
            assert restored["events"][:len(previous["events"])] == previous["events"]
            assert not restored["paused"] and restored["usage"]["owner_pause_seconds"] == 30
            assert restored["usage"]["active_seconds"] == 10 and restored["grants"] == [consent]
            apply_owner_grant(restored, **pay)
            assert restored == doc
            for key, invalid in (("request_id", "other"), ("monotonic_s", 120), ("boot_id", "other")):
                bad = copy.deepcopy(restored)
                next(e for e in bad["events"] if e["op"] == "pause_end")["detail"]["legacy_clock"][key] = invalid
                bad["pauses"][-1]["legacy_clock"][key] = invalid
                _expect_fail(_validate_ledger, bad)

    # CLI boundary: pause and clock both land before the authoritative offer.
    for selection in (1, 2, 3, 4, "custom"):
        with tempfile.TemporaryDirectory() as tmp:
            directory = Path(tmp)
            doc = new_ledger(binding=True, size="MEDIUM" if selection == 3 else "SMALL", start_clock=True, **base)
            if selection in (2, 3):
                def advance(fn, **fields):
                    return fn(doc, event_id="step-" + str(doc["generation"]),
                              expected_generation=doc["generation"], **fields)

                def run_start(key):
                    advance(start_launch, reservation_id=key, launch_id=key, candidate_digest="d"*64,
                            **_fixture_cycle_fields(doc, key))

                full = dict(level="FULL", active_seconds=20, test_seconds=10, cause_id="edit")
                for i in range(2 if selection == 2 else 4):
                    key = f"prior-{i}"
                    advance(reserve_validation, reservation_id=key, **full)
                    run_start(key)
                    advance(complete_launch, launch_id=key, outcome="PASS", active_seconds_spent=0,
                            test_seconds_spent=0, report_sha256="b"*64)
                units = ["original"] if selection == 2 else ["original", "donor"]
                advance(allocate_units, units=[dict(id=k, objective="verify", exit_condition="pass",
                        active_seconds=300, local_test_seconds=100, local_starts=1, full_starts=1) for k in units])
                advance(reserve_validation, reservation_id="edit", unit_id="original", **full)
                advance(record_write_intent, reservation_id="edit", intent_id="edit", paths=["README.md"],
                        backup_sha256="b"*64)
                advance(record_frozen_candidate, reservation_id="edit", candidate_id="edit",
                        tree_oid="c"*64, candidate_digest="d"*64)
                run_start("edit")
                _expect_fail(advance, request_extension, request_id="busy", **request)
                advance(complete_launch, launch_id="edit", outcome="INTERRUPTED" if selection == 2 else "BLOCKED",
                        active_seconds_spent=0, test_seconds_spent=0)
                _expect_fail(advance, transfer_unused_allocation, transfer_id="return", from_unit="original",
                             unused_active_seconds=0, unused_test_seconds=0)
                replacement = dict(full, reservation_id="fresh", purpose="owed_verification",
                                   for_edit="edit", unit_id="original")
                assert not unit_balance(doc, "original")["full_starts"]
                if selection == 2:
                    assert not evaluate_budget(doc)["usable"]["full_starts"]
                _expect_fail(advance, reserve_validation, **replacement)
            if selection == "custom":
                # Exercise the actual CLI with a long, still-readable history.
                for i in range(40):
                    if len(rs.canonical_json_bytes(doc)) > rs.MAX_JSON_BYTES:
                        break
                    for j in range(7):
                        pos = str(doc["generation"])
                        begin_owner_pause(doc, event_id="hold-" + pos, reason=chr(0x10000) * 250,
                                          expected_generation=doc["generation"])
                        end_owner_pause(doc, event_id="end-" + pos, expected_generation=doc["generation"])
                assert len(rs.canonical_json_bytes(doc)) > rs.MAX_JSON_BYTES
            save_ledger(directory, doc)
            current = load_ledger(directory)
            def invoke(command, event, generation, payload, expected):
                path = directory / "input.json"
                path.write_bytes(rs.canonical_json_bytes(payload))
                path.chmod(0o600)
                suffix = ["--request-id", "next", "--input-json"] if command == "request-extension" else ["--grant-json"]
                args = [sys.executable, "-IB", str(Path(__file__).resolve()), command, "--task-dir", tmp,
                        "--event-id", event, "--expected-generation", str(generation), *suffix, str(path)]
                proc = sp.run(args, capture_output=True, timeout=30)
                assert proc.returncode == expected, (proc.stdout[-250:], proc.stderr[-250:])
                return json.loads(proc.stdout) if expected != 1 else None
            first = dict(request)
            if selection == 1:
                first = dict(request, minimum_deltas=dict(full_starts=4),
                             proposal=dict(plan, minimum=dict(full_starts=4), recommended=dict(full_starts=5)))
            answer = invoke("request-extension", "ask", current["generation"], first, 2)
            saved = load_ledger(directory)
            assert saved["generation"] > current["generation"]+1 and saved["usage"]["active_seconds"] > 0
            assert answer["generation"] == saved["generation"] and answer["budget"] == evaluate_budget(saved)
            assert answer["offer"] == _owner_offer(saved)
            raw = (directory / LEDGER_FILE).read_bytes()
            assert answer["offer"]["ledger_sha256"] == rs.sha256_bytes(raw)
            assert raw == (rs._compact_bytes(saved) if selection == "custom" else rs.canonical_json_bytes(saved))
            message = answer["message_pl"]
            assert message.startswith("Praca została wstrzymana") and tmp not in message and base["task_id"] not in message
            assert [message.index(label) for label in OWNER_CHOICES] == sorted(message.index(label) for label in OWNER_CHOICES)
            assert ("nie wystarczy do wznowienia" in message) == (selection == 1)
            event = "selected"
            grant = grant_for(answer["offer"], selection, 1, dict(full_starts=2, active_seconds=1.125))
            gen = saved["generation"]
            assert grant["offer_sha256"] == answer["offer_sha256"]
            if selection == 2:
                # Restore a missing offer after interruption with the same request and no second debit.
                (directory / f"budget-offer-{gen}.json").unlink()
                invoke("apply-grant", event, gen, grant, 1)
                assert invoke("request-extension", "ask", current["generation"], first, 2) == answer
                for bad in (dict(grant, offer_sha256="0"*64), dict(grant, choice=3),
                            dict(grant, deltas=dict(full_starts=9)), dict(grant, issued_at_generation=gen-1)):
                    invoke("apply-grant", event, gen, bad, 1)
                    assert load_ledger(directory) == saved
            if selection == 3:
                state = chat_status(saved, now=900, opened=[], verified=[], activity="testem")
                _append_event(saved, event_id="delivery", op="chat_delivery", detail=state, expected_generation=gen)
                save_ledger(directory, saved, expected_on_disk_generation=gen)
                gen = saved["generation"]
                assert _owner_offer(saved) == answer["offer"]
            result = invoke("apply-grant", event, gen, grant, 0)
            after = load_ledger(directory)
            assert result["generation"] == after["generation"] and result["budget"] == evaluate_budget(after)
            assert after["paused"] == (selection in (1, 4)) and after["grants"] == [grant]
            assert _protection(after) == _protection(saved) and not after["publication_authority"]
            assert after["usage"]["active_seconds"] >= saved["usage"]["active_seconds"]
            for k, v in _resources(grant["deltas"]).items():
                assert effective_limits(after)[k] == effective_limits(saved)[k] + v
            (directory / rs.PROGRESS_FILE).write_text("stale")
            assert invoke("apply-grant", event, gen, grant, 0) == result
            assert load_ledger(directory) == after and (directory / rs.PROGRESS_FILE).read_text() == render_progress_md(after)
            if selection in (2, 3):
                doc = load_ledger(directory)
                pair = dict(local_starts=1, full_starts=1)
                if selection == 2:
                    advance(assign_grant, grant_id=grant["grant_id"], starts={"original": pair})
                else:
                    advance(redistribute, from_unit="donor", to_unit="original", amounts=pair, reason="owed FULL")
                assert doc["usage"] == after["usage"] and _protection(doc) == _protection(saved)
                assert outstanding(doc) == {"edit": "EXECUTE_OWED_CHECKS"}
                advance(reserve_validation, **replacement)
                run_start("fresh")
                advance(complete_launch, launch_id="fresh", outcome="PASS", active_seconds_spent=8,
                        test_seconds_spent=7, report_sha256="b"*64)
                _expect_fail(advance, request_extension, request_id="unverified", **request)
                advance(_append_event, op="verified_cycle", detail=dict(launch="fresh", regression="PASS",
                        report_sha256="b"*64, plan_id=doc["launches"]["fresh"]["execution"]["plan_id"],
                        receipt_sha256="e"*64, summary_sha256="0"*64))
                assert not outstanding(doc) and doc["usage"]["full_starts"] == saved["usage"]["full_starts"] + 1
                assert doc["launches"]["edit"] == saved["launches"]["edit"]
                _validate_ledger(doc)
            if selection == 1:
                assert result["offer"]["options"][2]["deltas"]["full_starts"] == 1
                assert result["offer"]["options"][0]["deltas"] == default_extension("SMALL")
                follow = grant_for(result["offer"], 3, 2)
                invoke("apply-grant", "rest", after["generation"], dict(follow, offer_sha256=grant["offer_sha256"]), 1)
                invoke("apply-grant", "rest", after["generation"], follow, 0)
                final = load_ledger(directory)
                assert not final["paused"] and effective_limits(final)["full_starts"] == 9


def _worker_pause_tests():
    from unittest.mock import patch
    # Hold [100,220]. Each case ends with 30 seconds of resumed work.
    for intervals, expected in [
        ([(120, 180, 180)], 190), ([(120, 180, 245)], 190),
        ([(80, 140, 140)], 170), ([(200, 240, 240)], 150),
        ([(80, 240, 245)], 250), ([(20, 80, 245)], 130),
        ([(140, 200, 230), (110, 170, 245)], 220),
    ]:
        with tempfile.TemporaryDirectory() as tmp, patch.object(time, "monotonic", return_value=10) as clock:
            folder = Path(tmp)
            doc = new_ledger(binding=True, task_id="clock-hold", size="SMALL", risk="HIGH", client="codex",
                             writer_id="first", base_commit="a"*64, base_tree="b"*64, start_clock=True)
            boot = doc["clock"]["boot_id"]

            def step(fn, **fields):
                return fn(doc, event_id="step-" + str(doc["generation"]), expected_generation=doc["generation"], **fields)

            step(allocate_units, units=[dict(id="work", objective="run", exit_condition="checked", active_seconds=2200,
                                           local_test_seconds=400, local_starts=3, full_starts=3)])
            for index in range(len(intervals)):
                key = "task-" + str(index)
                step(reserve_validation, reservation_id=key, unit_id="work", cause_id="clock", level="FULL",
                     active_seconds=170, test_seconds=160)
                if len(intervals) == 1:
                    step(record_write_intent, reservation_id=key, intent_id=key, paths=["README.md"], backup_sha256="b"*64)
                    step(record_frozen_candidate, reservation_id=key, candidate_id=key, candidate_digest="d"*64, tree_oid="c"*64)

            def launch(key):
                fields = _fixture_cycle_fields(doc, key) if len(intervals) == 1 else {}
                step(start_launch, reservation_id=key, launch_id=key, candidate_digest="d"*64, worker_boot_id=boot, **fields)

            inside = len(intervals) == 1 and intervals[0][0] >= 100
            for index in range(len(intervals)):
                launch("task-" + str(index))
            clock.return_value = 110
            step(begin_owner_pause, reason="wait")
            _account_time(doc)
            for index, (start, end, observed) in enumerate(intervals):
                if observed > 220 and doc["paused"]:
                    clock.return_value = 230
                    step(end_owner_pause)
                    _account_time(doc)
                clock.return_value = observed + 10
                window = dict(start_ms=(10 + start)*1000, end_ms=(10 + end)*1000, boot_id=boot)
                key = "task-" + str(index)
                fields = dict(launch_id=key, outcome="PASS", report_sha256="e"*64, event_id="complete-" + key,
                              expected_generation=doc["generation"], active_seconds_spent=end-start,
                              test_seconds_spent=end-start, worker_clock=window)
                _expect_fail(complete_launch, doc, **dict(fields, worker_clock=dict(window, end_ms=window["end_ms"]+1)))
                complete_launch(doc, **fields)
                once = copy.deepcopy(doc)
                complete_launch(doc, **fields)
                assert doc == once
            if doc["paused"]:
                clock.return_value = 230
                step(end_owner_pause)
            clock.return_value = 260
            _account_time(doc)
            save_ledger(folder, doc)
            doc = load_ledger(folder)
            assert doc["usage"]["active_seconds"] == expected and doc["usage"]["owner_pause_seconds"] == 120
            assert doc["usage"]["local_test_seconds"] == sum(b-a for a, b, _ in intervals)
            assert unit_balance(doc, "work")["active_seconds"] == 2200 - expected
            if expected == 190:
                clock.return_value += 1921
                _expect_fail(step, reserve_validation, reservation_id="extra", level="FULL", purpose="handoff",
                             active_seconds=200, test_seconds=10)
            broken = copy.deepcopy(doc)
            next(e for e in broken["events"] if e["op"] == "complete")["detail"]["clock_charge"]["offset_ms"] += 1
            _expect_fail(_validate_ledger, broken)


def _partial_spend_tests():
    for level in ("QUICK", "TARGETED"):
        doc = new_ledger(binding=True, task_id="time-grant", size="MEDIUM", risk="HIGH", client="codex",
                         writer_id="first", base_commit="a"*64, base_tree="b"*64)

        def step(fn, **fields):
            return fn(doc, event_id="step-" + str(doc["generation"]), expected_generation=doc["generation"], **fields)

        def fund(key, amounts):
            step(request_extension, request_id=key, completed_ids=["partial"], remaining_ids=["work"],
                 reason="fixture", minimum_deltas=amounts)
            step(apply_owner_grant, grant=dict(task_id=doc["task_id"], grant_id=key, request_id=key,
                 decision="CUSTOM", approved_by="owner", issued_at_generation=doc["generation"],
                 at=rs.utc_now(), reason="fixture", deltas=amounts))

        step(allocate_units, units=[dict(id=k, objective="run", exit_condition="checked", active_seconds=300,
                                       local_test_seconds=100, local_starts=2, full_starts=2) for k in ("a", "b")])
        protected = _protection(doc)
        step(reserve_validation, reservation_id="partial", unit_id="a", cause_id="fixture", level=level,
             active_seconds=20, test_seconds=10)
        step(start_launch, reservation_id="partial", launch_id="partial", candidate_digest="d"*64)
        step(complete_launch, launch_id="partial", outcome="PASS", report_sha256="b"*64,
             active_seconds_spent=10, test_seconds_spent=8)
        prior = unit_balance(doc, "a")
        assert prior == dict(active_seconds=290, local_test_seconds=92, local_starts=1, full_starts=2)
        for key, uid in (("active_seconds", "b"), ("local_test_seconds", "a")):
            fund(key, {key: 1.125})
            before = copy.deepcopy(doc)
            _expect_fail(step, assign_grant, grant_id=key, starts={uid: {key: 1.126}})
            assert doc == before
            fields = dict(grant_id=key, starts={uid: {key: 1.125}}, event_id="assign-" + key,
                          expected_generation=doc["generation"])
            assign_grant(doc, **fields)
            with tempfile.TemporaryDirectory() as tmp:
                save_ledger(Path(tmp), doc)
                restored = load_ledger(Path(tmp))
                assign_grant(restored, **fields)
                assert restored == doc
            for name in ("a", "b"):
                expected = unit_balance(before, name)
                if name == uid:
                    expected[key] += 1.125
                assert unit_balance(doc, name) == expected
            assert doc["usage"] == before["usage"] and _protection(doc) == protected
            assert effective_limits(doc) == effective_limits(before)
        transfer = dict(from_unit="a", to_unit="b", reason="time after " + level)
        before = copy.deepcopy(doc)
        for excess in (dict(local_starts=1), dict(active_seconds=291),
                       dict(local_test_seconds=93.126), dict(active_seconds=250)):
            _expect_fail(step, redistribute, **transfer, amounts=excess)
            assert doc == before
        # Both endpoints retain valid budgets. Test seconds can move alone
        # when the recipient already has enough active time.
        step(redistribute, **transfer, amounts=dict(active_seconds=1))
        move = dict(transfer, amounts=dict(local_test_seconds=93.125), event_id="move-tests",
                    expected_generation=doc["generation"])
        redistribute(doc, **move)
        assert unit_balance(doc, "a") == dict(prior, active_seconds=289, local_test_seconds=0)
        assert unit_balance(doc, "b") == dict(unit_balance(before, "b"), active_seconds=302.125,
                                               local_test_seconds=193.125)
        with tempfile.TemporaryDirectory() as tmp:
            save_ledger(Path(tmp), doc)
            recovered = load_ledger(Path(tmp))
            redistribute(recovered, **move)
            _expect_fail(redistribute, recovered, **dict(move, amounts=dict(local_test_seconds=1)))
            assert recovered == doc
        step(redistribute, from_unit="b", to_unit="a", amounts=move["amounts"], reason="return unused time")
        assert doc["usage"] == before["usage"] and _protection(doc) == protected
        assert effective_limits(doc) == effective_limits(before)
        _validate_ledger(doc)
        fund("mixed", dict(local_starts=1, full_starts=1))
        # Adding one of each to A would still leave three FULL for two local
        # starts. B can receive the pair without reviving any spent capacity.
        before = copy.deepcopy(doc)
        pair = dict(local_starts=1, full_starts=1)
        _expect_fail(step, assign_grant, grant_id="mixed", starts={"a": pair})
        assert doc == before
        step(assign_grant, grant_id="mixed", starts={"b": pair})
        full = dict(unit_id="a", cause_id="fixture", level="FULL", active_seconds=20, test_seconds=10)
        step(reserve_validation, reservation_id="one", **full)
        assert unit_balance(doc, "a")["full_starts"] == 1 and not unit_balance(doc, "a")["local_starts"]
        before = copy.deepcopy(doc)
        _expect_fail(step, reserve_validation, reservation_id="two", **full)
        assert doc == before and _protection(doc) == protected
        _validate_ledger(doc)


def _live_allocation_tests():
    from unittest.mock import patch
    with patch.object(time, "monotonic", return_value=100) as clock:
        doc = new_ledger(binding=True, task_id="clock-units", size="MEDIUM", risk="HIGH", client="codex",
                         writer_id="first", base_commit="a"*64, base_tree="b"*64, start_clock=True)

        def step(fn, **fields):
            return fn(doc, event_id="step-" + str(doc["generation"]), expected_generation=doc["generation"], **fields)

        units = [dict(id="a", objective="edit", exit_condition="verified", active_seconds=100,
                      local_test_seconds=50, local_starts=3, full_starts=2),
                 dict(id="b", objective="review", exit_condition="reviewed", active_seconds=5810,
                      local_test_seconds=200, local_starts=4, full_starts=4)]
        clock.return_value = 103
        _expect_fail(step, allocate_units, units=units)
        units[1]["active_seconds"] -= 3
        step(allocate_units, units=units)
        clock.return_value = 103.5
        full = dict(unit_id="a", level="FULL", cause_id="clock")
        step(reserve_validation, reservation_id="prior", active_seconds=90, test_seconds=20, **full)
        assert doc["events"][-2]["op"] == "account_time" and doc["events"][-2]["detail"]["unit_id"] is None
        step(start_launch, launch_id="prior", reservation_id="prior", candidate_digest="a"*64)
        clock.return_value = 193.5
        step(complete_launch, launch_id="prior", outcome="PASS", active_seconds_spent=90, test_seconds_spent=20,
             report_sha256="b"*64)
        clock.return_value = 201.5
        original = copy.deepcopy(doc)
        assert unit_balance(doc, "a")["active_seconds"] == 2
        _expect_fail(step, redistribute, from_unit="a", to_unit="b", amounts=dict(active_seconds=10), reason="spent")
        _expect_fail(step, transfer_unused_allocation, from_unit="a", transfer_id="returned",
                     unused_active_seconds=10, unused_test_seconds=0)
        _expect_fail(step, reserve_validation, reservation_id="over", active_seconds=10, test_seconds=1, **full)
        assert doc == original
        # The half second before a unit was selected remains a parent charge.
        # It cannot prevent assigning an independently funded start.
        step(request_extension, request_id="need", reason="one FULL", completed_ids=["prior"],
             remaining_ids=["work"], minimum_deltas=dict(full_starts=1))
        step(apply_owner_grant, grant=dict(task_id="clock-units", request_id="need", grant_id="extra",
             issued_at_generation=doc["generation"], decision="GRANTED", at=rs.utc_now(), reason="fixture",
             approved_by="owner", deltas=dict(full_starts=1)))
        step(assign_grant, grant_id="extra", starts={"a": dict(full_starts=1)})
        assert unit_balance(doc, "a")["full_starts"] == 2
        other = copy.deepcopy(doc)
        reserve_validation(other, event_id="switch", expected_generation=other["generation"], unit_id="b",
                           level="QUICK", reservation_id="switch", active_seconds=1, test_seconds=1)
        assert other["events"][-2]["detail"]["unit_id"] == "a"
        assert unit_balance(other, "a")["active_seconds"] == 2
        _validate_ledger(other)
        step(reserve_validation, reservation_id="next", active_seconds=2, test_seconds=1, **full)
        assert _write_funded(doc, "next")
        launch = dict(launch_id="next", reservation_id="next", candidate_digest="a"*64, event_id="launch",
                      expected_generation=doc["generation"])
        boundary = copy.deepcopy(doc)
        start_launch(boundary, **launch)
        assert boundary["usage"]["full_starts"] == doc["usage"]["full_starts"] + 1
        clock.return_value += 0.001
        assert not _write_funded(doc, "next")
        before = copy.deepcopy(doc)
        _expect_fail(start_launch, doc, **launch)
        assert doc == before
        _expect_fail(step, record_write_intent, reservation_id="next", intent_id="next",
                     paths=["README.md"], backup_sha256="d"*64)
        assert not doc["write_intents"]
        _validate_ledger(doc)


def self_test() -> None:
    """Deterministic checks covering T3.4 criteria B01-B09, G01-G06, and PRE-SEC-T34-01..06."""
    _owner_choice_tests()
    _live_allocation_tests()
    _partial_spend_tests()
    _worker_pause_tests()
    import t3_tests
    t3_tests.run()
    # B01 + G02: all three sizes, 75%, 90%, exact ceiling, and protected reserve enforcement
    assert SIZE_LIMITS["SMALL"]["local_starts"] == 12 and SIZE_LIMITS["SMALL"]["full_starts"] == 5
    assert SIZE_LIMITS["MEDIUM"]["local_starts"] == 24 and SIZE_LIMITS["MEDIUM"]["full_starts"] == 8
    assert SIZE_LIMITS["LARGE"]["local_starts"] == 36 and SIZE_LIMITS["LARGE"]["full_starts"] == 12
    led = new_ledger(binding=True,
        task_id="rd-sim", size="SMALL", risk="HIGH",
        base_commit="a" * 64, base_tree="b" * 64, client="antigravity", writer_id="w1",
        protected_reserve=dict(active_seconds=300, local_test_seconds=120, local_starts=2, full_starts=2),
        units=[{"id": "u1", "active_minutes": 40, "local_test_minutes": 15, "local_starts": 6, "full_starts": 2}],
    )
    _expect_fail(reserve_validation, led, reservation_id="excess", event_id="excess", expected_generation=1,
                 level="FULL", active_minutes=45, test_minutes=10, unit_id="u1")
    b = reserve_validation(led, reservation_id="r1", event_id="ev-r1", expected_generation=led["generation"],
                           level="FULL", active_minutes=40, test_minutes=10, unit_id="u1")
    assert _budget_warnings(0, 45, 60, "active_minutes") == ["active_minutes:warn_75"]
    assert b["reserved"]["active_seconds"] == 2400
    start_launch(led, launch_id="l1", reservation_id="r1", event_id="ev-l1",
                 expected_generation=led["generation"], candidate_digest="c" * 64)
    # Idempotent replay does NOT double-count
    b_dup = start_launch(led, launch_id="l1", reservation_id="r1", event_id="ev-l1",
                         expected_generation=led["generation"] - 1, candidate_digest="c" * 64)
    assert b_dup["usage"]["local_starts"] == 1 and b_dup["usage"]["full_starts"] == 1
    b_c = complete_launch(led, launch_id="l1", event_id="ev-c1", expected_generation=led["generation"],
                          outcome="COVERAGE_GAP", active_minutes_spent=54.0, test_minutes_spent=10.0, report_sha256="d" * 64)
    assert "active_minutes:warn_90" in b_c["warnings"] and b_c["prioritize_close"] is True
    _expect_fail(reserve_validation, led, reservation_id="r2", event_id="ev-r2", expected_generation=led["generation"],
                 level="QUICK", active_minutes=7.0, test_minutes=0.0)

    # B02: transfer unused allocation once; double transfer rejected; parent limits unchanged
    assert unit_balance(led, "u1") == dict(active_seconds=0, local_test_seconds=300, local_starts=5, full_starts=1)
    _expect_fail(transfer_unused_allocation, led, transfer_id="unearned", from_unit="u1", event_id="over",
                 expected_generation=led["generation"], unused_active_minutes=10, unused_test_minutes=5,
                 unused_local_starts=2, unused_full_starts=1)
    pool = transfer_unused_allocation(
        led, transfer_id="t1", from_unit="u1", event_id="ev-t1", expected_generation=led["generation"],
        unused_active_minutes=0, unused_test_minutes=5, unused_local_starts=5, unused_full_starts=1,
    )
    assert pool["local_starts"] == 5 and pool["active_seconds"] == 0 and led["limits"]["local_starts"] == 12
    _expect_fail(reserve_validation, led, reservation_id="closed-unit", event_id="after-return",
                 expected_generation=led["generation"], level="QUICK", active_seconds=1, test_seconds=1, unit_id="u1")
    _expect_fail(transfer_unused_allocation, led, transfer_id="t2", from_unit="u1", event_id="ev-t2",
                 expected_generation=led["generation"], unused_active_minutes=1, unused_test_minutes=0,
                 unused_local_starts=0, unused_full_starts=0)

    # B03: concurrent claim rejected while alive or unknown; succeeds once released
    _expect_fail(claim_writer, led, client="codex", writer_id="w2", event_id="ev-cl1", expected_generation=led["generation"],
                 boot_id_fn=lambda: led["writer"]["boot_id"], starttime_fn=lambda _p: led["writer"]["starttime"])
    _expect_fail(claim_writer, led, client="codex", writer_id="w2", event_id="ev-cl-dead",
                 expected_generation=led["generation"], boot_id_fn=lambda: "new-boot", starttime_fn=lambda _: None)
    _expect_fail(claim_writer, led, client="codex", writer_id="w2", event_id="ev-cl-unk", expected_generation=led["generation"],
                 boot_id_fn=lambda: None, starttime_fn=lambda _p: 1)
    release_writer(led, event_id="ev-rel", expected_generation=led["generation"], to_client="codex")
    released = copy.deepcopy(led)
    _expect_fail(begin_owner_pause, led, event_id="ev-no-owner", expected_generation=led["generation"],
                 reason="released")
    assert led == released
    _expect_fail(claim_writer, led, client="antigravity", writer_id="w3", event_id="ev-wrong-rcpt", expected_generation=led["generation"])
    claim_writer(led, client="codex", writer_id="w2", event_id="ev-cl2", expected_generation=led["generation"])
    assert led["writer"]["client"] == "codex" and led["writer"]["id"] == "w2"

    movable = new_ledger(binding=True, task_id="units", size="MEDIUM", risk="HIGH", client="codex",
                         writer_id="first", base_commit="a"*64, base_tree="b"*64)
    cap = dict(active_seconds=500, local_test_seconds=300, local_starts=2, full_starts=1)
    allocate_units(movable, event_id="allocate", expected_generation=1, units=[
        dict(id=name, objective="build", exit_condition="checked", **cap) for name in ("left", "right")])
    before = effective_limits(movable)
    move = dict(from_unit="left", to_unit="right", amounts=cap, reason="repair", event_id="move", expected_generation=2)
    redistribute(movable, **move)
    _validate_ledger(movable)
    assert not any(unit_balance(movable, "left").values()) and unit_balance(movable, "right")["full_starts"] == 2
    assert effective_limits(movable) == before
    _expect_fail(redistribute, movable, **dict(move, event_id="repeat", expected_generation=3))
    more = copy.deepcopy(movable)
    request_extension(more, request_id="extra", event_id="ask", expected_generation=3,
                      completed_ids=[], remaining_ids=["checks"], minimum_deltas={"local_starts": 2}, reason="checks")
    apply_owner_grant(more, event_id="approve", expected_generation=4, grant=dict(
        grant_id="extra", task_id="units", request_id="extra", issued_at_generation=4, approved_by="owner",
        decision="GRANTED", at=rs.utc_now(), reason="checks", deltas=dict(local_starts=2, full_starts=1)))
    grant_args = dict(grant_id="extra", starts={"right": dict(local_starts=2, full_starts=1)},
                      event_id="assignment", expected_generation=more["generation"])
    _expect_fail(assign_grant, more, **dict(grant_args, starts={"right":dict(local_starts=3, full_starts=1)}))
    assign_grant(more, **grant_args)
    assign_grant(more, **grant_args)
    _expect_fail(assign_grant, more, **dict(grant_args, event_id="duplicate", expected_generation=more["generation"]))
    assert unit_balance(more, "right")["local_starts"] == 6 and effective_limits(more)["local_starts"] == 26
    # B02/G04: partial metric sets share one grant, including fractional seconds.
    times = copy.deepcopy(more)
    def fund(key, delta):
        request_extension(times, request_id=key, event_id="ask-"+key, expected_generation=times["generation"],
                          completed_ids=[], remaining_ids=["checks"], minimum_deltas=delta, reason="checks")
        apply_owner_grant(times, event_id="pay-"+key, expected_generation=times["generation"], grant=dict(
            grant_id=key, task_id="units", request_id=key, issued_at_generation=times["generation"],
            approved_by="owner", decision="CUSTOM", at=rs.utc_now(), reason="checks", deltas=delta))
    for k in ("active_seconds", "local_test_seconds"):
        fund(k, {k: 1.125})
        saved = unit_balance(times, "right")
        assign_grant(times, grant_id=k, event_id="add-"+k, expected_generation=times["generation"],
                     starts={"right": {k: 1.125}})
        assert unit_balance(times, "right") == dict(saved, **{k: saved[k]+1.125})
    exact = copy.deepcopy(times)
    fund("limit", dict(local_test_seconds=400))
    limit_args = dict(grant_id="limit", event_id="limit", expected_generation=times["generation"],
                      starts={"right": {"local_test_seconds": 400}})
    assign_grant(times, **limit_args)
    assign_grant(times, **limit_args)
    assert unit_balance(times, "right")["local_test_seconds"] == 1001.125
    times = exact
    fund("mixed", dict(active_seconds=20.013, local_test_seconds=10.011, full_starts=1, local_starts=2))
    args = dict(grant_id="mixed", expected_generation=times["generation"], event_id="mix")
    before = copy.deepcopy(times)
    for invalid in ({"right": {"unknown": 1}}, {"right": {"active_seconds": 0.0014}}, {"left": {"local_test_seconds": 1}},
                    {"right": {"active_seconds": True}}, {"left": {"active_seconds": -1}},
                    {"left": {"active_seconds": 10.001}, "right": {"active_seconds": 10.013}},
                    {"left": {"full_starts": 1}}, {"gone": {"local_starts": 1}}):
        _expect_fail(assign_grant, times, starts=invalid, **args)
        assert before == times
    payload = dict(grant_id="mixed", starts={
        "left": dict(active_seconds=10.001, local_test_seconds=4.001, local_starts=1, full_starts=1),
        "right": dict(active_seconds=10.012, local_test_seconds=6.01, local_starts=1)})
    # Even a grant within its face value cannot replace already consumed time.
    tight = copy.deepcopy(times)
    reserve_validation(tight, reservation_id="spent", event_id="used", expected_generation=tight["generation"],
                       unit_id="right", level="FULL", active_seconds=1, test_seconds=1)
    start_launch(tight, launch_id="spent", reservation_id="spent", event_id="start",
                 expected_generation=tight["generation"], candidate_digest="a"*64)
    complete_launch(tight, launch_id="spent", event_id="end", expected_generation=tight["generation"],
                    outcome="PASS", active_seconds_spent=6000, test_seconds_spent=2000, report_sha256="b"*64)
    _expect_fail(assign_grant, tight, event_id="over", expected_generation=tight["generation"], **payload)
    with tempfile.TemporaryDirectory() as tmp:
        td = Path(tmp)
        save_ledger(td, times)
        spec = td / "mixed.json"
        spec.write_bytes(rs.canonical_json_bytes(payload))
        spec.chmod(0o600)
        cmd = [sys.executable, "-IB", str(Path(__file__).resolve()), "assign-grant", "--task-dir", tmp,
               "--event-id", "mix", "--input-json", str(spec), "--expected-generation", str(times["generation"])]
        sp.run(cmd, check=True, capture_output=True, timeout=30)
        charged = load_ledger(td)
        (td / rs.PROGRESS_FILE).write_text("stale after a durable ledger update")
        sp.run(cmd, check=True, capture_output=True, timeout=30)
        assert load_ledger(td) == charged and (td / rs.PROGRESS_FILE).read_text() == render_progress_md(charged)
        prior, current = evaluate_budget(times), evaluate_budget(charged)
        assert charged["events"][:-1] == times["events"] and prior["allocated"] != current["allocated"]
        assert all(current[k] == prior[k] for k in prior if k not in ("allocated", "free"))
        assert all(current["free"][k] <= prior["free"][k] for k in GRANT_DELTA_KEYS)
        assert unit_balance(charged, "left") == payload["starts"]["left"]
        assert unit_balance(charged, "right")["local_test_seconds"] == 607.135
        _expect_fail(assign_grant, charged, event_id="mix2", expected_generation=charged["generation"], **payload)
        release_writer(charged, event_id="release", expected_generation=charged["generation"], to_client="antigravity")
        claim_writer(charged, client="antigravity", writer_id="next", event_id="claim",
                     expected_generation=charged["generation"])
        save_ledger(td, charged, expected_on_disk_generation=times["generation"]+1)
        assert load_ledger(td)["units"] == charged["units"]
        corrupted = copy.deepcopy(charged)
        corrupted["units"]["left"]["active_seconds_alloc"] += 0.001
        _expect_fail(_validate_ledger, corrupted)
    movable["units"]["left"]["full_starts_alloc"] = 1
    _expect_fail(_validate_ledger, movable)

    tmp_edit = new_ledger(binding=True, task_id="test-edit", size="SMALL", risk="HIGH", client="codex",
                          writer_id="new", base_commit="a"*64, base_tree="b"*64)
    reserve_validation(tmp_edit, reservation_id="edit", event_id="allocate", expected_generation=1,
                       level="FULL", active_seconds=20, test_seconds=10, cause_id="edit")
    _expect_fail(close_task, tmp_edit, event_id="premature", expected_generation=2)
    _expect_fail(reserve_validation, tmp_edit, reservation_id="empty", event_id="zero", expected_generation=2,
                 level="FULL", active_seconds=1, test_seconds=0)
    expired = copy.deepcopy(tmp_edit)
    from unittest.mock import patch
    expired["clock"] = dict(monotonic=1, active_ms=0, excluded_ms=0, boot_id=current_boot_id())
    with patch.object(time, "monotonic", return_value=3600):
        assert _active_ms(expired) == 3599000 and not _write_funded(expired, "edit")
        _expect_fail(record_write_intent, expired, intent_id="edit", reservation_id="edit", event_id="late",
                     expected_generation=2, paths=["README.md"], backup_sha256="b"*64)
    _expect_fail(_s_to_ms, -1)
    assert not expired["write_intents"] and expired["generation"] == 2
    record_write_intent(tmp_edit, intent_id="edit", reservation_id="edit", event_id="intent",
                        expected_generation=2, paths=["README.md"], backup_sha256="b"*64)
    _expect_fail(close_task, tmp_edit, event_id="premature", expected_generation=3)
    _expect_fail(cancel_reservation, tmp_edit, reservation_id="edit", event_id="cancel",
                 reason="unsafe", expected_generation=3)
    assert outstanding(tmp_edit) == {"edit": "CHECK_EDIT"}
    record_frozen_candidate(tmp_edit, candidate_id="edit", reservation_id="edit", event_id="freeze",
                            tree_oid="c"*64, candidate_digest="d"*64, expected_generation=3)
    assert outstanding(tmp_edit) == {"edit": "EXECUTE_OWED_CHECKS"}
    _expect_fail(start_launch, tmp_edit, reservation_id="edit", launch_id="edit", event_id="wrong",
                 candidate_digest="e"*64, expected_generation=4)
    _expect_fail(close_task, tmp_edit, event_id="premature", expected_generation=4)
    _validate_ledger(tmp_edit)
    for field in ("write_intents", "candidates"):
        damaged = copy.deepcopy(tmp_edit)
        damaged[field].clear()
        _expect_fail(_validate_ledger, damaged)
    # A frozen obligation may still finish once. Its existence cannot fund another reservation.
    held = copy.deepcopy(tmp_edit)
    begin_owner_pause(held, event_id="hold", expected_generation=4, reason="owner hold")
    _expect_fail(reserve_validation, held, reservation_id="other", event_id="label", expected_generation=5,
                 level="FULL", purpose="owed_verification", active_seconds=1, test_seconds=1)
    args = dict(event_id="launch", expected_generation=5, candidate_digest="d"*64,
                **_fixture_cycle_fields(held, "edit"))
    _expect_fail(start_launch, held, reservation_id="edit", launch_id="edit", **args)
    assert held["generation"] == 5 and not held["launches"]
    held = copy.deepcopy(tmp_edit)
    for _ in range(2):
        start_launch(held, reservation_id="edit", launch_id="edit", **dict(args, expected_generation=4))
    begin_owner_pause(held, event_id="hold", expected_generation=5, reason="owner hold")
    assert held["usage"]["local_starts"] == held["usage"]["full_starts"] == 1
    complete_launch(held, launch_id="edit", event_id="done", outcome="PASS", report_sha256="b"*64,
                    active_seconds_spent=1, test_seconds_spent=1, expected_generation=6)
    assert held["paused"] and held["usage"]["local_test_seconds"] == 1
    _validate_ledger(held)
    failed = copy.deepcopy(tmp_edit)
    start_launch(failed, launch_id="edit", reservation_id="edit", candidate_digest="d"*64, event_id="launch",
                 expected_generation=4, **_fixture_cycle_fields(failed, "edit"))
    complete_launch(failed, launch_id="edit", event_id="complete", outcome="FAIL", report_sha256="b"*64,
                    active_seconds_spent=1, test_seconds_spent=1, expected_generation=5)
    proof = dict(launch="edit", regression="FAIL", report_sha256="b"*64, receipt_sha256="c"*64,
                 summary_sha256="f"*64, plan_id=failed["launches"]["edit"]["execution"]["plan_id"])
    _expect_fail(settle_cycle, failed, "verified_cycle", dict(proof, plan_id="d"*64), failed["generation"])
    assert outstanding(failed)
    settle_cycle(failed, "verified_cycle", proof, failed["generation"])
    assert failed["causes"]["edit"]["attempts"] == 1
    comparison = copy.deepcopy(tmp_edit)
    for count, raw in enumerate(("PASS", "COVERAGE_GAP", "PASS"), 1):
        key = "edit" if count == 1 else f"edit-{count}"

        def action(fn, **kw):
            return fn(comparison, expected_generation=comparison["generation"], **kw)

        if count > 1:
            action(reserve_validation, reservation_id=key, event_id="verified-" + key,
                   level="FULL", active_seconds=20, test_seconds=10, cause_id="edit")
            action(record_write_intent, reservation_id=key, intent_id=key, event_id="failed-" + key,
                   paths=["README.md"], backup_sha256="b"*64)
            action(record_frozen_candidate, reservation_id=key, candidate_id=key, event_id="freeze-" + key,
                   tree_oid="c"*64, candidate_digest="d"*64)
        action(start_launch, launch_id=key, reservation_id=key, candidate_digest="d"*64,
               event_id="launch-" + key, **_fixture_cycle_fields(comparison, key))
        proof["plan_id"] = comparison["launches"][key]["execution"]["plan_id"]
        action(complete_launch, launch_id=key, event_id="done-" + key, outcome=raw,
               report_sha256="b"*64, active_seconds_spent=1, test_seconds_spent=1)
        resolve = dict(cause_id="edit", event_id="resolve", resolved=True, proof_launch=key, note="fixed")
        _expect_fail(action, record_cause_attempt, **resolve)
        good = copy.deepcopy(comparison)
        settle_cycle(good, "verified_cycle", dict(proof, launch=key, regression="PASS"), good["generation"])
        assert record_cause_attempt(good, expected_generation=good["generation"], **resolve)["resolved"]
        _validate_ledger(good)
        detail = dict(proof, launch=key)
        gen = comparison["generation"]
        assert settle_cycle(comparison, "verified_cycle", detail, gen)
        assert not settle_cycle(comparison, "verified_cycle", detail, gen)
        _expect_fail(action, record_cause_attempt, **resolve)
        assert comparison["causes"]["edit"]["attempts"] == count
        _validate_ledger(comparison)
    _expect_fail(action, reserve_validation, reservation_id="fourth", event_id="fourth",
                 level="FULL", active_seconds=20, test_seconds=10, cause_id="edit")
    _validate_ledger(failed)
    assert not outstanding(failed) and terminal_full_pending(failed)
    _expect_fail(close_task, failed, event_id="close", expected_generation=failed["generation"])
    damaged = copy.deepcopy(failed)
    damaged["events"][-1]["detail"]["regression"] = "PASS"
    _expect_fail(_validate_ledger, damaged)
    with tempfile.TemporaryDirectory() as tmp:
        folder = Path(tmp)
        for ext in (".err", ".out"):
            (folder / ("worker" + ext)).touch(mode=0o600)
        fd = rs._open_dir_nofollow(folder)
        try:
            identity = dict(launch_id="worker", reservation_id="worker", candidate_digest="c"*64,
                            execution=dict(cwd=str(folder), argv=["bash", "scripts/test-regression.sh"],
                                           head="a"*64, report=None), pid=10, starttime=100, boot_id="test")
            for code in (-9, 1, 126):
                rec = dict(identity, elapsed_seconds=3, stdout_truncated=False, stderr_truncated=False,
                           stdout_sha256=rs.sha256_bytes(b""), stderr_sha256=rs.sha256_bytes(b""),
                           timed_out=False, returncode=code, report_sha256=None)
                assert _verified_process_outcome(dict(identity, level="FULL"), rec, fd) == "BLOCKED"
        finally:
            os.close(fd)
    for outcome in ("INTERRUPTED", "BLOCKED"):
        stopped = copy.deepcopy(tmp_edit)
        reserve_again = dict(level="FULL", purpose="owed_verification", active_seconds=20,
                             test_seconds=10, cause_id="edit", for_edit="edit")
        def step(operation, **fields):
            return operation(stopped, expected_generation=stopped["generation"],
                             event_id="step-" + str(stopped["generation"]), **fields)
        def launch(rid, digest):
            step(start_launch, reservation_id=rid, launch_id=rid, candidate_digest=digest,
                 **_fixture_cycle_fields(stopped, rid))
        _expect_fail(step, start_launch, reservation_id="edit", launch_id="edit",
                     candidate_digest="d"*64, execution=dict(report="edit-report.json"))
        launch("edit", "d"*64)
        _expect_fail(step, reserve_validation, reservation_id="live", **reserve_again)
        step(complete_launch, launch_id="edit", outcome=outcome, active_seconds_spent=10, test_seconds_spent=9)
        _expect_fail(step, reserve_validation, reservation_id="bad", **dict(reserve_again, cause_id="other"))
        step(reserve_validation, reservation_id="fresh", **reserve_again)
        _expect_fail(step, reserve_validation, reservation_id="again", **reserve_again)
        _expect_fail(step, start_launch, reservation_id="fresh", launch_id="fresh",
                     candidate_digest="d"*64, **_fixture_cycle_fields(stopped, "edit"))
        _expect_fail(launch, "fresh", "e"*64)
        launch("fresh", "d"*64)
        step(complete_launch, launch_id="fresh", outcome="COVERAGE_GAP", report_sha256="b"*64,
             active_seconds_spent=7, test_seconds_spent=6)
        assert outstanding(stopped) == {"edit": "EXECUTE_OWED_CHECKS"}
        _expect_fail(step, reserve_validation, reservation_id="unverified", **reserve_again)
        step(_append_event, op="verified_cycle", detail=dict(launch="fresh", regression="PASS",
             report_sha256="b"*64, plan_id=stopped["launches"]["fresh"]["execution"]["plan_id"],
             receipt_sha256="e"*64, summary_sha256="0"*64))
        assert not outstanding(stopped) and stopped["usage"]["full_starts"] == 2
        _expect_fail(step, reserve_validation, reservation_id="duplicate", **reserve_again)
        assert stopped["usage"]["local_starts"] == 2 and stopped["usage"]["local_test_seconds"] == 15
        with tempfile.TemporaryDirectory() as tmp:
            save_ledger(Path(tmp), stopped)
            assert load_ledger(Path(tmp)) == stopped
        stopped["candidates"]["edit"]["tree_oid"] = "0"*64
        _expect_fail(_validate_ledger, stopped)
    # B04 & B07: reboot/PID reuse detection + resume decision table
    assert check_worker_liveness("boot-1", 100, 500, boot_id_fn=lambda: "boot-2", starttime_fn=lambda _: 500) == "defunct"
    assert check_worker_liveness("boot-1", 100, 500, boot_id_fn=lambda: "boot-1", starttime_fn=lambda _: 999) == "defunct"
    assert check_worker_liveness("boot-1", 100, 500, boot_id_fn=lambda: "boot-1", starttime_fn=lambda _: 500) == "alive"
    assert decide_resume(writer_liveness="alive", has_reservation=True, edited=False, launched=False, report_complete=False, counters_behind=False, worker_alive=False, evidence_corrupt=False, disk_error=False) == "READ_ONLY_WAIT_LIVE"
    assert decide_resume(writer_liveness="defunct", has_reservation=True, edited=True, launched=True, report_complete=True, counters_behind=True, worker_alive=False, evidence_corrupt=False, disk_error=False) == "RECONCILE_ONCE_NO_RERUN"
    assert decide_resume(writer_liveness="defunct", has_reservation=True, edited=True, launched=True, report_complete=False, counters_behind=False, worker_alive=False, evidence_corrupt=False, disk_error=False) == "RECORD_INTERRUPTED_RESERVE_FRESH"
    assert decide_resume(writer_liveness="defunct", has_reservation=True, edited=True, launched=False, report_complete=False, counters_behind=False, worker_alive=False, evidence_corrupt=False, disk_error=False) == "EXECUTE_OWED_CHECKS"
    assert decide_resume(writer_liveness="defunct", has_reservation=True, edited=False, launched=False, report_complete=False, counters_behind=False, worker_alive=False, evidence_corrupt=False, disk_error=False) == "RESUME_OR_CANCEL_RESERVATION"
    assert decide_resume(writer_liveness="defunct", has_reservation=False, edited=False, launched=False, report_complete=False, counters_behind=False, worker_alive=False, evidence_corrupt=True, disk_error=False) == "BLOCKED_RECONCILE"

    # B05 + PRE-SEC-T34-02/03: atomic save, missing-file CAS, ancestor checks, bad mode, symlink, oversized, flock race
    with tempfile.TemporaryDirectory() as tmp:
        td = Path(tmp)
        td.chmod(0o700)
        # Missing file with expected_on_disk_generation MUST fail closed
        _expect_fail(save_ledger, td, led, expected_on_disk_generation=led["generation"])
        save_ledger(td, led)
        loaded = load_ledger(td)
        assert loaded["seq"] == led["seq"] and loaded["generation"] == led["generation"]
        (td / rs.PROGRESS_FILE).write_text("CORRUPTED")
        save_ledger(td, loaded, expected_on_disk_generation=loaded["generation"])
        assert f"# POSTEP-PL · {led['task_id']}" in (td / rs.PROGRESS_FILE).read_text()
        assert (td / LEDGER_FILE).stat().st_mode & 0o777 == 0o600
        # Forked sequence & stale CAS & history rewrite rejected
        stale = copy.deepcopy(loaded)
        stale["generation"] -= 1
        _expect_fail(save_ledger, td, stale)
        rewritten = copy.deepcopy(loaded)
        rewritten["events"][0]["detail"]["risk"] = "LOW"
        _expect_fail(save_ledger, td, rewritten, expected_on_disk_generation=loaded["generation"])
        # Real two-process flock contention
        td_fd = os.open(td, os.O_RDONLY | os.O_DIRECTORY | os.O_NOFOLLOW)
        lock_fd = os.open(rs.LOCK_FILE, os.O_CREAT | os.O_RDWR | os.O_NOFOLLOW, mode=0o600, dir_fd=td_fd)
        try:
            fcntl.flock(lock_fd, fcntl.LOCK_EX | fcntl.LOCK_NB)
            probe = sp.run(
                [sys.executable, "-IB", "-c", f"import sys; sys.path.insert(0, {str(Path(__file__).resolve().parent)!r}); import task_ops; from pathlib import Path; task_ops.save_ledger(Path({str(td)!r}), task_ops.load_ledger(Path({str(td)!r})))"],
                capture_output=True, text=True, timeout=10,
            )
            assert probe.returncode != 0 and "competing writer" in probe.stderr
        finally:
            fcntl.flock(lock_fd, fcntl.LOCK_UN)
            os.close(lock_fd)
            os.close(td_fd)
        # Wrong dir mode (0755) rejected
        td.chmod(0o755)
        _expect_fail(load_ledger, td)
        td.chmod(0o700)

    # World-writable non-sticky ancestor rejected
    with tempfile.TemporaryDirectory() as tmp:
        ww = Path(tmp) / "ww"
        ww.mkdir(mode=0o777)
        ww.chmod(0o777)
        sub = ww / "task"
        sub.mkdir(mode=0o700)
        _expect_fail(load_ledger, sub)

    # G01 + B09 + PRE-SEC-T34-01: Run-9 style legacy T2 import preserves 9 FULL, 1501.4s test, 2754.545s active, released writer & handoff
    legacy_r9 = {
        "schema_version": 1,
        "task_id": "rd-t3-sim",
        "highest_risk": "HIGH",
        "generation": 9,
        "base_commit": "a" * 64,
        "base_tree": "b" * 64,
        "policy_id": "c" * 64,
        "writer": {"client": "codex", "id": "codex-1", "active": False},
        "pending_handoff": {"expected_generation": 9, "from_client": "codex", "to_client": "antigravity"},
        "counters": {"local_runs_started": 0, "elapsed_minutes": 0, "attempt_streaks": {"old-bug": 2}},
        "refs": {"refs/revolution-drive/reviews/rd-t3-sim/security/full": "d" * 64},
    }
    up_def = upgrade_from_t2_state(legacy_r9, bootstrap_local_starts=9, bootstrap_full_starts=9,
                                   bootstrap_active_seconds=2754.545, bootstrap_test_seconds=1501.4)
    assert up_def["size"] == "SMALL"
    assert _active_ms(up_def, now=up_def["clock"]["monotonic"] + 12.125) == 2766670
    up = upgrade_from_t2_state(
        legacy_r9, size="LARGE", bootstrap_local_starts=9, bootstrap_full_starts=9,
        bootstrap_active_seconds=2754.545, bootstrap_test_seconds=1501.4,
        held_uncertainty_seconds=8.4,
        protected_reserve={"active_minutes": 15, "local_test_minutes": 12, "local_starts": 2, "full_starts": 2},
    )
    assert up["writer"]["active"] is False
    assert up["pending_handoff"]["to_client"] == "antigravity"
    assert up["usage"]["local_starts"] == 9 and up["usage"]["full_starts"] == 9
    assert up["usage"]["active_seconds"] == 2754.545 and up["usage"]["local_test_seconds"] == 1501.4
    assert up["generation"] == 10  # legacy 9 + upgrade event
    assert up["causes"]["old-bug"]["attempts"] == 2
    assert up["publication_authority"] is False
    assert up["legacy_refs"]["refs"] == legacy_r9["refs"]
    # Contradictory imports rejected: full > local, test > active, bool, Inf
    _expect_fail(upgrade_from_t2_state, legacy_r9, size="LARGE", bootstrap_local_starts=5, bootstrap_full_starts=9, bootstrap_active_seconds=2000, bootstrap_test_seconds=1500)
    _expect_fail(upgrade_from_t2_state, legacy_r9, size="LARGE", bootstrap_local_starts=9, bootstrap_full_starts=9, bootstrap_active_seconds=100, bootstrap_test_seconds=1500)
    _expect_fail(upgrade_from_t2_state, legacy_r9, size="LARGE", bootstrap_local_starts=9, bootstrap_full_starts=True, bootstrap_active_seconds=2000, bootstrap_test_seconds=1500)
    _expect_fail(upgrade_from_t2_state, legacy_r9, size="LARGE", bootstrap_local_starts=9, bootstrap_full_starts=9, bootstrap_active_seconds=float("inf"), bootstrap_test_seconds=1500)

    # G02: 9/12 FULL with 2 reserved allows 1 discretionary FULL (10/12), blocks 2nd ordinary edit before index change
    claim_writer(up, client="antigravity", writer_id="ag-1", event_id="ag-claim", expected_generation=up["generation"])
    b9 = evaluate_budget(up)
    assert "full_starts:warn_75" in b9["warnings"] and b9["usable"]["full_starts"] == 1
    reserve_validation(up, reservation_id="disc-1", event_id="ev-disc-1", expected_generation=up["generation"],
                       level="FULL", active_seconds=180, test_seconds=150, purpose="discretionary")
    _expect_fail(reserve_validation, up, reservation_id="disc-2", event_id="ev-disc-2", expected_generation=up["generation"],
                 level="FULL", active_seconds=180, test_seconds=150, purpose="discretionary")
    # Protected final and post-publication slots remain usable for their declared purposes
    reserve_validation(up, reservation_id="fin-1", event_id="ev-fin-1", expected_generation=up["generation"],
                       level="FULL", active_seconds=180, test_seconds=150, purpose="final_candidate")
    reserve_validation(up, reservation_id="pp-1", event_id="ev-pp-1", expected_generation=up["generation"],
                       level="FULL", active_seconds=180, test_seconds=150, purpose="post_publication")
    assert _protection(up)["full_starts"] == 0
    _expect_fail(reserve_validation, up, reservation_id="fin-dup", event_id="dup-gate",
                 expected_generation=up["generation"], level="FULL", active_seconds=1,
                 test_seconds=1, purpose="final_candidate")
    clocked = copy.deepcopy(up)
    clocked["clock"] = dict(boot_id="sample", monotonic=10, active_ms=2754545, excluded_ms=0)
    assert _active_ms(clocked, now=22.125, boot="sample") == 2766670
    clocked["usage"]["owner_pause_seconds"] = 5
    clocked["usage"]["passive_ci_seconds"] = 1
    assert _active_ms(clocked, now=22.125, boot="sample") == 2760670
    _expect_fail(_active_ms, clocked, now=21, boot="other")
    _expect_fail(_active_ms, clocked, now=9, boot="sample")
    # G03: Owner pause excludes waiting time from active_seconds
    active_before = up["usage"]["active_seconds"]
    req_out = request_extension(
        up, request_id="ext-1", event_id="ev-ext-1", expected_generation=up["generation"],
        completed_ids=["T3.4"], remaining_ids=["T3.3", "T3.1"],
        minimum_deltas={"full_starts": 4}, reason="1 FULL per coherent unit", state_dir="/private/rd-t3-sim",
    )
    assert "Wstrzymuję nowe zmiany przed naruszeniem rezerwy." in format_polish_extension_question(up, req_out["request"])
    assert up["paused"] is True
    # G04: Insufficient grant keeps pause; duplicate/stale/extra-key/cross-task rejected; valid grant unlocks without changing SIZE_LIMITS
    _expect_fail(apply_owner_grant, up, event_id="g-bad-extra", expected_generation=up["generation"], grant={
        "grant_id": "g-x", "task_id": up["task_id"], "request_id": "ext-1", "issued_at_generation": up["generation"],
        "deltas": {"full_starts": 4}, "decision": "GRANTED", "approved_by": "owner", "reason": "ok",
        "at": rs.utc_now(), "publication_authority": True,
    })
    _expect_fail(apply_owner_grant, up, event_id="g-cross", expected_generation=up["generation"], grant={
        "grant_id": "g-cross", "task_id": "other-task", "request_id": "ext-1", "issued_at_generation": up["generation"],
        "deltas": {"full_starts": 4}, "decision": "GRANTED", "approved_by": "owner", "reason": "ok", "at": rs.utc_now(),
    })
    apply_owner_grant(up, event_id="g-insuff", expected_generation=up["generation"], grant={
        "grant_id": "g-1", "task_id": up["task_id"], "request_id": "ext-1", "issued_at_generation": up["generation"],
        "deltas": {"full_starts": 1}, "decision": "CUSTOM", "approved_by": "owner", "reason": "partial", "at": rs.utc_now(),
    })
    assert up["paused"] is True and effective_limits(up)["full_starts"] == 13 and up["limits"]["full_starts"] == 12
    assert up["causes"]["old-bug"]["attempts"] == 2  # grant never clears causes
    _expect_fail(apply_owner_grant, up, event_id="g-dup", expected_generation=up["generation"], grant={
        "grant_id": "g-1", "task_id": up["task_id"], "request_id": "ext-1", "issued_at_generation": up["generation"],
        "deltas": {"full_starts": 4}, "decision": "GRANTED", "approved_by": "owner", "reason": "dup", "at": rs.utc_now(),
    })
    apply_owner_grant(up, event_id="g-ok", expected_generation=up["generation"], grant={
        "grant_id": "g-2", "task_id": up["task_id"], "request_id": "ext-1", "issued_at_generation": up["generation"],
        "deltas": {"full_starts": 4}, "decision": "GRANTED", "approved_by": "owner", "reason": "approved", "at": rs.utc_now(),
    })
    assert up["paused"] is False and effective_limits(up)["full_starts"] == 17 and up["limits"]["full_starts"] == 12
    assert up["usage"]["active_seconds"] == active_before  # wait time did not charge active_seconds
    # Manual pause/unpause excludes wait time
    begin_owner_pause(up, event_id="p-b1", expected_generation=up["generation"], reason="waiting", monotonic_s=100)
    pause_args = dict(event_id="p-e1", expected_generation=up["generation"], duration_seconds=120.5)
    before = copy.deepcopy(up)
    for now in (99, 220.499, 220.501):
        _expect_fail(end_owner_pause, up, monotonic_s=now, **pause_args)
    assert up == before
    for boot in ("different", None):
        lost = copy.deepcopy(up)
        lost["active_pause_boot_id"] = boot
        _expect_fail(end_owner_pause, lost, monotonic_s=220.5, **pause_args)
        _expect_fail(_validate_ledger, lost)
    end_owner_pause(up, monotonic_s=220.5, **pause_args)
    drift = copy.deepcopy(up)
    drift["pauses"][-1]["end_ms"] += 1
    drift["events"][-1]["detail"]["end_ms"] += 1
    _expect_fail(_validate_ledger, drift)
    assert len(up["pauses"]) == 2 and up["pauses"][1]["duration_seconds"] == 120.5
    assert up["usage"]["owner_pause_seconds"] == _add_s(up["pauses"][0]["duration_seconds"], 120.5)
    assert up["usage"]["active_seconds"] == active_before

    # Historical mismatch: a valid FULL-only decision did not cover the
    # incorrectly recorded time recommendation. Replay against immutable events.
    legacy = new_ledger(binding=True, task_id="migration", size="LARGE", risk="HIGH", base_commit="a"*64,
                        base_tree="b"*64, client="codex", writer_id="writer")
    request_extension(legacy, request_id="first", event_id="ask", expected_generation=1,
                      completed_ids=["baseline"], remaining_ids=["repair"],
                      minimum_deltas={"full_starts": 6, "local_test_seconds": 300}, reason="recommendation")
    first = dict(task_id="migration", request_id="first", grant_id="old", issued_at_generation=2,
                 deltas={"full_starts": 6}, at=rs.utc_now(), decision="CUSTOM", approved_by="owner", reason="starts")
    apply_owner_grant(legacy, grant=first, event_id="paid", expected_generation=2)
    assert legacy["paused"]
    # Model a legacy unpause without mutating its recorded request.
    legacy["paused"] = False
    _expect_fail(_validate_ledger, legacy)
    reserve_validation(legacy, reservation_id="fin", event_id="reserve", expected_generation=3,
                       level="FULL", active_seconds=200, test_seconds=150, purpose="final_candidate", cause_id="fin")
    _final_fixture(legacy, "fin", outcome="COVERAGE_GAP", active=150, tests=140)
    begin_owner_pause(legacy, event_id="manual", expected_generation=legacy["generation"],
                      reason="second", monotonic_s=100)
    decision = dict(first, grant_id="new", request_id="second", issued_at_generation=legacy["generation"],
                    deltas={"full_starts": 2, "local_starts": 2})
    proof = dict(schema=1, writer="writer", ledger_sha256="e"*64, review_sha256="f"*64, review_generation=3,
                 prior_limits={k: effective_limits(legacy)[k] for k in GRANT_DELTA_KEYS},
                 prior_request="first", corrected_minimum={"full_starts": 4, "local_test_seconds": 0},
                 prior_grant="old", sources={}, grant=decision, minimum=decision["deltas"],
                 pause_seconds=5, anchor_monotonic=105, charges={"active_seconds": 20}, consumed_final="fin",
                 protected_reserve=dict(legacy["protected_reserve"]))
    migrated = _reconciled_copy(legacy, proof, "1"*64)
    opened = new_ledger(binding=True, task_id="time", size="SMALL", risk="HIGH", client="codex", writer_id="first",
                        base_commit="a"*64, base_tree="b"*64, start_clock=True, protected_reserve=proof["protected_reserve"])
    for snapshot in (opened, up_def, migrated):
        _validate_ledger(snapshot)
        for key in ("clock", "protected_reserve"):
            lost = copy.deepcopy(snapshot)
            del lost[key]
            _expect_fail(_validate_ledger, lost)
            altered = copy.deepcopy(snapshot)
            altered[key]["monotonic" if key == "clock" else "active_seconds"] += 1
            _expect_fail(_validate_ledger, altered)
    history = copy.deepcopy(opened)
    history["events"][0]["detail"].pop("clock")
    history["clock"]["monotonic"] -= 10
    _account_time(history)
    _validate_ledger(history)
    assert history["events"][-1]["op"] == "account_time"
    history.pop("clock")
    _expect_fail(_validate_ledger, history)
    assert migrated["events"][:len(legacy["events"])] == legacy["events"] and migrated["grants"] == [first, decision]
    assert migrated["usage"]["active_seconds"] == 170 and migrated["usage"]["owner_pause_seconds"] == 5
    assert effective_limits(migrated)["local_test_seconds"] == 3600 and not migrated["paused"]
    _expect_fail(_reconciled_copy, migrated, proof, "1"*64)
    tampered = copy.deepcopy(migrated)
    tampered["usage"]["active_seconds"] -= 1
    _expect_fail(_validate_ledger, tampered)
    with tempfile.TemporaryDirectory() as private:
        path = Path(private)
        save_ledger(path, tmp_edit)
        (path / rs.PROGRESS_FILE).write_text("stale")
        restore_progress(path, tmp_edit["writer"]["id"])
        assert (path / rs.PROGRESS_FILE).read_text() == render_progress_md(tmp_edit)
        assert load_ledger(path) == tmp_edit
    for wrong in (dict(proof, prior_grant="foreign"), dict(proof, prior_limits={}),
                  dict(proof, minimum={"local_starts": 3}), dict(proof, charges={"active_seconds": -1})):
        _expect_fail(_reconciled_copy, legacy, wrong, "1"*64)
    assert legacy["paused"] and legacy["grants"] == [first]

    # G06 + B08: preserve the count across grants and verified resolution.
    assert not record_cause_attempt(led, cause_id="cause-x", event_id="cx-1", expected_generation=led["generation"], resolved=False)["stop_required"]
    assert not record_cause_attempt(led, cause_id="cause-x", event_id="cx-2", expected_generation=led["generation"], resolved=False)["stop_required"]
    c3 = record_cause_attempt(led, cause_id="cause-x", event_id="cx-3", expected_generation=led["generation"], resolved=False)
    assert c3["attempts"] == 3 and not c3["stop_required"]
    _validate_ledger(led)
    dropped = copy.deepcopy(led)
    dropped["causes"] = {}
    _expect_fail(_validate_ledger, dropped)
    _expect_fail(record_cause_attempt, led, cause_id="cause-x", event_id="cx-no-proof",
                 expected_generation=led["generation"], resolved=True)
    reserve_validation(led, reservation_id="owed-proof", event_id="ev-proof", level="FULL", active_seconds=1,
                       test_seconds=1, purpose="owed_verification", cause_id="cause-x", expected_generation=led["generation"])
    start_launch(led, launch_id="proved", reservation_id="owed-proof", candidate_digest="e" * 64,
                 event_id="proof-start", expected_generation=led["generation"])
    complete_launch(led, launch_id="proved", event_id="proof-end", expected_generation=led["generation"],
                    outcome="PASS", active_seconds_spent=1, test_seconds_spent=1, report_sha256="b" * 64)
    c4 = record_cause_attempt(led, cause_id="cause-x", event_id="cx-4", expected_generation=led["generation"],
                              resolved=True, proof_launch="proved", note="reproduced case now passes")
    assert c4["attempts"] == 3 and c4["stop_required"] is False

    # B04. Exercise both orders, including replay against old launch-pid-X.
    for order in (("x", "pid-x"), ("pid-x", "x")):
        for legacy in (False, True):
            history = new_ledger(binding=True, task_id="names", size="SMALL", risk="HIGH", client="codex",
                                 writer_id="writer", base_commit="a"*64, base_tree="b"*64)
            for i, name in enumerate(order):
                def worker_step(kind, fn, **kw):
                    eid = _worker_event(history, kind, name)
                    if legacy and not i and kind == "launch_pid":
                        eid = "launch-pid-" + name
                    fn(history, launch_id=name, event_id=eid, expected_generation=history["generation"], **kw)
                    assert _worker_event(history, kind, name) == eid
                reserve_validation(history, reservation_id=name, event_id="fund-" + name,
                                   expected_generation=history["generation"], level="QUICK",
                                   active_seconds=5, test_seconds=5)
                worker_step("launch", start_launch, reservation_id=name, candidate_digest="a"*64)
                worker_step("launch_pid", record_launch_pid, worker_pid=5, worker_starttime=2, worker_boot_id="boot")
                worker_step("complete", complete_launch, outcome="BLOCKED", active_seconds_spent=1,
                            test_seconds_spent=1)
            _validate_ledger(history)
            assert history["usage"]["local_starts"] == 2 and len(history["launches"]) == 2

    # G05 + PRE-SEC-T34-05: Real supervised launch, secret scrubbing, immutable 0600 receipt, idempotent reconcile
    with tempfile.TemporaryDirectory() as tmp:
        td = Path(tmp) / "task"
        td.mkdir(mode=0o700)
        cwd_dir = Path(tmp) / "work"
        cwd_dir.mkdir(mode=0o700)
        l_sup = new_ledger(binding=True, task_id="rd-sup", size="SMALL", risk="HIGH",
                           base_commit="a" * 64, base_tree="b" * 64, client="antigravity", writer_id="w-sup")
        reserve_validation(l_sup, reservation_id="rs-1", event_id="ev-rs-1", expected_generation=l_sup["generation"],
                           level="QUICK", active_seconds=30, test_seconds=30)
        save_ledger(td, l_sup)
        # Keep child/timeout coverage on the real typed invocation without nesting a suite.
        import test_plan
        (cwd_dir / "scripts").mkdir()
        worker = cwd_dir / "scripts/test_plan.py"
        worker.write_text("import os, time\nassert 'API_SECRET_TOKEN' not in os.environ\n"
                          "if os.environ['RD_REPORT'].endswith('slow.json'): time.sleep(5)\nprint('ok')\n")
        def typed(level, output):
            plan = dict(task_id="rd-sup", chosen_level=level, blocked=False)
            plan["plan_id"] = rs.sha256_bytes(test_plan._canonical_bytes(plan))
            src = td / (level + ".json")
            src.write_bytes(rs.canonical_json_bytes(plan))
            src.chmod(0o600)
            return [sys.executable, "-IB", "scripts/test_plan.py", "execute", "--plan", str(src), "--repo",
                    str(cwd_dir), "--allow-isolated-fixture", "--receipt-out", str(output)]

        def refuse_mismatches(rid, level, output):
            before = load_ledger(td)
            full_cmd = ["bash", "scripts/test-regression.sh"]
            wrong = typed("TARGETED" if level == "QUICK" else "QUICK", output)
            common = dict(launch_id="refused", reservation_id=rid, candidate_digest="1"*64, cwd=cwd_dir)
            for cmd, dest in ((full_cmd, None), (full_cmd, output), (wrong, output),
                              ([sys.executable, "-IB", "-c", "pass"], output)):
                _expect_fail(run_supervised_launch, td, **common, argv=cmd, report_path=dest)
            for flags in ([], ["--report-path", str(output)]):
                proc = sp.run([sys.executable, "-IB", str(Path(__file__).resolve()), "run",
                              "--task-dir", str(td), "--launch-id", "refused", "--reservation-id", rid,
                              "--candidate-digest", "1"*64, "--cwd", str(cwd_dir), *flags, "--", *full_cmd],
                              capture_output=True, timeout=15)
                assert proc.returncode != 0
            assert load_ledger(td) == before and not output.exists()
            assert not list((td / RUNS_DIR).glob("refused.*"))

        # Diagnostics cannot pre-empt future or booked cycle files. Old
        # artifacts (including dangling symlinks) stop admission before debit.
        evdir = td / rs.EVIDENCE_DIR
        evdir.mkdir(mode=0o700, exist_ok=True)
        foreign = evdir / "future-report.json"
        def refuse_report(path):
            original = load_ledger(td)
            _expect_fail(run_supervised_launch, td, launch_id="diag", reservation_id="rs-1",
                         candidate_digest="1"*64, argv=typed("QUICK", path), cwd=cwd_dir, report_path=path)
            assert load_ledger(td) == original and not os.path.lexists(path)
            assert not list((td / RUNS_DIR).glob("diag.*"))

        for suffix in _CYCLE_OUTPUTS:
            refuse_report(evdir / ("future" + suffix))
        original = load_ledger(td)
        booked = copy.deepcopy(original)
        reserve_validation(booked, reservation_id="future", event_id="reserve-future", cause_id="fixture",
                           level="FULL", active_seconds=60, test_seconds=40, expected_generation=booked["generation"])
        foreign.symlink_to("absent")
        _expect_fail(save_ledger, td, booked, expected_on_disk_generation=original["generation"])
        assert load_ledger(td) == original and foreign.is_symlink()
        foreign.unlink()
        save_ledger(td, booked, expected_on_disk_generation=original["generation"])
        refuse_report(foreign)
        foreign.write_bytes(b"earlier evidence")
        proposed = copy.deepcopy(booked)
        record_write_intent(proposed, intent_id="future", reservation_id="future", event_id="intent-future",
                            expected_generation=proposed["generation"], paths=["README.md"], backup_sha256="b"*64)
        _expect_fail(save_ledger, td, proposed, expected_on_disk_generation=booked["generation"])
        assert load_ledger(td) == booked and foreign.read_bytes() == b"earlier evidence"
        gen = booked["generation"]
        cancel_reservation(booked, reservation_id="future", event_id="cancel-future", expected_generation=gen,
                           reason="fixture ended before intent")
        save_ledger(td, booked, expected_on_disk_generation=gen)
        normal = td / "normal.json"
        refuse_mismatches("rs-1", "QUICK", normal)
        held = load_ledger(td)
        gen = held["generation"]
        begin_owner_pause(held, event_id="hold", expected_generation=gen, reason="independent owner hold")
        save_ledger(td, held, expected_on_disk_generation=gen)
        _expect_fail(run_supervised_launch, td, launch_id="ln-1", reservation_id="rs-1", candidate_digest="1"*64,
                     argv=typed("QUICK", normal), cwd=cwd_dir, report_path=normal)
        assert load_ledger(td) == held and not normal.exists()
        gen = held["generation"]
        end_owner_pause(held, event_id="release", expected_generation=gen)
        save_ledger(td, held, expected_on_disk_generation=gen)
        _expect_fail(run_supervised_launch, td, launch_id="bad-env", reservation_id="rs-1", candidate_digest="1"*64,
                     argv=typed("QUICK", normal), cwd=cwd_dir, report_path=normal, extra_env={"API_SECRET_TOKEN": "nope"})
        stale = td / "old.json"
        stale.write_bytes(b"{}")
        _expect_fail(run_supervised_launch, td, launch_id="stale", reservation_id="rs-1", candidate_digest="1"*64,
                     argv=typed("QUICK", stale), cwd=cwd_dir, report_path=stale)
        assert not load_ledger(td)["launches"]
        old_sec = os.environ.get("API_SECRET_TOKEN")
        os.environ["API_SECRET_TOKEN"] = "parent-secret-must-be-scrubbed"
        try:
            rec = run_supervised_launch(
                td, launch_id="ln-1", reservation_id="rs-1", candidate_digest="1" * 64,
                argv=typed("QUICK", normal), report_path=normal,
                cwd=cwd_dir, timeout_s=10.0,
            )
        finally:
            if old_sec is None:
                os.environ.pop("API_SECRET_TOKEN", None)
            else:
                os.environ["API_SECRET_TOKEN"] = old_sec
        assert rec["returncode"] == 0 and (td / RUNS_DIR / "ln-1.out").read_text().strip() == "ok"
        assert rec["outcome"] == "BLOCKED" and rec["report_sha256"] is None
        assert load_ledger(td)["launches"]["ln-1"]["report_sha256"] is None
        assert rec["execution"]["argv"][0] == sys.executable and rec["execution"]["supervisor"]["pid"] == os.getpid()
        rc_path = td / RUNS_DIR / "ln-1.receipt.json"
        assert (rc_path.stat().st_mode & 0o777) == 0o600
        # Reattach/reconcile on completed launch does NOT debit a new start
        r_again = reconcile_launch(td, "ln-1")
        assert r_again["action"] == "already_reconciled" and r_again["new_start_debited"] is False
        assert load_ledger(td)["usage"]["local_starts"] == 1
        # Timed-out launch records INTERRUPTED and retains start debit
        l_to = load_ledger(td)
        reserve_validation(l_to, reservation_id="rs-2", event_id="ev-rs-2", expected_generation=l_to["generation"],
                           level="TARGETED", active_seconds=30, test_seconds=30)
        save_ledger(td, l_to, expected_on_disk_generation=l_to["generation"] - 1)
        slow = td / "slow.json"
        refuse_mismatches("rs-2", "TARGETED", slow)
        rec_to = run_supervised_launch(
            td, launch_id="ln-to", reservation_id="rs-2", candidate_digest="2" * 64,
            argv=typed("TARGETED", slow), report_path=slow,
            cwd=cwd_dir, timeout_s=0.15,
        )
        assert rec_to["outcome"] == "INTERRUPTED" and rec_to["timed_out"] is True
        assert load_ledger(td)["usage"]["local_starts"] == 2

    # B06 + PRE-SEC-T34-06: Real Git synthetic repo partial-patch recovery (no remotes!)
    with tempfile.TemporaryDirectory() as tmp:
        root = Path(tmp) / "review"
        root.mkdir(mode=0o700)
        td = root / "revolution-drive-dev" / "tasks" / "rd-rec"
        repo = Path(tmp) / "repo"
        repo.mkdir(mode=0o755)
        env = _clean_git_env()
        sp.run(["git", "init", "-b", "main", str(repo)], env=env, check=True, capture_output=True)
        sp.run(["git", "-C", str(repo), "config", "user.email", "t@example.invalid"], env=env, check=True)
        sp.run(["git", "-C", str(repo), "config", "user.name", "Test"], env=env, check=True)
        a_old, b_old = b"alpha-old\n", b"beta-old\n"
        a_new, b_new = b"alpha-new\n", b"beta-new\n"
        (repo / "a.txt").write_bytes(a_old)
        (repo / "b.txt").write_bytes(b_old)
        sp.run(["git", "-C", str(repo), "add", "a.txt", "b.txt"], env=env, check=True)
        sp.run(["git", "-C", str(repo), "commit", "-m", "base"], env=env, check=True, capture_output=True)
        rs.cmd_init(rs.build_parser().parse_args([
            "init", "--state-root", str(root), "--repo", str(repo), "--task", "rd-rec",
            "--repository", "local/synthetic", "--client", "codex", "--writer", "wr-1",
            "--risk", "HIGH", "--risk-reason", "synthetic recovery", "--scope", "recovery", "--policy-id", "demo"]))
        idx0, _ = _git_index_map(repo)
        a_new_oid = sp.run(["git", "-C", str(repo), "hash-object", "--stdin"], input=a_new, env=env, capture_output=True, check=True).stdout.decode().strip()
        b_new_oid = sp.run(["git", "-C", str(repo), "hash-object", "--stdin"], input=b_new, env=env, capture_output=True, check=True).stdout.decode().strip()
        manifest = [
            {"path": "a.txt", "old": {"exists": True, "mode": "100644", "sha256": hashlib.sha256(a_old).hexdigest(), "index_oid": idx0["a.txt"][1]},
             "new": {"exists": True, "mode": "100644", "sha256": hashlib.sha256(a_new).hexdigest(), "index_oid": a_new_oid}},
            {"path": "b.txt", "old": {"exists": True, "mode": "100644", "sha256": hashlib.sha256(b_old).hexdigest(), "index_oid": idx0["b.txt"][1]},
             "new": {"exists": True, "mode": "100644", "sha256": hashlib.sha256(b_new).hexdigest(), "index_oid": b_new_oid}},
        ]
        sub_dir = repo / "sub"
        sub_dir.mkdir(mode=0o755)
        c_old, c_new = b"gamma-old", b"gamma-new"
        (sub_dir / "c.txt").write_bytes(c_old)
        (repo / "remove").write_bytes(b"obsolete")
        (repo / "space path").write_bytes(b"kept")
        sp.run(["git", "-C", str(repo), "add", "sub/c.txt", "remove", "space path"], env=env, check=True)
        idx_sub = _git_index_map(repo)[0]
        fmt = rs.git_line(repo, "rev-parse", "--show-object-format")

        def fixture(data):
            return dict(exists=data is not None, mode="100644" if data is not None else None,
                        sha256=rs.sha256_bytes(data) if data is not None else None,
                        index_oid=rs._blob_oid_bytes(data, fmt) if data is not None else None)

        manifest += [dict(path="sub/c.txt", old=fixture(c_old), new=fixture(c_new)),
                     dict(path="remove", old=fixture(b"obsolete"), new=fixture(None)),
                     dict(path="new", old=fixture(None), new=fixture(b"added"))]
        paths = sorted(m["path"] for m in manifest)
        import test_cycle
        backup = td / "evidence" / "rp-1-before.json"
        l_rec = new_ledger(binding=True, task_id="rd-rec", size="SMALL", risk="HIGH", client="codex", writer_id="wr-1",
                           base_commit=rs.git_line(repo, "rev-parse", "HEAD"), base_tree=rs.git_line(repo, "rev-parse", "HEAD^{tree}"))
        reserve_validation(l_rec, reservation_id="rp-1", event_id="ev-rp-1", expected_generation=l_rec["generation"],
                           level="FULL", active_seconds=30, test_seconds=30, cause_id="B06")
        save_ledger(td, l_rec, repo_root=repo)
        with rs._temp_cwd(repo):
            args = (td, "wr-1", "rp-1", paths, load_ledger(td)["generation"])
            wrong = copy.deepcopy(manifest)
            wrong[0]["old"]["sha256"] = "0"*64
            for invalid in (wrong, [], manifest + manifest[:1]):
                _expect_fail(test_cycle.announce, *args, manifest=invalid)
                assert not backup.exists()
            test_cycle.announce(*args, manifest=manifest)
            assert test_cycle.resume_state(td, "wr-1", "") == "AWAIT_EDIT"
        bsha = rs.sha256_bytes(backup.read_bytes())
        original = rs.strict_json_loads(backup.read_bytes())
        assert original["manifest"] == manifest
        del original["manifest"]
        _expect_fail(test_cycle._bound_files, repo, original, "old")
        payload = {"a.txt": a_new, "b.txt": b_new, "sub/c.txt": c_new, "new": b"added"}

        def recover(files=payload, apply=True):
            return execute_partial_patch_recovery(td, repo, manifest, payloads=files, backup_path=backup,
                expected_backup_sha256=bsha, reservation_id="rp-1", event_id="ev-rec-1",
                expected_generation=load_ledger(td)["generation"], apply_changes=apply)

        (repo / "a.txt").write_bytes(a_new)
        sp.run(["git", "-C", str(repo), "add", "a.txt"], env=env, check=True)
        (repo / "b.txt").write_bytes(b_new)

        def unchanged():
            return [(td / LEDGER_FILE).read_bytes(), (repo / ".git/index").read_bytes(),
                    (repo / "a.txt").read_bytes(), (repo / "b.txt").read_bytes(),
                    (sub_dir / "c.txt").read_bytes(), (repo / "remove").read_bytes(), (repo / "new").exists()]

        def refuse():
            before = unchanged()
            for apply in (False, True):
                _expect_fail(recover, apply=apply)
                assert unchanged() == before

        rs.git_bytes(repo, "branch", "different", "HEAD")
        rs.git_bytes(repo, "symbolic-ref", "HEAD", "refs/heads/different")
        refuse()
        rs.git_bytes(repo, "symbolic-ref", "HEAD", "refs/heads/main")
        paired = td / rs.STATE_FILE
        raw = paired.read_bytes()
        for field in ("git_dir", "git_common_dir"):
            wrong = rs.strict_json_loads(raw)
            wrong[field] = str(root)
            paired.write_bytes(rs.canonical_json_bytes(wrong))
            refuse()
        paired.write_bytes(raw)
        saved_review = td / "saved-review"
        paired.rename(saved_review)
        refuse()
        saved_review.rename(paired)
        assert recover(apply=False)["action"] == "complete_owned_fragments"
        sp.run(["git", "-C", str(repo), "update-index", "--chmod=+x", "a.txt"], env=env, check=True)
        assert recover()["action"] == "conflict_stop"
        sp.run(["git", "-C", str(repo), "update-index", "--chmod=-x", "a.txt"], env=env, check=True)
        _expect_fail(recover, dict(payload, **{"sub/c.txt": b"wrong"}))
        assert not (repo / "new").exists() and (repo / "remove").read_bytes() == b"obsolete"
        (sub_dir / "c.txt").chmod(0o600)
        res_comp = recover()
        assert stat.S_IMODE((sub_dir / "c.txt").stat().st_mode) == 0o600
        assert res_comp["action"] == "completed_owned_fragments" and res_comp["paths"] == ["b.txt", "new", "remove", "sub/c.txt"]
        assert (sub_dir / "c.txt").read_bytes() == c_new and (repo / "new").read_bytes() == b"added"
        assert not (repo / "remove").exists() and _git_index_map(repo)[0]["b.txt"][1] == b_new_oid
        saved = rs.strict_json_loads((td / "recovery-ev-rec-1.json").read_bytes())["observed"]["b.txt"]
        assert bytes.fromhex(saved["data_hex"]) == b_new and bytes.fromhex(saved["index_hex"]) == b_old
        assert recover()["paths"] == []
        assert (repo / "space path").read_bytes() == b"kept"
        with rs._temp_cwd(repo):
            assert test_cycle.resume_state(td, "wr-1", "") == "FREEZE_AND_EXECUTE"
            for data, mode in ((b"third version", 0o644), (b_new, 0o755)):
                (repo / "b.txt").write_bytes(data)
                (repo / "b.txt").chmod(mode)
                rs.git_bytes(repo, "add", "b.txt")
                prior = (td / LEDGER_FILE).read_bytes()
                _expect_fail(test_cycle.resume_state, td, "wr-1", "")
                _expect_fail(test_cycle.run_cycle, td, "wr-1", "rp-1")
                assert prior == (td / LEDGER_FILE).read_bytes() and (repo / "b.txt").read_bytes() == data
            (repo / "b.txt").chmod(0o644)
            (repo / "b.txt").write_bytes(b_new)
            rs.git_bytes(repo, "add", "b.txt")
            assert test_cycle.resume_state(td, "wr-1", "") == "FREEZE_AND_EXECUTE"
        user_edit = b"user-custom-edit"
        (repo / "b.txt").write_bytes(user_edit)
        res_stop = recover()
        assert res_stop["action"] == "conflict_stop" and res_stop["paths"] == ["b.txt"]
        assert (repo / "b.txt").read_bytes() == user_edit
        sub_dir.chmod(0o777)
        try:
            _inspect_repo_file_nofollow(repo, "sub/c.txt", idx_sub)
        except LedgerError as exc:
            assert "sub" in str(exc)
        else:
            raise AssertionError("accepted world-writable non-sticky repo subdir")
        sub_dir.chmod(0o755)
        # Path traversal, control chars, quotes & symlink rejected (SEC-T34-01)
        _expect_fail(_validate_manifest_rel_path, "../escape")
        _expect_fail(_validate_manifest_rel_path, ".git/config")
        _expect_fail(_validate_manifest_rel_path, "a.txt\n100644 " + "0" * 40 + "\t.git/config")
        _expect_fail(_validate_manifest_rel_path, "a\tb.txt")
        _expect_fail(_validate_manifest_rel_path, '"quoted.txt')
        bad_mode_m = [{"path": "x.txt", "old": {"exists": True, "mode": "120000", "sha256": None, "index_oid": "0" * 40},
                       "new": {"exists": True, "mode": "100644", "sha256": "1" * 64, "index_oid": "1" * 40}}]
        assert decide_partial_patch_recovery(bad_mode_m, {"x.txt": bad_mode_m[0]["old"]}, exclusive_lock=True, has_verified_backup=True, has_reservation=True)["action"] == "conflict_stop"

    # SEC-T34-04: size and risk immutability on save_ledger
    with tempfile.TemporaryDirectory() as tmp:
        td = Path(tmp)
        td.chmod(0o700)
        l_imm = new_ledger(binding=True, task_id="rd-imm", size="SMALL", risk="HIGH",
                           base_commit="a" * 64, base_tree="b" * 64, client="antigravity", writer_id="wi-1")
        save_ledger(td, l_imm)
        bad_size = copy.deepcopy(l_imm)
        bad_size["size"] = "LARGE"
        bad_size["limits"] = copy.deepcopy(SIZE_LIMITS["LARGE"])
        _expect_fail(save_ledger, td, bad_size, expected_on_disk_generation=l_imm["generation"])
        bad_risk = copy.deepcopy(l_imm)
        bad_risk["risk"] = "LOW"
        _expect_fail(save_ledger, td, bad_risk, expected_on_disk_generation=l_imm["generation"])
        for changed in (bad_size, bad_risk):
            _expect_fail(effective_limits, changed)
            (td / LEDGER_FILE).write_bytes(rs.canonical_json_bytes(changed))
            _expect_fail(load_ledger, td)

    # B01/G02: the ordinary CLI must protect both validations even without a reserve file.
    with tempfile.TemporaryDirectory() as tmp:
        td = Path(tmp)
        args = [sys.executable, "-IB", str(Path(__file__).resolve()), "open", "--binding-limit", "--task-dir", tmp,
                "--task-id", "gates", "--client", "codex", "--writer", "owner",
                "--base-commit", "a"*64, "--base-tree", "b"*64]
        bad = td / "insufficient.json"
        for raw in ({}, dict(full_starts=1, local_starts=2, active_seconds=300, local_test_seconds=100),
                    dict(full_starts=2, local_starts=2, active_seconds=300),
                    dict(full_starts=2, local_starts=2, active_seconds=100, local_test_seconds=100)):
            bad.write_bytes(rs.canonical_json_bytes(raw))
            bad.chmod(0o600)
            assert sp.run(args + ["--reserve-json", str(bad)], capture_output=True, timeout=30).returncode
            assert not (td / LEDGER_FILE).exists()
        sp.run(args, check=True, capture_output=True, timeout=30)
        gates = load_ledger(td)
        assert _protection(gates) == dict(full_starts=2, local_starts=2, active_seconds=1290, local_test_seconds=780)
        for i in range(3):
            reserve_validation(gates, reservation_id=f"run-{i}", event_id=f"charge-{i}",
                               level="FULL", active_seconds=2, test_seconds=1, expected_generation=gates["generation"])
        _expect_fail(reserve_validation, gates, reservation_id="fourth", event_id="fourth",
                     level="FULL", active_seconds=2, test_seconds=1, expected_generation=gates["generation"])
        reserve_validation(gates, reservation_id="final", event_id="final", purpose="final_candidate",
                           level="FULL", active_seconds=390, test_seconds=390, expected_generation=gates["generation"])
        assert _protection(gates) == dict(full_starts=1, local_starts=1, active_seconds=900, local_test_seconds=390)
        _expect_fail(start_launch, gates, launch_id="final", reservation_id="final", event_id="early",
                     expected_generation=gates["generation"], candidate_digest="d"*64)
        cancel_reservation(gates, reservation_id="final", event_id="cancel", reason="unused",
                           expected_generation=gates["generation"])
        assert _protection(gates) == gates["protected_reserve"]
        gates["protected_reserve"] = gates["events"][0]["detail"]["protected_reserve"] = _zero_reserve()
        _expect_fail(_admission_history, gates)

    # SEC-T34-05 + CR-T34-01/03/04: INSUFFICIENT/REFUSED/PAUSE_ONLY/HANDOFF_NO_PUBLICATION,
    # unpause blocked during unresolved extension, Polish prompt completeness, cause history surviving grant
    l_g = new_ledger(binding=True, task_id="rd-gr", size="SMALL", risk="HIGH",
                     base_commit="a" * 64, base_tree="b" * 64, client="antigravity", writer_id="wg-1",
                     protected_reserve={"active_seconds": 60, "local_test_seconds": 30, "local_starts": 2, "full_starts": 2})
    for idx_c in range(3):
        record_cause_attempt(l_g, cause_id="stuck-cause", event_id=f"sc-{idx_c}", expected_generation=l_g["generation"],
                             resolved=False, alias="relabeled" if not idx_c else None)
    assert not l_g["causes"]["stuck-cause"]["stop_required"]
    req_g = request_extension(
        l_g, request_id="req-g1", event_id="ev-req-g1", expected_generation=l_g["generation"],
        completed_ids=["T3.4"], remaining_ids=["T3.3"], minimum_deltas={"full_starts": 2},
        reason="need more", state_dir="/private/rd-gr",
    )
    for tok in ("active=60.0s", "test=30.0s", "starts=2", "FULL=2", "bez publikacji"):
        assert tok in format_polish_extension_question(l_g, req_g["request"]), tok
    _expect_fail(end_owner_pause, l_g, event_id="ev-bad-unpause", expected_generation=l_g["generation"], duration_seconds=5.0)
    # owed_verification permitted while paused
    reserve_validation(l_g, reservation_id="owed-1", event_id="ev-owed-1", expected_generation=l_g["generation"],
                       level="QUICK", active_seconds=10, test_seconds=10, purpose="owed_verification")
    # INSUFFICIENT with positive delta rejected; zero-delta non-grant decisions keep pause & unchanged limits
    _expect_fail(apply_owner_grant, l_g, event_id="g-ins-pos", expected_generation=l_g["generation"], grant={
        "grant_id": "gi-pos", "task_id": "rd-gr", "request_id": "req-g1", "issued_at_generation": l_g["generation"],
        "deltas": {"full_starts": 1}, "decision": "INSUFFICIENT", "approved_by": "owner", "reason": "no", "at": rs.utc_now(),
    })
    for dec in ("INSUFFICIENT", "REFUSED", "PAUSE_ONLY", "HANDOFF_NO_PUBLICATION"):
        apply_owner_grant(l_g, event_id=f"g-{dec}", expected_generation=l_g["generation"], grant={
            "grant_id": f"gd-{dec}", "task_id": "rd-gr", "request_id": "req-g1", "issued_at_generation": l_g["generation"],
            "deltas": {}, "decision": dec, "approved_by": "owner", "reason": dec, "at": rs.utc_now(),
        })
        assert l_g["paused"] is True and effective_limits(l_g)["full_starts"] == 5
    # Stale issued_at_generation and mismatched request_id rejected
    _expect_fail(apply_owner_grant, l_g, event_id="g-stale-ig", expected_generation=l_g["generation"], grant={
        "grant_id": "g-sig", "task_id": "rd-gr", "request_id": "req-g1", "issued_at_generation": 1,
        "deltas": {"full_starts": 2}, "decision": "GRANTED", "approved_by": "owner", "reason": "stale", "at": rs.utc_now(),
    })
    _expect_fail(apply_owner_grant, l_g, event_id="g-bad-req", expected_generation=l_g["generation"], grant={
        "grant_id": "g-br", "task_id": "rd-gr", "request_id": "other-req", "issued_at_generation": l_g["generation"],
        "deltas": {"full_starts": 2}, "decision": "GRANTED", "approved_by": "owner", "reason": "bad", "at": rs.utc_now(),
    })
    # A grant preserves the same cause and its alias.
    apply_owner_grant(l_g, event_id="g-final-ok", expected_generation=l_g["generation"], grant={
        "grant_id": "g-fo", "task_id": "rd-gr", "request_id": "req-g1", "issued_at_generation": l_g["generation"],
        "deltas": {"full_starts": 2}, "decision": "GRANTED", "approved_by": "owner", "reason": "ok", "at": rs.utc_now(),
    })
    assert l_g["paused"] is False and l_g["causes"]["stuck-cause"]["attempts"] == 3 and not l_g["causes"]["stuck-cause"]["stop_required"]
    reserve_validation(l_g, reservation_id="renamed", event_id="next", expected_generation=l_g["generation"],
                       cause_id="relabeled", level="FULL", active_seconds=10, test_seconds=10)
    assert l_g["reservations"]["renamed"]["cause_id"] == "stuck-cause"
    reserve_validation(l_g, reservation_id="other", event_id="new", expected_generation=l_g["generation"],
                       cause_id="separate", level="FULL", active_seconds=10, test_seconds=10)
    for i in range(3):
        record_cause_attempt(l_g, cause_id="separate", event_id=f"other-{i}", expected_generation=l_g["generation"],
                             resolved=False)
    _expect_fail(record_write_intent, l_g, intent_id="owed-1", event_id="late", expected_generation=l_g["generation"],
                 reservation_id="owed-1", paths=["README.md"], backup_sha256="b"*64)
    record_write_intent(l_g, intent_id="other", event_id="late", expected_generation=l_g["generation"],
                        reservation_id="other", paths=["README.md"], backup_sha256="b"*64)
    reserve_validation(l_g, reservation_id="ho-1", event_id="ev-ho-1", expected_generation=l_g["generation"],
                       level="QUICK", active_seconds=10, test_seconds=10, purpose="handoff")

    # SEC-T34-03 + CR-T34-02: dead worker without receipt retains reserved duration; CLI resume detects unknown liveness & receipt
    with tempfile.TemporaryDirectory() as tmp:
        td = Path(tmp) / "task"
        td.mkdir(mode=0o700)
        l_d = new_ledger(binding=True, task_id="rd-dead", size="SMALL", risk="HIGH",
                         base_commit="a" * 64, base_tree="b" * 64, client="antigravity", writer_id="wd-1")
        reserve_validation(l_d, reservation_id="rd-r1", event_id="ev-rd-r1", expected_generation=l_d["generation"],
                           level="QUICK", active_seconds=45.0, test_seconds=20.0)
        start_launch(l_d, launch_id="ld-1", reservation_id="rd-r1", event_id="ev-ld-1",
                     expected_generation=l_d["generation"], candidate_digest="3" * 64,
                     worker_pid=999999, worker_starttime=1, worker_boot_id="00000000-0000-0000-0000-000000000000")
        save_ledger(td, l_d)
        r_dead = reconcile_launch(td, "ld-1")
        assert r_dead["action"] == "recorded_interrupted" and r_dead["active_seconds_retained"] == 45.0 and r_dead["test_seconds_retained"] == 20.0
        l_after = load_ledger(td)
        assert l_after["usage"]["active_seconds"] == 45.0 and l_after["usage"]["local_test_seconds"] == 20.0
        # Unknown liveness -> CLI resume returns BLOCKED_RECONCILE
        td2 = Path(tmp) / "task-unk"
        td2.mkdir(mode=0o700)
        l_u = new_ledger(binding=True, task_id="rd-unk", size="SMALL", risk="HIGH",
                         base_commit="a" * 64, base_tree="b" * 64, client="antigravity", writer_id="wu-1")
        reserve_validation(l_u, reservation_id="ru-1", event_id="ev-ru-1", expected_generation=l_u["generation"],
                           level="QUICK", active_seconds=30.0, test_seconds=15.0)
        start_launch(l_u, launch_id="lu-1", reservation_id="ru-1", event_id="ev-lu-1",
                     expected_generation=l_u["generation"], candidate_digest="4" * 64,
                     worker_pid=None, worker_starttime=None, worker_boot_id=None)
        save_ledger(td2, l_u)
        pr_unk = sp.run([sys.executable, "-IB", str(Path(__file__).resolve()), "resume", "--task-dir", str(td2)],
                        capture_output=True, text=True, check=True)
        assert json.loads(pr_unk.stdout)["action"] == "BLOCKED_RECONCILE"
        # Receipt present with former writer no longer active -> CLI resume returns RECONCILE_ONCE_NO_RERUN
        l_u_rel = load_ledger(td2)
        release_writer(l_u_rel, to_client="codex", event_id="ev-lu-rel", expected_generation=l_u_rel["generation"])
        save_ledger(td2, l_u_rel, expected_on_disk_generation=l_u_rel["generation"] - 1)
        runs_dir = td2 / RUNS_DIR
        runs_dir.mkdir(mode=0o700)
        rc_file = runs_dir / "lu-1.receipt.json"
        rc_file.write_bytes(rs.canonical_json_bytes({
            "schema_version": 1, "launch_id": "lu-1", "reservation_id": "ru-1",
            "candidate_digest": "4" * 64, "elapsed_seconds": 12.0, "outcome": "PASS",
        }))
        rc_file.chmod(0o600)
        pr_rec = sp.run([sys.executable, "-IB", str(Path(__file__).resolve()), "resume", "--task-dir", str(td2)],
                        capture_output=True, text=True, check=True)
        assert json.loads(pr_rec.stdout)["action"] == "RECONCILE_ONCE_NO_RERUN"
        assert reconcile_launch(td2, "lu-1")["action"] == "blocked_inconsistent_receipt"
        assert load_ledger(td2)["launches"]["lu-1"]["status"] == "running"

    # reserved test<=active invariant checked on load (CR-T34-03)
    bad_res_inv = copy.deepcopy(led)
    bad_res_inv["reserved"]["active_seconds"] = 5.0
    bad_res_inv["reserved"]["local_test_seconds"] = 10.0
    _expect_fail(_validate_ledger, bad_res_inv)

    # SEC-01/02/04 negative checks: tampered limits, bool/Inf, pub_authority, bad mode/symlink/oversized, duplicate conflicting event_id
    for mut in (
        lambda d: d["limits"].__setitem__("full_starts", 99),
        lambda d: d["usage"].__setitem__("active_seconds", float("inf")),
        lambda d: d["usage"].__setitem__("local_starts", True),
        lambda d: d.__setitem__("publication_authority", True),
    ):
        bad_copy = copy.deepcopy(led)
        mut(bad_copy)
        _expect_fail(_validate_ledger, bad_copy)

    for mode_kind in ("bad_mode", "symlink", "oversized"):
        with tempfile.TemporaryDirectory() as tmp:
            td = Path(tmp)
            td.chmod(0o700)
            target = td / LEDGER_FILE
            if mode_kind == "bad_mode":
                target.write_bytes(b'{"corrupt":true}')
                target.chmod(0o644)
                orig = target.read_bytes()
            elif mode_kind == "symlink":
                real = td / "other.json"
                real.write_bytes(b'{"other":true}')
                real.chmod(0o600)
                target.symlink_to(real)
                orig = None
            else:
                target.write_bytes(b"x" * (rs.MAX_JSON_BYTES + 16))
                target.chmod(0o600)
                orig = None
            _expect_fail(save_ledger, td, led)
            if mode_kind == "bad_mode":
                assert target.read_bytes() == orig
            elif mode_kind == "symlink":
                assert target.is_symlink()

    _expect_fail(start_launch, led, launch_id="l1", reservation_id="r1", event_id="ev-l1",
                 expected_generation=led["generation"], candidate_digest="9" * 64)
    _expect_fail(complete_launch, led, launch_id="l1", event_id="ev-c1", expected_generation=led["generation"],
                 outcome="PASS", active_seconds_spent=1.0, test_seconds_spent=1.0, report_sha256="e" * 64)


def _owner_transaction(args):
    """Commit first, reread the durable generation and only then return an offer or decision."""
    request = args.cmd == "request-extension"
    td = Path(args.task_dir)
    raw = _read_json_arg(args.input_json if request else args.grant_json)
    fd, lock = _open_checked_task_dir(td, write=True)
    try:
        def load():
            doc = rs.strict_json_loads(rs._read_private_file_dirfd(fd, LEDGER_FILE))
            _validate_ledger(doc)
            _matching_review(fd, doc)
            return doc

        doc = load()
        loaded = doc["generation"]
        if request:
            _require("proposal" in raw or any(e["event_id"] == args.event_id for e in doc["events"]),
                     "provide the complete owner proposal")
            request_extension(doc, request_id=args.request_id, event_id=args.event_id,
                              expected_generation=args.expected_generation,
                              completed_ids=raw["completed_ids"], remaining_ids=raw["remaining_ids"],
                              minimum_deltas=raw["minimum_deltas"], reason=raw["reason"],
                              state_dir=str(td), proposal=raw.get("proposal"), context=(td, fd))
            pending = doc["pending_extension_request"]
            _require(pending and pending["request_id"] == args.request_id and not pending["resolved"],
                     "request already resolved or superseded")
        else:
            if "choice" in raw and not any(e["event_id"] == args.event_id for e in doc["events"]):
                _offer_receipt(fd, doc)
                _fundable_units(doc, context=(td, fd))
            apply_owner_grant(doc, grant=raw, event_id=args.event_id, expected_generation=args.expected_generation)
        _save_ledger_locked(fd, doc, expected_on_disk_generation=loaded)
        saved = load()
        _require(saved == doc and rs._read_private_file_dirfd(fd, rs.PROGRESS_FILE)
                 == render_progress_md(saved).encode(), "incomplete owner checkpoint")
        if not request and "choice" in raw:
            name = "budget-decision-" + rs.sha256_bytes(args.event_id.encode()) + ".json"
            decision = rs.canonical_json_bytes(dict(event_id=args.event_id, grant=raw))
            if name not in os.listdir(fd):
                rs._atomic_write_dirfd(fd, name, decision, allow_replace=False)
            _require(rs._read_private_file_dirfd(fd, name) == decision, "conflicting decision evidence")
        result = dict(ok=True, command=args.cmd, generation=saved["generation"], budget=evaluate_budget(saved))
        pending = saved["pending_extension_request"]
        if pending and not pending["resolved"]:
            result["request"] = pending
            if "proposal" in pending:
                result.update(_offer_receipt(fd, saved, create=True))
            else:
                result["private_summary"] = format_polish_extension_question(saved, pending, state_dir=str(td))
        return result
    finally:
        os.close(lock)
        os.close(fd)


def _read_json_arg(path_str: str) -> dict:
    raw = rs.read_private_input(path_str)
    doc = rs.strict_json_loads(raw)
    _require(isinstance(doc, dict), "JSON input must be an object")
    return doc


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description="Shared durable task budget ledger and supervisor (T3.4).")
    sub = parser.add_subparsers(dest="cmd", required=True)
    sub.add_parser("self-test", help="Run deterministic B01-B09 and G01-G06 checks.")

    p_st = sub.add_parser("status", help="Show budget status for a task ledger.")
    p_st.add_argument("--task-dir", required=True)

    p_open = sub.add_parser("open", help="Initialize a new durable task ledger.")
    p_open.add_argument("--task-dir", required=True)
    p_open.add_argument("--task-id", required=True)
    p_open.add_argument("--size", choices=sorted(SIZE_LIMITS), default="SMALL")
    p_open.add_argument("--risk", choices=("LOW", "MEDIUM", "HIGH"), default="HIGH")
    p_open.add_argument("--base-commit", required=True)
    p_open.add_argument("--base-tree", required=True)
    p_open.add_argument("--client", choices=("codex", "antigravity"), required=True)
    p_open.add_argument("--writer", required=True)
    p_open.add_argument("--reserve-json")
    p_open.add_argument("--binding-limit", action="store_true", help="Enforce an explicit owner cap for this size.")

    intent = sub.add_parser("write-intent", help="Capture a private before-image and register an edit")
    intent.add_argument("--task-dir", required=True)
    intent.add_argument("--expected-generation", type=int, required=True)
    intent.add_argument("--reservation-id", required=True)
    intent.add_argument("--paths", nargs="+", required=True)
    intent.add_argument("--manifest-json")
    intent.add_argument("--writer", required=True)
    p_res = sub.add_parser("reserve", help="Reserve validation budget before an edit.")
    p_res.add_argument("--task-dir", required=True)
    p_res.add_argument("--reservation-id", required=True)
    p_res.add_argument("--event-id", required=True)
    p_res.add_argument("--expected-generation", type=int, required=True)
    p_res.add_argument("--level", choices=("QUICK", "TARGETED", "FULL"), required=True)
    p_res.add_argument("--active-seconds", type=float, required=True)
    p_res.add_argument("--test-seconds", type=float, required=True)
    p_res.add_argument("--purpose", choices=RESERVE_PURPOSES, default="discretionary")
    p_res.add_argument("--unit-id")
    p_res.add_argument("--cause-id", required=True)
    p_res.add_argument("--for-edit", help="Original frozen edit after an incomplete FULL")
    p_res.add_argument("--for-control", help="Previous reconciled incomplete post-publication control")

    for command in ("allocate", "transfer", "redistribute", "assign-grant", "assign-free"):
        child = sub.add_parser(command)
        child.add_argument("--task-dir", required=True)
        child.add_argument("--event-id", required=True)
        child.add_argument("--expected-generation", required=True, type=int)
        child.add_argument("--input-json", required=True)
    p_can = sub.add_parser("cancel-reservation", help="Cancel an unused reservation once.")
    p_can.add_argument("--task-dir", required=True)
    p_can.add_argument("--reservation-id", required=True)
    p_can.add_argument("--event-id", required=True)
    p_can.add_argument("--expected-generation", type=int, required=True)
    p_can.add_argument("--reason", required=True)

    p_run = sub.add_parser("run", help="Run the reserved validation level with its required report.")
    p_run.add_argument("--task-dir", required=True)
    p_run.add_argument("--launch-id", required=True)
    p_run.add_argument("--reservation-id", required=True)
    p_run.add_argument("--candidate-digest", required=True)
    p_run.add_argument("--cwd", required=True)
    p_run.add_argument("--timeout-s", type=float, default=3600.0)
    p_run.add_argument("--report-path", required=True)
    p_run.add_argument("command", nargs=argparse.REMAINDER)

    p_rec = sub.add_parser("reconcile", help="Reattach live worker or reconcile finished receipt once.")
    p_rec.add_argument("--task-dir", required=True)
    p_rec.add_argument("--launch-id", required=True)

    p_resm = sub.add_parser("resume", help="Inspect ledger state and emit deterministic recovery action.")
    p_resm.add_argument("--task-dir", required=True)
    p_resm.add_argument("--writer")

    p_cau = sub.add_parser("cause", help="Record failure or proven resolution for a stable cause ID.")
    p_cau.add_argument("--task-dir", required=True)
    p_cau.add_argument("--cause-id", required=True)
    p_cau.add_argument("--alias")
    p_cau.add_argument("--proof-launch")
    p_cau.add_argument("--event-id", required=True)
    p_cau.add_argument("--expected-generation", type=int, required=True)
    p_cau.add_argument("--resolved", action="store_true")
    p_cau.add_argument("--note", default="")

    p_req = sub.add_parser("request-extension", help="Pause durably and emit owner extension question.")
    p_req.add_argument("--task-dir", required=True)
    p_req.add_argument("--request-id", required=True)
    p_req.add_argument("--event-id", required=True)
    p_req.add_argument("--expected-generation", type=int, required=True)
    p_req.add_argument("--input-json", required=True)

    p_migrate = sub.add_parser("reconcile-extension", help="Import a witnessed correction and owner decision.")
    p_migrate.add_argument("--task-dir", required=True)
    p_migrate.add_argument("--proof-rel", required=True)
    p_migrate.add_argument("--proof-sha256", required=True)

    p_gr = sub.add_parser("apply-grant", help="Apply an explicit owner budget decision once.")
    p_gr.add_argument("--task-dir", required=True)
    p_gr.add_argument("--event-id", required=True)
    p_gr.add_argument("--expected-generation", type=int, required=True)
    p_gr.add_argument("--grant-json", required=True)

    p_pb = sub.add_parser("pause", help="Record start of an owner pause interval.")
    p_pb.add_argument("--task-dir", required=True)
    p_pb.add_argument("--event-id", required=True)
    p_pb.add_argument("--expected-generation", type=int, required=True)
    p_pb.add_argument("--reason", required=True)
    p_pb.add_argument("--for-transfer", help="Await specific permission for this edit")

    p_pe = sub.add_parser("unpause", help="End an owner pause interval (excluded from active time).")
    p_pe.add_argument("--task-dir", required=True)
    p_pe.add_argument("--event-id", required=True)
    p_pe.add_argument("--expected-generation", type=int, required=True)
    p_pe.add_argument("--duration-seconds", type=float, help="Assert the measured pause duration to the millisecond")

    p_rel = sub.add_parser("release", help="Release exclusive writer ownership.")
    p_rel.add_argument("--task-dir", required=True)
    p_rel.add_argument("--event-id", required=True)
    p_rel.add_argument("--expected-generation", type=int, required=True)
    p_rel.add_argument("--to-client", choices=("codex", "antigravity"))

    p_clm = sub.add_parser("claim", help="Claim exclusive writer ownership.")
    p_clm.add_argument("--task-dir", required=True)
    p_clm.add_argument("--client", choices=("codex", "antigravity"), required=True)
    p_clm.add_argument("--writer", required=True)
    p_clm.add_argument("--event-id", required=True)
    p_clm.add_argument("--expected-generation", type=int, required=True)

    p_up = sub.add_parser("upgrade-t2", help="Losslessly import legacy review-state.json into a copy dir.")
    p_up.add_argument("--review-state", required=True)
    p_up.add_argument("--output-dir", required=True)
    p_up.add_argument("--size", choices=sorted(SIZE_LIMITS), default="SMALL")
    p_up.add_argument("--bootstrap-local-starts", type=int)
    p_up.add_argument("--bootstrap-full-starts", type=int, default=0)
    p_up.add_argument("--bootstrap-active-seconds", type=float, default=0.0)
    p_up.add_argument("--bootstrap-test-seconds", type=float, default=0.0)
    p_up.add_argument("--held-uncertainty-seconds", type=float, default=0.0)
    p_up.add_argument("--reserve-json")

    p_rp = sub.add_parser("recover-partial", help="Inspect or complete proven old/new patch fragments.")
    p_rp.add_argument("--task-dir", required=True)
    p_rp.add_argument("--repo-root", required=True)
    p_rp.add_argument("--manifest-json", required=True)
    p_rp.add_argument("--backup-path", required=True)
    p_rp.add_argument("--backup-sha256", required=True)
    p_rp.add_argument("--reservation-id", required=True)
    p_rp.add_argument("--event-id", required=True)
    p_rp.add_argument("--expected-generation", type=int, required=True)
    p_rp.add_argument("--dry-run", action="store_true")

    p_cls = sub.add_parser("close", help="Close task ledger when all obligations are settled.")
    p_cls.add_argument("--task-dir", required=True)
    p_cls.add_argument("--event-id", required=True)
    p_cls.add_argument("--expected-generation", type=int, required=True)

    import checkpoint
    checkpoint.arguments(sub)
    chat = sub.add_parser("chat-status", help="Preview a status or record confirmed in-chat delivery")
    chat.add_argument("--task-dir", required=True)
    chat.add_argument("--writer", required=True)
    chat.add_argument("--opened", nargs="*", default=[])
    chat.add_argument("--verified", nargs="*", default=[])
    chat.add_argument("--activity", required=True)
    chat.add_argument("--delivered", help="Unique delivery ID, only after sending")
    chat.add_argument("--expected-generation", type=int)
    args = parser.parse_args(argv)
    try:
        if args.cmd == "chat-status":
            td = Path(args.task_dir)
            doc = load_ledger(td)
            _require_active_writer(doc)
            _require(args.writer == doc["writer"]["id"], "wrong writer")
            prior = next((e for e in doc["events"] if e["event_id"] == args.delivered), None)
            if prior:
                _require(prior["op"] == "chat_delivery", "delivery ID conflict")
                summary = prior["detail"]
                replay = chat_status(dict(doc, events=doc["events"][:prior["seq"]-1]), now=summary["at"],
                                     opened=args.opened, verified=args.verified, activity=args.activity)
                _require(all(replay.get(k) == v for k, v in summary.items()), "conflicting chat delivery")
            else:
                summary = chat_status(doc, now=int(time.time()), opened=args.opened,
                                      verified=args.verified, activity=args.activity)
                if args.delivered:
                    _append_event(doc, event_id=args.delivered, op="chat_delivery", detail=summary,
                                  expected_generation=args.expected_generation)
                    save_ledger(td, doc, expected_on_disk_generation=args.expected_generation)
            print(json.dumps(summary, ensure_ascii=False, sort_keys=True))
            return 0
        if args.cmd in checkpoint.COMMANDS:
            print(json.dumps(checkpoint.execute(args), sort_keys=True))
            return 0
        if args.cmd == "self-test":
            self_test()
            print(json.dumps({"ok": True, "command": "self-test"}))
            return 0
        if args.cmd == "status":
            doc = load_ledger(Path(args.task_dir))
            view = _clock_view(doc)
            print(json.dumps({"task_id": doc["task_id"], "budget": evaluate_budget(view), "generation": doc["generation"],
                              "units": {k: dict(v, remaining=unit_balance(view, k, sampled=True)) for k,v in doc["units"].items()},
                              "seq": doc["seq"], "writer": doc["writer"], "closed": doc["closed"],
                              "pending_handoff": doc.get("pending_handoff"), "causes": doc["causes"]}, sort_keys=True, indent=2))
            return 0
        if args.cmd == "open":
            td = Path(args.task_dir)
            _require(not (td / LEDGER_FILE).exists(), "refusing to overwrite existing ledger")
            res_spec = _read_json_arg(args.reserve_json) if args.reserve_json else None
            doc = new_ledger(task_id=args.task_id, size=args.size, risk=args.risk,
                             base_commit=args.base_commit, base_tree=args.base_tree,
                             client=args.client, writer_id=args.writer, protected_reserve=res_spec, start_clock=True, binding=args.binding_limit)
            save_ledger(td, doc)
            print(json.dumps({"ok": True, "command": "open", "generation": doc["generation"], "budget": evaluate_budget(doc)}, sort_keys=True))
            return 0
        if args.cmd == "write-intent":
            import test_cycle
            td = Path(args.task_dir)
            manifest = None
            if args.manifest_json is not None:
                manifest = _read_json_arg(args.manifest_json)["manifest"]
                _require(isinstance(manifest, list) and manifest, "expected nonempty manifest")
            gen = test_cycle.announce(td, args.writer, args.reservation_id, args.paths, args.expected_generation,
                                      manifest)
            print(json.dumps({"generation": gen, "edit": args.reservation_id}))
            return 0
        if args.cmd == "reserve":
            td = Path(args.task_dir)
            doc = load_ledger(td)
            loaded = doc["generation"]
            b = reserve_validation(doc, reservation_id=args.reservation_id, event_id=args.event_id,
                                   expected_generation=args.expected_generation, level=args.level,
                                   active_seconds=args.active_seconds, test_seconds=args.test_seconds,
                                   purpose=args.purpose, unit_id=args.unit_id, cause_id=args.cause_id, for_edit=args.for_edit,
                                   for_control=args.for_control)
            if doc["generation"] != loaded:
                save_ledger(td, doc, expected_on_disk_generation=loaded)
            print(json.dumps({"ok": True, "command": "reserve", "generation": doc["generation"], "budget": b}, sort_keys=True))
            return 0
        if args.cmd in ("allocate", "transfer", "redistribute", "assign-grant", "assign-free"):
            td = Path(args.task_dir)
            inputs = _read_json_arg(args.input_json)
            _require("context" not in inputs, "private operation context")
            function = {"allocate": allocate_units, "transfer": transfer_unused_allocation,
                        "redistribute": redistribute, "assign-grant": assign_grant, "assign-free": assign_free}[args.cmd]
            fd, lock = _open_checked_task_dir(td, write=True)
            try:
                doc = rs.strict_json_loads(rs._read_private_file_dirfd(fd, LEDGER_FILE))
                _validate_ledger(doc)
                _matching_review(fd, doc)
                loaded = doc["generation"]
                if args.cmd in ("assign-grant", "redistribute"):
                    inputs["context"] = (td, fd)
                function(doc, event_id=args.event_id, expected_generation=args.expected_generation, **inputs)
                # Exact assignment or transfer replay may predate the completed write.
                _save_ledger_locked(fd, doc, expected_on_disk_generation=loaded if args.cmd in
                                    ("assign-grant", "redistribute", "assign-free") else args.expected_generation)
            finally:
                os.close(lock)
                os.close(fd)
            print(json.dumps({"generation": doc["generation"], "pool_credit": doc["pool_credit"]}))
            return 0
        if args.cmd == "cancel-reservation":
            td = Path(args.task_dir)
            doc = load_ledger(td)
            b = cancel_reservation(doc, reservation_id=args.reservation_id, event_id=args.event_id,
                                   expected_generation=args.expected_generation, reason=args.reason)
            save_ledger(td, doc, expected_on_disk_generation=args.expected_generation)
            print(json.dumps({"ok": True, "command": "cancel-reservation", "generation": doc["generation"], "budget": b}, sort_keys=True))
            return 0
        if args.cmd == "run":
            cmd_list = list(args.command)
            if cmd_list and cmd_list[0] == "--":
                cmd_list = cmd_list[1:]
            out = run_supervised_launch(
                Path(args.task_dir), launch_id=args.launch_id, reservation_id=args.reservation_id,
                candidate_digest=args.candidate_digest, argv=cmd_list, cwd=Path(args.cwd),
                timeout_s=args.timeout_s, report_path=Path(args.report_path) if args.report_path else None,
            )
            print(json.dumps(out, sort_keys=True))
            return 0 if out["outcome"] == "PASS" else (2 if out["outcome"] == "COVERAGE_GAP" else 1)
        if args.cmd == "reconcile":
            out = reconcile_launch(Path(args.task_dir), args.launch_id)
            print(json.dumps(out, sort_keys=True))
            return 0
        if args.cmd == "resume":
            td = Path(args.task_dir)
            doc = load_ledger(td)
            w = doc["writer"]
            # The durable identity survives the command that wrote it.
            wl = ("defunct" if args.writer == w["id"] else "alive") if w.get("active") else "defunct"
            running = [l for l in doc["launches"].values() if l["status"] == "running"]
            livenesses = [check_worker_liveness(l.get("boot_id"), l.get("pid"), l.get("starttime")) for l in running]
            worker_alive = any(lv == "alive" for lv in livenesses)
            worker_unknown = any(lv == "unknown" for lv in livenesses)
            report_complete = False
            counters_behind = False
            for l in running:
                rec_doc, _ = _read_launch_receipt_nofollow(td, l)
                if rec_doc is not None:
                    report_complete = True
                    counters_behind = True
                    break
            eff_wl = "unknown" if (worker_unknown and not worker_alive and not report_complete) else wl
            action = decide_resume(
                writer_liveness=eff_wl,
                has_reservation=any(r["status"] == "reserved" for r in doc["reservations"].values()),
                edited=bool(outstanding(doc)),
                launched=bool(running),
                report_complete=report_complete,
                counters_behind=counters_behind,
                worker_alive=worker_alive,
                evidence_corrupt=False,
                disk_error=False,
            )
            waiting = outstanding(doc)
            if args.writer == w["id"] and w["active"] and not running:
                restore_progress(td, args.writer)
            if args.writer == w["id"] and w["active"] and not running and (td / rs.STATE_FILE).exists():
                import test_cycle
                action = test_cycle.resume_state(td, args.writer, action)
                if suspended_edit(doc):
                    doc = load_ledger(td)
            if owner_stopped(doc) and action == "RECORD_INTERRUPTED_RESERVE_FRESH":
                action = "RECONCILE_ONLY_OWNER_STOP"
            elif owner_stopped(doc) and not running and action != "BLOCKED_BEFORE_EDIT":
                action = "OWNER_STOP"
            out = {"task_id": doc["task_id"], "generation": doc["generation"], "action": action,
                   "obligations": waiting, "budget": evaluate_budget(_clock_view(doc))}
            pending = doc.get("pending_extension_request")
            if pending and not pending.get("resolved"):
                if "proposal" in pending:
                    fd, lock = _open_checked_task_dir(td, write=False)
                    try:
                        _require(rs._read_private_file_dirfd(fd, LEDGER_FILE) == rs.bounded_state_bytes(doc, ledger=True),
                                 "owner checkpoint changed")
                        name = f"budget-offer-{_offer_origin(doc)['generation']}.json"
                        if name in os.listdir(fd):
                            receipt = _offer_receipt(fd, doc)
                            out.update(receipt, pending_question_pl=receipt["message_pl"])
                        else:
                            out["refresh_offer_required"] = True
                    finally:
                        if lock >= 0:
                            os.close(lock)
                        os.close(fd)
                else:
                    out["private_summary"] = format_polish_extension_question(doc, pending, state_dir=args.task_dir)
            print(json.dumps(out, sort_keys=True, ensure_ascii=False))
            return 0
        if args.cmd == "cause":
            td = Path(args.task_dir)
            doc = load_ledger(td)
            res = record_cause_attempt(doc, cause_id=args.cause_id, event_id=args.event_id,
                                       expected_generation=args.expected_generation, resolved=args.resolved, note=args.note,
                                       alias=args.alias, proof_launch=args.proof_launch)
            save_ledger(td, doc, expected_on_disk_generation=args.expected_generation)
            print(json.dumps({"ok": True, "cause": res, "generation": doc["generation"]}, sort_keys=True))
            return 0
        if args.cmd in ("request-extension", "apply-grant"):
            result = _owner_transaction(args)
            print(json.dumps(result, sort_keys=True, ensure_ascii=False))
            return 2 if args.cmd == "request-extension" else 0
        if args.cmd == "reconcile-extension":
            result = reconcile_extension(Path(args.task_dir), proof_rel=args.proof_rel, proof_sha256=args.proof_sha256)
            print(json.dumps(result, sort_keys=True))
            return 0
        if args.cmd == "pause":
            td = Path(args.task_dir)
            doc = load_ledger(td)
            begin_owner_pause(doc, event_id=args.event_id, expected_generation=args.expected_generation, reason=args.reason)
            if args.for_transfer:
                _require(not suspended_edit(doc) and args.for_transfer in doc["write_intents"] and args.for_transfer not in doc["candidates"]
                         and not transfer_event(doc, args.for_transfer) and doc["events"][-1]["op"] == "pause_begin",
                         "no transfer intent")
                doc["events"][-1]["detail"]["transfer"] = args.for_transfer
            save_ledger(td, doc, expected_on_disk_generation=args.expected_generation)
            print(json.dumps({"ok": True, "paused": True, "generation": doc["generation"]}, sort_keys=True))
            return 0
        if args.cmd == "unpause":
            td = Path(args.task_dir)
            doc = load_ledger(td)
            waiting = transfer_wait(doc)
            if waiting:
                last = next(e for e in reversed(doc["events"]) if e["op"] in ("pause_begin", "owner_stop", "resume_wait"))
                _require(last["op"] == "owner_stop", "await specific transfer consent")
                _append_event(doc, op="resume_wait", detail=dict(transfer=waiting), event_id=args.event_id,
                              expected_generation=args.expected_generation)
                save_ledger(td, doc, expected_on_disk_generation=args.expected_generation)
                print(json.dumps({"ok": True, "paused": True, "awaiting_transfer": waiting}))
                return 0
            dur = end_owner_pause(doc, event_id=args.event_id, expected_generation=args.expected_generation,
                                  duration_seconds=args.duration_seconds)
            save_ledger(td, doc, expected_on_disk_generation=args.expected_generation)
            print(json.dumps({"ok": True, "paused": False, "owner_pause_added_s": dur, "generation": doc["generation"]}, sort_keys=True))
            return 0
        if args.cmd == "release":
            td = Path(args.task_dir)
            doc = load_ledger(td)
            release_writer(doc, event_id=args.event_id, expected_generation=args.expected_generation, to_client=args.to_client)
            save_ledger(td, doc, expected_on_disk_generation=args.expected_generation)
            print(json.dumps({"ok": True, "writer": doc["writer"], "generation": doc["generation"]}, sort_keys=True))
            return 0
        if args.cmd == "claim":
            td = Path(args.task_dir)
            doc = load_ledger(td)
            claim_writer(doc, client=args.client, writer_id=args.writer, event_id=args.event_id,
                         expected_generation=args.expected_generation)
            save_ledger(td, doc, expected_on_disk_generation=args.expected_generation)
            print(json.dumps({"ok": True, "writer": doc["writer"], "generation": doc["generation"]}, sort_keys=True))
            return 0
        if args.cmd == "upgrade-t2":
            legacy = _read_json_arg(args.review_state)
            out_dir = Path(args.output_dir)
            _require(not (out_dir / LEDGER_FILE).exists(), "refusing to overwrite existing ledger in output-dir")
            res_spec = _read_json_arg(args.reserve_json) if args.reserve_json else None
            upgraded = upgrade_from_t2_state(
                legacy, size=args.size,
                bootstrap_local_starts=args.bootstrap_local_starts,
                bootstrap_full_starts=args.bootstrap_full_starts,
                bootstrap_active_seconds=args.bootstrap_active_seconds,
                bootstrap_test_seconds=args.bootstrap_test_seconds,
                held_uncertainty_seconds=args.held_uncertainty_seconds,
                protected_reserve=res_spec,
            )
            save_ledger(out_dir, upgraded)
            print(json.dumps({"ok": True, "command": "upgrade-t2", "generation": upgraded["generation"],
                              "writer": upgraded["writer"], "budget": evaluate_budget(upgraded)}, sort_keys=True))
            return 0
        if args.cmd == "recover-partial":
            m_doc = _read_json_arg(args.manifest_json)
            manifest = m_doc["manifest"]
            payloads = {k: v.encode("utf-8") for k, v in (m_doc.get("payloads_utf8") or {}).items()}
            out = execute_partial_patch_recovery(
                Path(args.task_dir), Path(args.repo_root), manifest, payloads=payloads,
                backup_path=Path(args.backup_path), expected_backup_sha256=args.backup_sha256,
                reservation_id=args.reservation_id, event_id=args.event_id,
                expected_generation=args.expected_generation, apply_changes=not args.dry_run,
            )
            print(json.dumps(out, sort_keys=True))
            return 0 if out["action"] != "conflict_stop" else 1
        if args.cmd == "close":
            td = Path(args.task_dir)
            doc = load_ledger(td)
            close_task(doc, event_id=args.event_id, expected_generation=args.expected_generation)
            save_ledger(td, doc, expected_on_disk_generation=args.expected_generation)
            print(json.dumps({"ok": True, "closed": True, "generation": doc["generation"]}, sort_keys=True))
            return 0
    except (LedgerError, rs.ReviewError, OSError, ValueError, KeyError, TypeError, sp.SubprocessError) as exc:
        print(json.dumps({"ok": False, "error": str(exc)}), file=sys.stderr)
        return 1
    return 1


if __name__ == "__main__":
    sys.exit(main())
