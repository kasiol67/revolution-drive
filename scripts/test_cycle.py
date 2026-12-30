"""Run one frozen validation obligation and print only its verified summary."""
from __future__ import annotations

import argparse
from collections import Counter
import json
import os
from pathlib import Path
import re
import subprocess as sp
import sys
import time

sys.path.insert(0, str(Path(__file__).resolve().parent))
import evidence
import review_state as rs
import task_ops as ops
import checkpoint


def _state(task_dir, writer):
    ledger = ops.load_ledger(task_dir)
    with rs.open_task_context(task_dir.parents[2], task_dir.name) as (fd, _):
        review = rs.read_state_file(fd)
    _check_pair(task_dir, writer, ledger, review)
    return ledger, review


def _check_pair(task_dir, writer, ledger, review):
    rs.require(ledger["task_id"] == review["task_id"] == task_dir.name and
               ledger["writer"]["id"] == writer and ledger["writer"]["active"] and
               all(ledger["writer"][k] == v for k, v in review["writer"].items())
               and not any(s["closed"] or s["pending_handoff"] for s in (ledger, review)),
               "inconsistent task ownership")
    rs.require(ledger["base_commit"] == review["base_commit"] and
               ledger["base_tree"] == review["base_tree"], "task base mismatch")


def _wait(task_dir, run):
    # Reconnect to the same worker. A CLI interruption is never a new launch.
    while True:
        action = ops.reconcile_launch(task_dir, run)["action"]
        if action == "reattached_live":
            time.sleep(2)
            continue
        rs.require(action in ("already_reconciled", "reconciled_receipt", "recorded_interrupted"), action)
        return


def _compare(previous, current):
    """Retain gains even when they exist only in the preceding staged report."""
    before, after = previous["observed"], current["observed"]
    losses = sorted(set(before["passed"]) - set(after["passed"]))
    rows = current["verdict"]["cases"]
    for key, old in previous["verdict"]["cases"].items():
        new = rows.get(key, {})
        if (not new or not set(old["tests"]) <= set(new["tests"])
                or (old["status"] == "PASS" and new["status"] != "PASS")):
            losses.append(key)
    return losses


def _attributable(previous, current, recorded):
    """Match the original comparison exactly. Case labels are never executable IDs."""
    if previous is None:
        return recorded == []
    if recorded != _compare(previous, current):
        return False
    failed = set(current["observed"]["failed"])
    before, after = (doc["verdict"]["cases"] for doc in (previous, current))
    for key in recorded:
        if key in failed and key not in before:
            continue
        row = before.get(key)
        if (not row or row["status"] != "PASS" or after.get(key) != dict(row, status="FAIL")
                or not failed.intersection(row["tests"])):
            return False
    return True


def _previous(ledger, run, task_dir):
    events = ledger["events"]
    stop = next((i for i, e in enumerate(events) if e["op"] == "launch" and e["detail"]["launch_id"] == run), len(events))
    for event in reversed(events[:stop]):
        if event["op"] != "complete":
            continue
        detail = event["detail"]
        lid = detail["launch_id"]
        launch = ledger["launches"][lid]
        if lid == run or launch["level"] != "FULL" or detail["outcome"] not in ("PASS", "COVERAGE_GAP"):
            continue
        rid = launch["reservation_id"]
        source = ledger["reservations"][rid]
        edit = source.get("for_edit", rid)
        intent = ledger["write_intents"].get(edit, {})
        settled = next((e["detail"] for e in events[:stop] if e["op"] == "verified_cycle"
                        and e["detail"]["launch"] == lid), None)
        if (source["purpose"] == "post_publication" or (settled and settled["regression"] != "PASS")
                or (not settled and (not intent or intent.get("cycle_required")))):
            continue
        if settled and (launch.get("execution") or {}).get("plan_id"):
            plan = rs.strict_json_loads(rs.read_private_input(str(task_dir / "evidence" / (lid + "-plan.json"))))
            rs.check_cycle_plan(ledger, lid, launch, plan)
            rs.require(plan["plan_id"] == settled["plan_id"], "previous plan changed")
        path = (launch.get("execution") or {}).get("report") or str(task_dir / "evidence" / (lid + "-report.json"))
        raw = rs.read_external_report(path)
        rs.require(rs.sha256_bytes(raw) == detail["report_sha256"], "previous report digest changed")
        doc = evidence.parse(raw)
        rs.require(doc["identity"]["digest"] == launch["candidate_digest"]
                   and doc["verdict"]["regression"] == "PASS", "invalid previous result")
        return doc
    return None


def _select(repo, task_dir, run):
    policy = rs.sha256_bytes((repo / "AGENTS.md").read_bytes())
    # Rollout remains conservative. An explicit FULL floor cannot be lowered.
    cmd = [sys.executable, "-IB", str(repo / "scripts/test_plan.py"), "plan",
           "--task", task_dir.name, "--task-dir", str(task_dir), "--repo", str(repo),
           "--policy-id", policy, "--requested-level", "FULL", "--risk", "HIGH", "--reservation-id", run]
    cmd.extend(["--history", str(task_dir.parents[1] / "timings" / "history.json")])
    result = sp.run(cmd, capture_output=True, timeout=120)
    rs.require(result.returncode == 0, "selection unavailable")
    plan = rs.strict_json_loads(result.stdout)
    rs.require(plan["task_id"] == task_dir.name and plan["chosen_level"] == "FULL"
               and plan["policy_id"] == policy and not plan["blocked"], "selection blocked")
    return plan


def _full_replay_inputs(plan):
    """Check each plan ID before removing non-decisive forecasts."""
    import test_plan as tp
    core = {k: v for k, v in plan.items() if k != "plan_id"}
    rs.require(plan.get("plan_id") == rs.sha256_bytes(tp._canonical_bytes(core))
               and core.get("minimum_level") == core.get("chosen_level") == "FULL"
               and core.get("blocked") is False and core.get("flags", {}).get("reservation"),
               "invalid reserved FULL plan")
    forecast = core.get("economic", {})
    rs.require(forecast.get("evaluated") is False and forecast.get("promoted") is False
               and forecast.get("reason") == "not_applicable", "economic decision changed")
    volatile = {"spare_full_available", "targeted_samples", "full_samples", "predicted_targeted_s", "predicted_full_s"}
    rs.require(volatile <= forecast.keys(), "incomplete FULL forecast")
    core["economic"] = {k: v for k, v in forecast.items() if k not in volatile}
    return core


def _same_reserved_full(original, selected):
    """Accept an availability transition only for equivalent mandatory FULLs."""
    import test_plan as tp
    old, new = map(_full_replay_inputs, (original, selected))
    if tp._canonical_bytes(old) == tp._canonical_bytes(new):
        return True
    if "cargo_graph" not in old or "cargo_graph" not in new:
        return False
    known, fallback = (old, new) if new["cargo_graph"] is None else (new, old)
    graph = known["cargo_graph"]
    reason = "missing_or_ambiguous_metadata"
    if (fallback["cargo_graph"] is not None or not isinstance(graph, dict)
            or set(graph) != {"features", "sha256", "targets"}
            or graph["features"] != sorted(",".join(f) or "default" for f in tp.FEATURE_SETS)
            or not isinstance(graph["sha256"], str) or not re.fullmatch("[0-9a-f]{64}", graph["sha256"])
            or not isinstance(graph["targets"], list)
            or not all(isinstance(row, list) and len(row) == 2 and all(isinstance(x, str) and x for x in row)
                       for row in graph["targets"])
            or graph["targets"] != sorted(graph["targets"])
            or len(set(map(tuple, graph["targets"]))) != len(graph["targets"])
            or not isinstance(known.get("reason_codes"), list) or reason in known["reason_codes"]
            or known.get("risk") != "HIGH" or "full_suite" not in known.get("command_families", [])
            or known.get("omitted_count") != 0 or known.get("partial_commands") != []):
        return False
    # Reconstruct the exact fallback from the known plan. Its own digest
    # includes the null graph. No other material or decision field may drift.
    try:
        if known.get("material_digest") != tp.plan_material_digest(known):
            return False
        expected = dict(known, cargo_graph=None, reason_codes=sorted([*known["reason_codes"], reason]))
        expected["material_digest"] = tp.plan_material_digest(expected)
    except (KeyError, TypeError):
        return False
    return tp._canonical_bytes(expected) == tp._canonical_bytes(fallback)


def _evidence(task_dir, name, data, *, replay_full=False):
    with rs.open_task_context(task_dir.parents[2], task_dir.name, write=True) as (fd, _):
        sub = rs._open_sub_dir_nofollow(fd, "evidence")
        try:
            try:
                os.stat(name, dir_fd=sub, follow_symlinks=False)
            except FileNotFoundError:
                ops._write_immutable_private_file(sub, name, rs.canonical_json_bytes(data))
            else:
                raw = rs._read_private_file_dirfd(sub, name)
                if raw != rs.canonical_json_bytes(data):
                    rs.require(replay_full, "conflicting validation receipt")
                    original = rs.strict_json_loads(raw)
                    rs.require(raw == rs.canonical_json_bytes(original)
                               and _same_reserved_full(original, data), "reserved FULL inputs changed")
                    return original
            return data
        finally:
            os.close(sub)


def _identity(repo, review):
    info = rs.inspect_repo(str(repo))
    for k in ("checkout_path", "git_dir", "git_common_dir", "branch", "object_format"):
        rs.require(review[k] == info[k], "checkout drift")
    rs.require(info["head"] == review["base_commit"] and info["head_tree"] == review["base_tree"]
               and not rs.verify_refs_match_state(repo, review), "base or review drift")
    return rs.verify_index_matches_worktree(repo, Path(info["git_dir"]), info["object_format"])


def _bound_files(repo, before, side):
    """Check optional per-file identities against both the index and working files."""
    if "manifest_sha256" not in before and "manifest" not in before:
        return
    rows = before.get("manifest")
    rs.require(isinstance(rows, list) and rows and
               before.get("manifest_sha256") == rs.sha256_bytes(rs.canonical_json_bytes(rows)),
               "missing or altered edit manifest")
    fmt = rs.inspect_repo(str(repo))["object_format"]
    original = {}
    for record in rs.git_bytes(repo, "ls-tree", "-r", "-z", before["tree"]).split(b"\0"):
        if record:
            head, path = record.split(b"\t", 1)
            mode, kind, oid = head.decode().split()
            original[os.fsdecode(path)] = (mode, kind, oid)
    index, unmerged = ops._git_index_map(repo)
    rs.require(not unmerged, "unmerged edit")
    seen = []
    for row in rows:
        rs.require(isinstance(row, dict) and set(row) == {"path", "old", "new"}, "invalid manifest entry")
        name = ops._validate_manifest_rel_path(row["path"])
        seen.append(name)
        for key in ("old", "new"):
            item = row[key]
            rs.require(isinstance(item, dict) and set(item) == {"exists", "mode", "sha256", "index_oid"}
                       and type(item["exists"]) is bool, "invalid manifest identity")
            if item["exists"]:
                rs.validate_oid(item["index_oid"], fmt, "manifest blob")
                rs.require(item["mode"] in ops.ALLOWED_FILE_MODES and isinstance(item["sha256"], str)
                           and len(item["sha256"]) == 64 and all(c in "0123456789abcdef" for c in item["sha256"]),
                           "invalid manifest mode or hash")
            else:
                rs.require(all(item[k] is None for k in ("mode", "sha256", "index_oid")), "invalid absent file")
        old, target = row["old"], row[side]
        prior = (old["mode"], "blob", old["index_oid"]) if old["exists"] else None
        rs.require(old != row["new"] and original.get(name) == prior, "wrong original file")
        if prior:
            rs.require(rs.sha256_bytes(rs.git_bytes(repo, "cat-file", "blob", old["index_oid"])) == old["sha256"],
                       "wrong original bytes")
        observed = ops._inspect_repo_file_nofollow(repo, name, index)
        rs.require(not observed.get("unsupported") and observed["index_mode"] == target["mode"]
                   and all(observed[k] == target[k] for k in target), "edit outside declared identities")
    rs.require(sorted(seen) == before["paths"], "manifest scope mismatch")


def announce(task_dir, writer, run, paths, expected, manifest=None):
    with checkpoint.exclusive(Path.cwd(), task_dir) as guard:
        return _announce(task_dir, writer, run, paths, expected, manifest, guard)


def _announce(task_dir, writer, run, paths, expected, manifest, guard):
    """The pre-edit operation has no authority to launch or change Git inputs."""
    ledger, review = _state(task_dir, writer)
    repo = Path.cwd()
    rs.require(ledger["generation"] == expected, "stale intent")
    rs.validate_receipt_id(run)
    paths = sorted({ops._validate_manifest_rel_path(x) for x in paths})
    digest = _identity(repo, review)
    tree = rs.capture_index_tree(repo, review["object_format"])
    before = dict(digest=digest, tree=tree, paths=paths, reservation=run, checkout=str(repo))
    if manifest is not None:
        before["manifest"] = manifest
        before["manifest_sha256"] = rs.sha256_bytes(rs.canonical_json_bytes(manifest))
        rs.require(len(rs.canonical_json_bytes(before)) <= rs.MAX_JSON_BYTES, "manifest backup too large")
        _bound_files(repo, before, "old")
    repair = _book_repair(ledger, review, run, paths)
    ops.record_write_intent(ledger, intent_id=run, reservation_id=run, paths=paths, repair_id=repair,
                            backup_sha256=rs.sha256_bytes(rs.canonical_json_bytes(before)),
                            event_id=ops._auto_event(ledger, "intent-" + run), expected_generation=ledger["generation"])
    _evidence(task_dir, run + "-before.json", before)
    rs.require(_identity(repo, review) == digest, "drift during intent")
    checkpoint.claim(*guard)
    try:
        ops.save_ledger(task_dir, ledger, expected_on_disk_generation=expected, repo_root=repo)
    except Exception:
        checkpoint.reconcile_marker(task_dir, writer, guard)
        raise
    return ledger["generation"]


def _check_edit(task_dir, run, intent, repo, digest):
    data = rs.read_private_input(str(task_dir / "evidence" / (run + "-before.json")))
    rs.require(rs.sha256_bytes(data) == intent["backup_sha256"], "edit backup drift")
    before = rs.strict_json_loads(data)
    rs.require(before["paths"] == intent["paths"] and before["reservation"] == run
               and before["checkout"] == str(repo), "edit scope drift")
    rs.validate_oid(before["tree"], rs.inspect_repo(str(repo))["object_format"], "before tree")
    diff = rs.git_bytes(repo, "diff", "--cached", "--no-ext-diff", "--no-renames", "--name-only",
                        "-z", before["tree"], "--")
    paths = sorted(os.fsdecode(path) for path in diff.split(b"\x00") if path)
    if not paths and digest == before["digest"]:
        _bound_files(repo, before, "old")
        return "AWAIT_EDIT"
    rs.require(paths == before["paths"] and digest != before["digest"], "partial or unrelated changes")
    _bound_files(repo, before, "new")
    return "FREEZE_AND_EXECUTE"


def _resume_control(task_dir, repo, ledger, review, run):
    # A control can only identify a published checkout after launch admission.
    # It never authorizes fresh edits or substitutes for the plugin readback.
    with rs.open_task_context(task_dir.parents[2], task_dir.name) as (fd, location):
        rs.require(location == task_dir and str(repo) == review["checkout_path"]
                   and rs.read_state_file(fd) == review, "control resume drift")
        commit, original = rs._control_revision(fd, review, ledger, run)
        rs.require(rs._linked(fd, review, published_commit=commit) == ledger and
                   rs._evaluate_acceptance(fd, repo, review, published_commit=commit)["accepted"],
                   "control approval drift")
        worker = ledger["launches"][run]
        binding = worker["execution"]["publication"]
        digest = rs.verify_index_matches_worktree(repo, Path(review["git_dir"]), review["object_format"])
        rs.require(digest == binding["digest"], "control input drift")
        proof = next((e["detail"] for e in ledger["events"] if e["op"] == "publication_control"
                      and e["detail"]["launch"] == run), None)
        if proof:
            rs.require(proof["regression"] == "PASS", "unsuccessful control")
            rs._check_control_evidence(fd, ledger, proof, commit, original)
            return "READY"
        stored = rs.strict_json_loads(rs.read_private_input(str(task_dir / "evidence" / (run + "-plan.json"))))
        rs.require(stored == _control_plan(binding, run), "control plan drift")
        if worker["outcome"] not in ("BLOCKED", "INTERRUPTED"):
            return "VERIFY_EXISTING_REPORT"
        if any(r.get("for_control") == run and r["status"] == "reserved" for r in ledger["reservations"].values()):
            return "RESUME_OR_CANCEL_RESERVATION"
        return "RECORD_INTERRUPTED_RESERVE_FRESH"


def resume_state(task_dir, writer, action):
    ledger, review = _state(task_dir, writer)
    repo = Path.cwd()
    if ops.suspended_edit(ledger):
        if ledger["paused"]:
            return "BLOCKED_BEFORE_EDIT"
        return checkpoint.reclaim(repo, task_dir, writer, ledger, review)
    control = next((e["detail"]["launch_id"] for e in reversed(ledger["events"]) if e["op"] == "launch"
                    and ledger["reservations"][e["detail"]["reservation_id"]]["purpose"] == "post_publication"), None)
    if control:
        result = _resume_control(task_dir, repo, ledger, review, control)
        if result == "READY":
            with checkpoint.exclusive(repo, task_dir) as guard:
                checkpoint.reconcile_marker(task_dir, writer, guard)
        return result
    for run in ops.outstanding(ledger):
        if ops.transfer_wait(ledger) or ops.transfer_event(ledger, run):
            if ledger["paused"]:
                return "OWNER_STOP"
            pending = checkpoint.transfer_status(task_dir, ledger, run, repo)
            if pending:
                return pending
    digest = _identity(repo, review)
    for run in ops.outstanding(ledger):
        if run not in ledger["candidates"]:
            before = _check_edit(task_dir, run, ledger["write_intents"][run], repo, digest)
            if before == "AWAIT_EDIT" and (ledger["paused"] or not ops._write_funded(ledger, run)):
                return "BLOCKED_BEFORE_EDIT"
            if before == "AWAIT_EDIT":
                with checkpoint.exclusive(repo, task_dir) as guard:
                    rs.require(_state(task_dir, writer) == (ledger, review)
                               and _identity(repo, review) == digest, "resume drift")
                    checkpoint.claim(*guard)
            return before
        related = [e["detail"]["reservation_id"] for e in ledger["events"] if e["op"] == "reserve"
                   and e["detail"].get("for_edit", e["detail"]["reservation_id"]) == run
                   and ledger["reservations"][e["detail"]["reservation_id"]]["status"] != "cancelled"]
        latest = ledger["launches"].get(related[-1])
        if not latest:
            action = "EXECUTE_OWED_CHECKS"
        elif latest["outcome"] in ("BLOCKED", "INTERRUPTED") or not latest["report_sha256"]:
            action = "RECORD_INTERRUPTED_RESERVE_FRESH"
        else:
            action = "VERIFY_EXISTING_REPORT"
    if ledger["candidates"]:
        last = next(e["detail"] for e in reversed(ledger["events"]) if e["op"] == "freeze")
        rs.require(digest == last["candidate_digest"] and
                   rs.current_index_tree_matches(repo, last["tree_oid"], review["object_format"]), "input drift")
    if not ops.outstanding(ledger):
        with checkpoint.exclusive(repo, task_dir) as guard:
            checkpoint.reconcile_marker(task_dir, writer, guard)
    return action


def _new_warnings(ledger):
    seen = set()
    for item in ledger["events"]:
        if item["op"] == "owner_grant":
            seen.clear()
        if item["op"] in ("verified_cycle", "verified_pilot", "publication_control"):
            seen.update(item["detail"].get("budget_warnings", []))
    return sorted(set(ops.evaluate_budget(ledger)["warnings"]) - seen)


def _eligible(ledger, review, run, paths):
    # The adopted implementation and policy must already belong to this task's
    # trusted base. Never enable a partial result in an infrastructure rollout.
    if ("HIGH" in (ledger["risk"], review["highest_risk"]) or not _bounded_paths(paths)
            or ledger["reservations"][run]["purpose"] != "discretionary"):
        return False
    prior = _prior_failure(ledger, run)
    if not prior:
        return False
    old = ledger["launches"][prior]
    return (old["status"] == "completed" and old["outcome"] == "FAIL"
            and ledger["reservations"][old["reservation_id"]].get("cause_id")
            == ledger["reservations"][run]["cause_id"]
            and all(_bounded_paths(intent["paths"]) for intent in ledger["write_intents"].values()))


def _repair_id(run):
    return "target-" + rs.sha256_bytes(run.encode())[:24]


def _bounded_paths(paths):
    return bool(paths) and all(p in ("README.md", "CHANGELOG.md", "crates/gui/src/notifications.rs")
               or (p.startswith("docs/examples/") and p.endswith(".md")) for p in paths)


def _prior_failure(ledger, run):
    """Use only the immediately preceding edit. Unrelated diagnostic runs have no authority."""
    last = None
    for event in ledger["events"]:
        if event["op"] == "freeze":
            key = event["detail"]["candidate_id"]
            if key == run:
                break
            last = key
    if not last:
        return None
    replacements = [e["detail"]["reservation_id"] for e in ledger["events"] if e["op"] == "launch"
                    and ledger["reservations"][e["detail"]["reservation_id"]].get("for_edit") == last]
    if replacements:
        return None  # Interrupted series requires a clean FULL.
    existing = ledger["launches"].get(last)
    if existing is not None:
        return last if existing.get("outcome") == "FAIL" else None
    failed = ops._failed_repair(ledger, last)
    return failed["launch"] if failed else None


def _book_repair(ledger, review, run, paths):
    if not _eligible(ledger, review, run, paths):
        return
    original = ledger["reservations"][run]
    key = ops._unused_id(ledger["reservations"].keys() | ledger["launches"].keys(), _repair_id(run))
    seconds = original["test_seconds"]
    ops.reserve_validation(ledger, reservation_id=key, event_id=ops._auto_event(ledger, "reserve-" + key),
                           expected_generation=ledger["generation"], level="TARGETED", active_seconds=seconds,
                           test_seconds=seconds, cause_id=original["cause_id"], unit_id=original["unit_id"])
    return key


def _booked_probe(ledger, run):
    """A derived name alone never establishes ownership of a reservation."""
    intent = ledger["write_intents"][run]
    if "repair_id" in intent:
        return intent["repair_id"]
    # Older coordinators atomically saved reserve-<key> immediately before
    # intent-<run>. Recognize only that pair with matching cause and unit.
    key = _repair_id(run)
    probe = ledger["reservations"].get(key)
    if not probe or probe["level"] != "TARGETED":
        return None
    parent = ledger["reservations"][run]
    for i, event in enumerate(ledger["events"]):
        if event["op"] == "write_intent" and event["detail"]["intent_id"] == run:
            previous = ledger["events"][i-1]
            if (i and previous["op"] == "reserve" and previous["event_id"] == "reserve-" + key
                    and previous["detail"]["reservation_id"] == key and event["event_id"] == "intent-" + run
                    and probe["purpose"] == parent["purpose"] == "discretionary"
                    and probe.get("cause_id") == parent.get("cause_id") and probe["unit_id"] == parent["unit_id"]):
                return key
            break
    return None


def _check_probe(td, repo, ledger, run, launch, plan):
    """Bind the reduced worker to the same frozen obligation on admission and recovery."""
    import test_plan as tp
    key = _booked_probe(ledger, run)
    rs.require(key, "no repair booked for this edit")
    origin = plan["origin"]
    parent, entry = ledger["reservations"][run], ledger["reservations"][key]
    candidate = ledger["candidates"][run]
    execution = launch["execution"] or {}
    folder = td / rs.EVIDENCE_DIR
    report = str(folder / (key + "-report.json"))
    argv = [sys.executable, "-IB", "scripts/test_plan.py", "execute", "--plan", str(folder / (key + "-plan.json")),
            "--repo", str(repo), "--repair-scope", "--receipt-out", report]
    settled = parent["status"] == "cancelled" and ops._failed_repair(ledger, run)
    rs.require(run in ledger["write_intents"] and parent["level"] == "FULL"
               and (parent["status"] == "reserved" or (settled and entry["status"] == "completed"))
               and parent["purpose"] == entry["purpose"] == "discretionary"
               and entry["level"] == launch["level"] == plan["chosen_level"] == "TARGETED"
               and launch["launch_id"] == launch["reservation_id"] == key
               and parent["unit_id"] == entry["unit_id"]
               and parent["cause_id"] == entry["cause_id"] == origin["cause"]
               and origin["edit"] == candidate["reservation_id"] == run and origin["candidate"] == candidate
               and launch["candidate_digest"] == candidate["candidate_digest"]
               and execution.get("report") == report and execution.get("argv") == argv
               and execution.get("cwd") == str(repo) and plan["task_id"] == ledger["task_id"]
               and plan["base_commit"] == ledger["base_commit"] and plan["blocked"] is False
               and execution.get("plan_id") == plan["plan_id"]
               == rs.sha256_bytes(tp._canonical_bytes({k: v for k, v in plan.items() if k != "plan_id"})),
               "repair worker differs from frozen obligation")


def _repair_plan(repo, td, ledger, review, run):
    import test_plan as tp
    prior = _prior_failure(ledger, run)
    if not prior or not _eligible(ledger, review, run, ledger["write_intents"][run]["paths"]):
        return None
    job = ledger["launches"][prior]
    res = ledger["reservations"][run]
    policy = rs.sha256_bytes((repo / "AGENTS.md").read_bytes())
    if (review["policy_id"] != policy or res["purpose"] != "discretionary"
            or rs.open_finding_ids(review)
            or job["status"] != "completed" or job["outcome"] != "FAIL"):
        return None
    receipt, checksum = ops._read_launch_receipt_nofollow(td, job)
    rs.require(receipt and receipt["report_sha256"] == job["report_sha256"] and receipt["returncode"] == 1
               and receipt["candidate_digest"] == job["candidate_digest"], "unverified failed process")
    fd = rs._open_dir_nofollow(td / ops.RUNS_DIR)
    try:
        tree = ledger["candidates"][prior]["tree_oid"] if job["level"] == "FULL" else None
        rs.require(ops._verified_process_outcome(job, receipt, fd, frozen_tree=tree) == "FAIL", "failed worker drift")
    finally:
        os.close(fd)
    evidence_dir = td / "evidence"
    raw = rs.read_external_report(str(evidence_dir / (prior + "-report.json")))
    rs.require(rs.sha256_bytes(raw) == job["report_sha256"], "failed report changed")
    old_plan = rs.strict_json_loads(rs.read_private_input(str(evidence_dir / (prior + "-plan.json"))))
    core = {k: v for k, v in old_plan.items() if k not in ("plan_id", "volatile")}
    rs.require(rs.sha256_bytes(tp._canonical_bytes(core)) == old_plan["plan_id"]
               and core["task_id"] == ledger["task_id"], "failed plan changed")
    if core["policy_id"] != policy or res["cause_id"] != ledger["reservations"][job["reservation_id"]].get("cause_id"):
        return None
    if job["level"] == "FULL":
        if not job["execution"].get("plan_id"):
            return None
        rs.check_cycle_plan(ledger, prior, job, old_plan)
        proof = next((e["detail"] for e in ledger["events"]
                      if e["op"] == "verified_cycle" and e["detail"]["launch"] == prior), None)
        rs.require(proof and proof["receipt_sha256"] == checksum and proof["plan_id"] == old_plan["plan_id"]
                   and proof["report_sha256"] == job["report_sha256"], "unsettled failed FULL")
        old = ledger["candidates"][prior]
        delta = tp._delta(repo, old["tree_oid"], [])
        if not delta or not _bounded_paths(delta):
            return None
        check = rs.verify_regression_report(repo, raw, ledger["base_commit"], job["candidate_digest"], 1, frozen_tree=old["tree_oid"])
        summary = rs.read_private_input(str(evidence_dir / (prior + "-verified.json")))
        rs.require(rs.sha256_bytes(summary) == proof["summary_sha256"], "failed summary drift")
        saved = rs.strict_json_loads(summary)
        rs.require(check["valid_report"] and saved["verified"] == check and saved["tree"] == old["tree_oid"]
                   and saved["digest"] == job["candidate_digest"], "failed evidence drift")
        if check["regression_verdict"] != "FAIL" or check["regressions"] or check["problems"]:
            return None
        document = evidence.parse(raw)
        obs = document["observed"]
        if (not _attributable(_previous(ledger, prior, td), document, saved["lost_checks"])
                or obs["blocked"] or set(obs["ignored"]) != evidence.IGNORES or not obs["failed"]
                or set(obs["errors"]) - {"cargo test --workspace --locked --offline --no-fail-fast"}
                or set(obs["passed"] + obs["failed"]) != set(old_plan["expected_ids"])):
            return None
        failed = set(obs["failed"])
        root, depth = prior, 1
    else:
        proof = next((e["detail"] for e in ledger["events"] if e["op"] == "repair_failed"
                      and e["detail"]["launch"] == prior), None)
        rs.require(proof and proof["failed"], "missing correction proof")
        rs.require(proof["receipt"] == checksum and proof["plan_id"] == old_plan["plan_id"]
                   and proof["report"] == rs.sha256_bytes(raw), "repair proof drift")
        old = ledger["candidates"][proof["edit"]]
        delta = tp._delta(repo, old["tree_oid"], [])
        if not delta or not _bounded_paths(delta):
            return None
        partial = rs.strict_json_loads(raw)
        rs.require(tp.verify_partial_receipt(partial, old_plan)["ok"] and partial["verdict"] == "FAIL",
                   "invalid failure receipt")
        failed = set(old_plan["repair"]["failed"]) | set(partial["failed"])
        rs.require(old_plan["origin"]["edit"] == proof["edit"] and old_plan["origin"]["candidate"] == old,
                   "mismatched failure origin")
        root = old_plan["origin"]["root"]
        depth = old_plan["origin"]["depth"] + 1
    rs.require(old["candidate_digest"] == job["candidate_digest"], "failure input mismatch")
    gui = "crates/gui/src/notifications.rs"
    if gui in delta and not tp._layout(repo, [gui], old["tree_oid"]):
        return None
    # Rebuild the base scope from actual Git inputs and both feature graphs.
    cmd = [sys.executable, "-IB", "scripts/test_plan.py", "plan", "--repo", str(repo), "--task", ledger["task_id"],
           "--policy-id", policy, "--risk", "MEDIUM"]
    base = rs.strict_json_loads(sp.check_output(cmd, timeout=120))
    if (base["base_commit"] != ledger["base_commit"] or not _bounded_paths(base["changed_paths"]) or not set(delta) <= set(base["changed_paths"])
            or base["chosen_level"] == "FULL" or core["toolchain"] != base["toolchain"]):
        return None
    origin = dict(root=root, prior=prior, depth=depth, report=job["report_sha256"], receipt=checksum, edit=run,
                  candidate=ledger["candidates"][run], delta=delta, cause=res["cause_id"])
    try:
        return tp.repair_plan(base, failed, high=False, origin=origin)
    except ValueError:
        return None


def _iterate(repo, task_dir, writer, run, digest, ledger, review):
    import test_plan as tp
    key = _booked_probe(ledger, run)
    if key is None:
        return False
    entry = ledger["reservations"][key]
    if entry["status"] == "cancelled":
        return False
    rs.require(entry["cause_id"] == ledger["reservations"][run]["cause_id"]
               and entry["level"] == "TARGETED", "invalid reduced reservation")
    rd = task_dir / "evidence"
    plan = rd / (key + "-plan.json")
    report = rd / (key + "-report.json")
    if key not in ledger["launches"]:
        rs.require(not ops.owner_stopped(ledger), "owner STOP")
        rs.require(entry["status"] == "reserved", "reconcile reduced worker identity")
        expected = _repair_plan(repo, task_dir, ledger, review, run)
        if not expected:
            # Only an unstarted probe can be returned. Keep the existing FULL.
            print("Escalation | early FULL required by uncertain or protected scope", flush=True)
            gen = ledger["generation"]
            ops.cancel_reservation(ledger, reservation_id=key, event_id=ops._auto_event(ledger, "unused-" + key),
                                   expected_generation=gen, reason="scope requires early FULL")
            ops.save_ledger(task_dir, ledger, expected_on_disk_generation=gen, repo_root=repo)
            return False
        _evidence(task_dir, plan.name, expected)
        env = {k: os.environ[k] for k in ("RD_TARGET", "RD_LOCAL_INCREMENTAL", "CARGO_HOME") if k in os.environ}
        cmd = [sys.executable, "-IB", "scripts/test_plan.py", "execute", "--plan", str(plan), "--repo", str(repo),
               "--repair-scope", "--receipt-out", str(report)]
        ops.run_supervised_launch(task_dir, launch_id=key, reservation_id=key, candidate_digest=digest,
                                  argv=cmd, cwd=repo, extra_env=env, report_path=report, timeout_s=3660)
    else:
        # A later metadata lookup cannot change which tests an existing worker ran.
        _wait(task_dir, key)
    ledger, review = _state(task_dir, writer)
    job = ledger["launches"][key]
    raw_plan = rs.read_private_input(str(plan))
    expected = rs.strict_json_loads(raw_plan)
    rs.require(raw_plan == rs.canonical_json_bytes(expected) and expected["policy_id"] == review["policy_id"]
               and expected.get("repair") and job["reservation_id"] == key, "changed repair plan")
    _check_probe(task_dir, repo, ledger, run, job, expected)
    if job["outcome"] in ("INTERRUPTED", "BLOCKED"):
        # The original FULL is still reserved. A lost probe has no partial authority.
        rs.require(job["status"] in ("completed", "interrupted") and digest == _identity(repo, review)
                   and job["candidate_digest"] == digest, "unsafe partial recovery")
        print(f"{key} {job['outcome']} | using reserved FULL", flush=True)
        return False
    receipt, checksum = ops._read_launch_receipt_nofollow(task_dir, job)
    fd = rs._open_dir_nofollow(task_dir / ops.RUNS_DIR)
    try:
        actual = ops._verified_process_outcome(job, receipt, fd)
    finally:
        os.close(fd)
    raw = rs.read_external_report(str(report))
    data = rs.strict_json_loads(raw)
    rs.require(job["status"] == "completed" and digest == _identity(repo, review)
               and job["candidate_digest"] == digest == data["source"]["digest"]
               and rs.sha256_bytes(raw) == job["report_sha256"] == receipt["report_sha256"]
               and actual == job["outcome"] == data["verdict"] and actual in ("PASS", "FAIL")
               and tp.verify_partial_receipt(data, expected)["ok"], "unverified correction")
    result = dict(edit=run, launch=key, receipt=checksum, report=rs.sha256_bytes(raw), candidate=digest,
                  plan_id=expected["plan_id"], failed=data["failed"], verdict=actual, terminal_full_required=True)
    _evidence(task_dir, key + "-verified.json", result)
    print(f"{key} TARGETED {actual} | passed {len(data['passed'])}, failed {len(data['failed'])} "
          f"| FULL pending | {key}-verified.json", flush=True)
    if actual == "PASS":
        return False
    print("Affected | " + ", ".join(sorted(data["failed"])[:5]), flush=True)
    rs.require(data["failed"], "unattributed failure requires reconciliation")
    # Return only the unstarted FULL of this failed edit. Retain the terminal obligation.
    saved = ops._failed_repair(ledger, run)
    rs.require(not saved or saved == result, "failed probe changed")
    if not saved:
        gen = ledger["generation"]
        ops._append_event(ledger, event_id=ops._auto_event(ledger, "failed-" + key), op="repair_failed", detail=result, expected_generation=gen)
        ops.record_cause_attempt(ledger, cause_id=entry["cause_id"], resolved=False, note="failed repair " + key,
                                 event_id=ops._auto_event(ledger, "cause-" + key), expected_generation=ledger["generation"])
        ops.cancel_reservation(ledger, reservation_id=run, event_id=ops._auto_event(ledger, "unstarted-" + key),
                               expected_generation=ledger["generation"], reason="failed reduced check " + key)
        ops.save_ledger(task_dir, ledger, expected_on_disk_generation=gen, repo_root=repo)
    return True


def _control_plan(binding, run):
    import test_plan
    plan = dict(task_id=binding["task"], policy_id=binding["policy_id"], base_commit=binding["head"],
                chosen_level="FULL", blocked=False, purpose="post_publication", reservation=run,
                publication=binding, argv=["bash", "scripts/test-regression.sh"])
    return dict(plan, plan_id=rs.sha256_bytes(test_plan._canonical_bytes(plan)))


def run_cycle(task_dir, writer, run, *, publication=None):
    with checkpoint.exclusive(Path.cwd(), task_dir) as guard:
        result = _cycle(task_dir, writer, run, publication=publication)
        if not ops.outstanding(ops.load_ledger(task_dir)):
            checkpoint.settle(*guard)
        return result


def _cycle(task_dir, writer, run, *, publication):
    rs.validate_id(run, "reservation")
    ledger, review = _state(task_dir, writer)
    repo = Path.cwd()
    reservation = ledger["reservations"][run]
    rs.require(not ops.suspended_edit(ledger), "resume suspended edit first")
    rs.require("pilot" not in reservation, "archived executions are read-only")
    edit = reservation.get("for_edit", run)
    post = reservation["purpose"] == "post_publication"
    rs.require(post == (publication is not None), "control requires a protected reservation and publication evidence")
    if post:
        if run in ledger["launches"]:
            _wait(task_dir, run)
            ledger, review = _state(task_dir, writer)
        binding = rs.publication_control(task_dir, repo, ledger, run, **publication)
        digest = binding["digest"]
        candidate = dict(tree_oid=binding["tree"])
        head = binding["head"]
    else:
        head = review["base_commit"]
        rs.require(not checkpoint.transfer_status(task_dir, ledger, edit, repo), "reconcile transfer first")
        if edit not in ledger["candidates"]:
            rs.require(edit == run, "missing original frozen input")
            before = _identity(repo, review)
            intent = ledger["write_intents"][run]
            rs.require(_check_edit(task_dir, run, intent, repo, before) == "FREEZE_AND_EXECUTE", "edit not staged")
            tree = rs.capture_index_tree(repo, review["object_format"])
            rs.require(_identity(repo, review) == before and
                       rs.current_index_tree_matches(repo, tree, review["object_format"]), "input changed during freeze")
            gen = ledger["generation"]
            ops.record_frozen_candidate(ledger, candidate_id=run, reservation_id=run, expected_generation=gen,
                                        tree_oid=tree, candidate_digest=before, event_id=ops._auto_event(ledger, "freeze-" + run))
            ops.save_ledger(task_dir, ledger, expected_on_disk_generation=gen, repo_root=repo)
        candidate = ledger["candidates"][edit]
        rs.require(candidate["reservation_id"] == edit and reservation["level"] == "FULL", "no frozen FULL obligation")
        digest = _identity(repo, review)
        rs.require(digest == candidate["candidate_digest"] and
                   rs.current_index_tree_matches(repo, candidate["tree_oid"], review["object_format"]), "input changed")
    rd = task_dir / "evidence"
    report = rd / (run + "-report.json")
    if not post and edit == run and run not in ledger["launches"] and _iterate(repo, task_dir, writer, run, digest, ledger, review):
        return 1
    plan_name = run + "-plan.json"
    ledger, review = _state(task_dir, writer)
    if run not in ledger["launches"]:
        rs.require(not ops.owner_stopped(ledger), "owner STOP")
        rs.require(reservation["status"] == "reserved" and (post or edit in ops.outstanding(ledger)),
                   "reservation unavailable")
        plan = _control_plan(binding, run) if post else _select(repo, task_dir, run)
        plan.pop("volatile", None)
        plan = _evidence(task_dir, plan_name, plan, replay_full=not post)
        env = {k: os.environ[k] for k in ("RD_TARGET", "RD_LOCAL_INCREMENTAL", "CARGO_HOME", "RD_LOCAL_NESTED_WORKERS") if k in os.environ}
        env["GIT_OPTIONAL_LOCKS"] = "0"
        ops.run_supervised_launch(task_dir, launch_id=run, reservation_id=run, candidate_digest=digest,
                                  argv=["bash", "scripts/test-regression.sh"], cwd=repo,
                                  extra_env=env, report_path=report, timeout_s=3660, publication=publication,
                                  cycle_plan=plan)
    elif not post:
        _wait(task_dir, run)
    ledger, review = _state(task_dir, writer)
    launch = ledger["launches"][run]
    if post:
        rs.require(launch["execution"]["publication"] == binding == rs.publication_control(
            task_dir, repo, ledger, run, **publication), "control identity drift")
        rs.require(launch["report_sha256"] and launch["outcome"] not in ("BLOCKED", "INTERRUPTED"),
                   f"incomplete control, reconcile before reserving --purpose post_publication --for-control {run}")
    rs.require(launch["outcome"] not in ("BLOCKED", "INTERRUPTED") and launch["report_sha256"],
               f"retain failed attempt, reconcile and reserve owed_verification --for-edit {edit}")
    plan = rs.strict_json_loads(rs.read_private_input(str(rd / plan_name)))
    if post:
        rs.require(plan == _control_plan(binding, run) and launch["execution"].get("plan_id") == plan["plan_id"],
                   "control plan drift")
    else:
        rs.check_cycle_plan(ledger, run, launch, plan)
    rs.require(launch["execution"]["report"] == str(report), "wrong FULL report")
    plan_id = plan.pop("plan_id")
    import test_plan
    rs.require(plan_id == rs.sha256_bytes(test_plan._canonical_bytes(plan)) and plan["chosen_level"] == "FULL"
               and plan["task_id"] == task_dir.name, "plan mismatch")
    receipt, receipt_hash = ops._read_launch_receipt_nofollow(task_dir, launch)
    rs.require(receipt and launch["status"] == "completed" and launch["candidate_digest"] == digest
               and launch["execution"]["head"] == head
               and (post or _identity(repo, review) == digest), "incomplete run or drift")
    runs_fd = rs._open_dir_nofollow(task_dir / ops.RUNS_DIR)
    try:
        actual = ops._verified_process_outcome(launch, receipt, runs_fd)
    finally:
        os.close(runs_fd)
    rs.require(actual == launch["outcome"] == receipt["outcome"] and actual in ("PASS", "COVERAGE_GAP", "FAIL"),
               "inconsistent or incomplete process evidence")
    raw = rs.read_external_report(str(report))
    rs.require(rs.sha256_bytes(raw) == receipt["report_sha256"] == launch["report_sha256"], "report drift")
    verdict = rs.verify_regression_report(repo, raw, head, digest, receipt["returncode"])
    rs.require(verdict["valid_report"], "unverified report")
    doc = evidence.parse(raw)
    previous = _previous(ledger, run, task_dir)
    losses = _compare(previous, doc) if previous else []
    counts = dict(Counter(c["status"] for c in doc["verdict"]["cases"].values()))
    summary = dict(task=task_dir.name, level="FULL", launch=run, tree=candidate["tree_oid"], digest=digest,
                   plan_id=plan_id, report_sha256=receipt["report_sha256"], receipt_sha256=receipt_hash,
                   elapsed_seconds=receipt["elapsed_seconds"], cases=counts, verified=verdict,
                   lost_checks=losses, failed=doc["observed"]["failed"], ignored=doc["observed"]["ignored"])
    category = "publication_control" if post else "verified_cycle"
    if post:
        matches = (verdict == binding["original"]
                   and rs.sha256_bytes(rs.canonical_json_bytes(doc["verdict"])) == binding["coverage_sha256"]
                   and rs.sha256_bytes(rs.canonical_json_bytes(doc["observed"])) == binding["observed_sha256"])
        if not matches:
            losses.append("publication comparison differs")
        summary.update(publication=binding, comparison_matched=matches)
    _evidence(task_dir, run + "-verified.json", summary)
    gen = ledger["generation"]
    recorded = next((e["detail"] for e in ledger["events"]
                     if e["op"] == category and e["detail"]["launch"] == run), None)
    warnings = [] if recorded else _new_warnings(ledger)
    detail = dict(launch=run, report_sha256=receipt["report_sha256"], plan_id=plan_id,
                  receipt_sha256=receipt_hash, summary_sha256=rs.sha256_bytes(rs.canonical_json_bytes(summary)),
                  regression="FAIL" if losses else verdict["regression_verdict"])
    if post:
        detail.update(head=head, proof_sha256=binding["proof_sha256"])
    if warnings or (recorded and "budget_warnings" in recorded):
        detail["budget_warnings"] = warnings if not recorded else recorded["budget_warnings"]
    if ops.settle_cycle(ledger, category, detail, gen):
        ops.save_ledger(task_dir, ledger, expected_on_disk_generation=gen, repo_root=repo)
    regression = "FAIL" if losses else verdict["regression_verdict"]
    readiness = "FAIL" if losses else verdict["release_readiness"]
    print(f"{run} FULL {digest[:12]} | Regression {regression} | Readiness {readiness} "
          f"({verdict['reason'] if not losses else 'coverage loss'}) | passed {verdict['passed_count']}, "
          f"failed {verdict['failed_count']}, ignored {verdict['ignored_count']}, cases {verdict['cases_count']} "
          f"({counts.get('PASS', 0)} pass, {counts.get('PARTIAL', 0)} partial, {counts.get('MISSING', 0)} missing) "
          f"| {receipt['elapsed_seconds']:.3f}s | {run}-verified.json")
    if losses or doc["observed"]["failed"]:
        print("Affected | " + ", ".join(sorted(set(losses + doc["observed"]["failed"]))[:5]))
    if warnings:
        print("Budget | " + ", ".join(warnings))
    if losses or regression == "FAIL":
        return 1
    return receipt["returncode"]


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--task", required=True)
    parser.add_argument("--writer", required=True)
    parser.add_argument("--reservation-id", required=True)
    parser.add_argument("--published-commit")
    parser.add_argument("--publication-proof")
    parser.add_argument("--expected-pr", type=int)
    args = parser.parse_args()
    task = rs.resolve_state_root() / "revolution-drive-dev/tasks" / rs.validate_task_id(args.task)
    try:
        post = {key: getattr(args, key) for key in ("published_commit", "publication_proof", "expected_pr")}
        return run_cycle(task, args.writer, args.reservation_id,
                         publication=post if any(v is not None for v in post.values()) else None)
    except (rs.ReviewError, ValueError, KeyError, TypeError, OSError, sp.SubprocessError) as exc:
        print(f"Validation BLOCKED | {type(exc).__name__} | {str(exc)[:160]}", file=sys.stderr)
        return 2


def _probe_recovery_tests(original, run, source):
    """Use isolated process evidence. No live Cargo lookup is permitted on reattachment."""
    import io
    import tempfile
    from contextlib import redirect_stdout
    from unittest.mock import patch
    import test_cycle as cycle
    import test_plan as tp

    key = _repair_id(run)
    repo, digest = Path("/workspace"), original["candidates"][run]["candidate_digest"]
    fields = dict(failed=["inputs.docs"], high=False, gui=False)
    ids, commands = tp.repair_scope(**fields)
    plan = dict(source, policy_id="c"*64, material_digest="e"*64, omitted_count=20,
                toolchain="fixture", repair=fields, expected_ids=ids, partial_commands=commands)
    plan.pop("plan_id")
    plan["plan_id"] = rs.sha256_bytes(tp._canonical_bytes(plan))

    def put(path, content):
        path.write_bytes(content)
        path.chmod(0o600)

    for outcome in ("INTERRUPTED", "BLOCKED", "PASS", "FAIL"):
        with tempfile.TemporaryDirectory() as tmp, redirect_stdout(io.StringIO()):
            td = Path(tmp) / "series"
            td.mkdir(mode=0o700)
            rd, runs = td / "evidence", td / ops.RUNS_DIR
            # Install the budget first. An existing worker directory or saved
            # plan without it is evidence of a lost ledger, never a new task.
            doc = ops.copy.deepcopy(original)
            ops.save_ledger(td, doc)
            rd.mkdir(mode=0o700)
            path = rd / (key + "-plan.json")
            report = rd / (key + "-report.json")
            put(path, rs.canonical_json_bytes(plan))
            argv = [sys.executable, "-IB", "scripts/test_plan.py", "execute", "--plan", str(path),
                    "--repo", str(repo), "--repair-scope", "--receipt-out", str(report)]
            execution = dict(plan_id=plan["plan_id"], report=str(report), argv=argv, cwd=str(repo))
            review = dict(doc, policy_id=plan["policy_id"])
            with patch.object(rs, "read_state_file", return_value=review), patch.object(cycle, "_identity", return_value=digest), \
                    patch.object(cycle, "_repair_plan", return_value=plan):
                ops.start_launch(doc, launch_id=key, reservation_id=key, event_id="launch", execution=execution,
                                 expected_generation=doc["generation"], candidate_digest=digest,
                                 repair_context=(td, repo, plan, None))
            ops.save_ledger(td, doc, expected_on_disk_generation=original["generation"])
            live = ops.load_ledger(td)
            assert live == doc
            runs.mkdir(mode=0o700)
            report_sha = None
            if outcome in ("PASS", "FAIL"):
                failed = ["inputs.docs"] if outcome == "FAIL" else []
                data = tp.make_partial_receipt(plan, passed=[item for item in ids if item not in failed],
                                               failed=failed, skipped=[], verdict=outcome, elapsed_seconds=2)
                data.update(source=dict(sha=plan["base_commit"], head=plan["base_commit"], digest=digest),
                            completed_utc=rs.utc_now(), commands=commands, errors=[], ignored=[], blocked=[],
                            metadata=dict(engine="classic", toolchain=plan["toolchain"], workload_kind="TARGETED",
                                          policy_id=plan["policy_id"]))
                put(report, rs.canonical_json_bytes(data))
                report_sha = rs.sha256_bytes(report.read_bytes())
                receipt = dict(doc["launches"][key], schema_version=1, elapsed_seconds=2, outcome=outcome,
                               report_sha256=report_sha, timed_out=False, returncode=int(bool(failed)))
                for suffix, name in (("out", "stdout"), ("err", "stderr")):
                    put(runs / (key + "." + suffix), b"")
                    receipt[name + "_truncated"] = False
                    receipt[name + "_sha256"] = rs.sha256_bytes(b"")
                put(runs / (key + ".receipt.json"), rs.canonical_json_bytes(receipt))
            ops.complete_launch(doc, launch_id=key, event_id="done", expected_generation=doc["generation"],
                                active_seconds_spent=2, test_seconds_spent=2, outcome=outcome, report_sha256=report_sha)
            ops.save_ledger(td, doc, expected_on_disk_generation=live["generation"])
            # Exercise the actual wait loop, including a live worker, then repeat after completion.
            for index, initial in enumerate((live, doc)):
                actions = [dict(action="already_reconciled")]
                if index == 0:
                    actions.insert(0, dict(action="reattached_live"))
                with patch.object(ops, "reconcile_launch", side_effect=actions) as wait, patch.object(time, "sleep"), \
                        patch.object(cycle, "_repair_plan", side_effect=AssertionError("replanned a started probe")), \
                        patch.object(cycle, "_state", side_effect=lambda *a: (ops.load_ledger(td), review)), \
                        patch.object(cycle, "_identity", return_value=digest), patch.object(cycle, "_evidence") as evidence:
                    assert cycle._iterate(repo, td, "first", run, digest, initial, review) == (outcome == "FAIL")
                    assert wait.call_count == len(actions) and all(c.args == (td, key) for c in wait.call_args_list)
                    assert evidence.call_count == int(outcome in ("PASS", "FAIL"))
                doc = ops.load_ledger(td)
                assert doc["usage"]["local_starts"] == 1 and not doc["usage"]["full_starts"]
                if outcome == "FAIL":
                    assert ops._failed_repair(doc, run)["failed"] == ["inputs.docs"]
                    assert ops.terminal_full_pending(doc) and doc["causes"]["same"]["attempts"] == 1
                else:
                    assert doc["reservations"][run]["status"] == "reserved" and doc["reserved"]["full_starts"] == 1
            put(path, rs.canonical_json_bytes(dict(plan, material_digest="9"*64)))
            with patch.object(cycle, "_state", return_value=(doc, review)):
                ops._expect_fail(cycle._iterate, repo, td, "first", run, digest, doc, review)
            assert ops.load_ledger(td) == doc


def self_test():
    sample = {"observed": {"passed": ["a", "b"]},
              "verdict": {"cases": {"A": {"tests": ["a"], "status": "PASS"}}}}
    assert not _compare(sample, sample)
    missing = {"observed": {"passed": ["a"]},
               "verdict": {"cases": {"A": {"tests": [], "status": "PARTIAL"}}}}
    assert _compare(sample, missing) == ["b", "A"]
    stable = {"observed": {"passed": ["inputs.docs", "inputs.package"]},
              "verdict": {"cases": {"DC01": {"tests": ["inputs.docs"], "status": "PASS"}}}}
    broken = {"observed": {"passed": ["inputs.package"], "failed": ["inputs.docs"]},
              "verdict": {"cases": {"DC01": {"tests": ["inputs.docs"], "status": "FAIL"}}}}
    losses = ["inputs.docs", "DC01"]
    assert _attributable(stable, broken, losses)
    assert not _attributable(stable, broken, losses[:1])
    assert not _attributable(None, broken, losses)
    assert _attributable(None, broken, [])
    import test_plan as tp
    ids, _ = tp.repair_scope(broken["observed"]["failed"], gui=False, high=False)
    assert ids == ["inputs.docs", "inputs.package"]
    for change in (dict(tests=[]), dict(tests=ids), dict(gap="new"), dict(status="BLOCKED")):
        altered = ops.copy.deepcopy(broken)
        altered["verdict"]["cases"]["DC01"].update(change)
        assert not _attributable(stable, altered, losses)
    unrelated = ops.copy.deepcopy(broken)
    unrelated["observed"]["failed"] = ["inputs.package"]
    assert not _attributable(stable, unrelated, losses)
    assert _bounded_paths(["README.md"]) and _bounded_paths(["crates/gui/src/notifications.rs"])
    assert not _bounded_paths(["scripts/test_plan.py"]) and not _bounded_paths(["README.md", "Cargo.lock"])
    facts = dict(events=[dict(op="freeze", detail={"candidate_id": "initial"})],
                 launches={"initial": {"outcome": "FAIL"}})
    assert _prior_failure(facts, "first") == "initial"
    facts.update(risk="MEDIUM", write_intents={"initial": {"paths": ["README.md"]}},
                 reservations={k: dict(cause_id="same", purpose="discretionary") for k in ("initial", "first")})
    facts["launches"]["initial"].update(status="completed", reservation_id="initial")
    for risk in ("HIGH", "MEDIUM"):
        trial = ops.copy.deepcopy(facts)
        assert _eligible(trial, dict(highest_risk=risk), "first", ["README.md"]) == (risk == "MEDIUM")
        assert not _eligible(trial, dict(highest_risk=risk), "first", ["scripts/suite.py"])
        trial["write_intents"]["initial"]["paths"] = ["AGENTS.md"]
        assert not _eligible(trial, dict(highest_risk=risk), "first", ["README.md"])
    facts["events"].extend([dict(op="freeze", detail={"candidate_id": "first"}),
                            dict(op="repair_failed", detail={"edit": "first", "launch": _repair_id("first")})])
    assert _prior_failure(facts, "next") == _repair_id("first") and ops.terminal_full_pending(facts)
    facts["events"].append(dict(op="verified_cycle", detail={"regression": "FAIL"}))
    assert ops.terminal_full_pending(facts)
    facts["events"].append(dict(op="verified_cycle", detail={"regression": "PASS"}))
    assert not ops.terminal_full_pending(facts)

    # Diagnostics may use an alias, but cannot take a current or future cycle ID.
    diag = ops.new_ledger(binding=True, task_id="alias", size="SMALL", risk="MEDIUM", client="codex",
                          writer_id="first", base_commit="a"*64, base_tree="b"*64)
    def step(fn, **fields):
        return fn(diag, event_id="step-" + str(diag["generation"]), expected_generation=diag["generation"], **fields)
    full = dict(level="FULL", active_seconds=100, test_seconds=90, cause_id="same")
    unrelated = _repair_id("booked")
    step(ops.reserve_validation, reservation_id=unrelated, level="QUICK")
    step(ops.reserve_validation, reservation_id="booked", **full)
    prior = ops.copy.deepcopy(diag)
    ops._expect_fail(step, ops.start_launch, reservation_id=unrelated, launch_id="booked", candidate_digest="c"*64)
    assert diag == prior
    step(ops.start_launch, reservation_id=unrelated, launch_id="alias", candidate_digest="c"*64)
    step(ops.complete_launch, launch_id="alias", outcome="BLOCKED", active_seconds_spent=1, test_seconds_spent=1)
    prior = ops.copy.deepcopy(diag)
    ops._expect_fail(step, ops.reserve_validation, reservation_id="alias", **full)
    assert diag == prior

    # An unrelated completed reservation with the derived name is not a probe.
    ops.record_write_intent(diag, intent_id="booked", reservation_id="booked", paths=["README.md"],
                            event_id="freeze-booked", expected_generation=diag["generation"], backup_sha256="b"*64)
    free = ops._auto_event(diag, "freeze-booked")
    assert free == "freeze-booked-1" and ops._auto_event(diag, "freeze-booked", pending=free) == "freeze-booked-2"
    ops.record_frozen_candidate(diag, candidate_id="booked", reservation_id="booked", tree_oid="c"*64,
                                candidate_digest="d"*64, event_id=free, expected_generation=diag["generation"])
    ops._validate_ledger(diag)
    assert not _iterate(None, None, None, "booked", "d"*64, diag, {})
    del diag["write_intents"]["booked"]["repair_id"]
    del diag["events"][-2]["detail"]["repair_id"]
    ops._validate_ledger(diag)
    assert not _iterate(None, None, None, "booked", "d"*64, diag, {})

    # Reserve both levels, consume only the failed probe, persist the next FULL obligation.
    child = ops.new_ledger(binding=True, task_id="series", size="SMALL", risk="MEDIUM", client="codex",
                           writer_id="first", base_commit="a"*64, base_tree="b"*64)
    def event(fn, **fields):
        return fn(child, event_id="step-" + str(child["generation"]),
                  expected_generation=child["generation"], **fields)
    run = "fix"
    key = _repair_id(run)
    for rid, level in [(run, "FULL"), (key, "TARGETED")]:
        event(ops.reserve_validation, reservation_id=rid, level=level, active_seconds=100,
              test_seconds=90, cause_id="same")
    event(ops.record_write_intent, intent_id=run, reservation_id=run, paths=["README.md"],
          backup_sha256="b"*64, repair_id=key)
    legacy = ops.copy.deepcopy(child)
    del legacy["write_intents"][run]["repair_id"]
    del legacy["events"][-1]["detail"]["repair_id"]
    legacy["events"][-2]["event_id"] = "reserve-" + key
    legacy["events"][-1]["event_id"] = "intent-" + run
    ops._validate_ledger(legacy)
    assert _booked_probe(legacy, run) == key
    legacy["events"][-1]["event_id"] = "other"
    assert _booked_probe(legacy, run) is None
    event(ops.record_frozen_candidate, candidate_id=run, reservation_id=run, tree_oid="c"*64, candidate_digest="d"*64)
    import test_cycle as cycle
    from unittest.mock import patch
    td, repo = Path("/private/series"), Path("/workspace")
    report = str(td / "evidence" / (key + "-report.json"))
    path = str(td / "evidence" / (key + "-plan.json"))
    plan = dict(task_id="series", base_commit="a"*64, chosen_level="TARGETED", blocked=False,
                origin=dict(edit=run, cause="same", candidate=child["candidates"][run]))
    plan["plan_id"] = rs.sha256_bytes(tp._canonical_bytes(plan))
    argv = [sys.executable, "-IB", "scripts/test_plan.py", "execute", "--plan", path,
            "--repo", str(repo), "--repair-scope", "--receipt-out", report]
    execution = dict(plan_id=plan["plan_id"], report=report, argv=argv, cwd=str(repo))
    start = dict(reservation_id=key, launch_id=key, candidate_digest="d"*64, execution=execution)
    snapshot = ops.copy.deepcopy(child)
    ops._expect_fail(event, ops.start_launch, **start)
    start["repair_context"] = (td, repo, plan, None)
    for wrong in (dict(launch_id="other"), dict(launch_id=run), dict(candidate_digest="b"*64),
                  dict(execution=dict(execution, report=report+".other")),
                  dict(execution=dict(execution, argv=argv[:5]+[path+".other"]+argv[6:])),
                  dict(execution=dict(execution, plan_id="a"*64))):
        ops._expect_fail(event, ops.start_launch, **dict(start, **wrong))
        assert child == snapshot
    review = dict(child)
    with patch.object(rs, "read_state_file", return_value=review), patch.object(cycle, "_identity", return_value="d"*64), \
            patch.object(cycle, "_repair_plan", return_value=plan):
        event(ops.start_launch, **start)
    _probe_recovery_tests(snapshot, run, plan)
    event(ops.complete_launch, launch_id=key, outcome="FAIL", report_sha256="f"*64,
          active_seconds_spent=2, test_seconds_spent=2)
    ops._expect_fail(event, ops.cancel_reservation, reservation_id=run, reason="no evidence")
    result = dict(edit=run, launch=key, candidate="d"*64, plan_id=plan["plan_id"], report="f"*64, verdict="FAIL",
                  receipt="b"*64, failed=["inputs.docs"], terminal_full_required=True)
    event(ops._append_event, op="repair_failed", detail=result)
    event(ops.record_cause_attempt, cause_id="same", resolved=False, note="failed repair")
    event(ops.cancel_reservation, reservation_id=run, reason="unstarted full")
    ops._validate_ledger(child)
    assert not ops.outstanding(child) and ops.terminal_full_pending(child)
    assert not any(child["reserved"].values()) and child["usage"]["local_starts"] == 1
    assert child["usage"]["full_starts"] == 0 and child["causes"]["same"]["attempts"] == 1
    drift = ops.copy.deepcopy(child)
    next(e for e in drift["events"] if e["op"] == "repair_failed")["detail"]["report"] = "0"*64
    ops._expect_fail(ops._validate_ledger, drift)

    # Finish a real obligation in the accounting model even after a duration overrun.
    ledger = ops.new_ledger(binding=True, task_id="overrun", size="SMALL", risk="HIGH", client="codex",
                            protected_reserve=dict(active_seconds=300, local_test_seconds=120, local_starts=2, full_starts=2),
                            writer_id="first", base_commit="a"*64, base_tree="b"*64)
    ops.reserve_validation(ledger, reservation_id="owed", event_id="reserve", expected_generation=1,
                           level="FULL", active_seconds=2700, test_seconds=1080, cause_id="duration")
    notices = _new_warnings(ledger)
    assert len(notices) == 2 and any(w.endswith("warn_90") for w in notices)
    ops.start_launch(ledger, launch_id="owed", reservation_id="owed", candidate_digest="a"*64,
                     event_id="launch", expected_generation=2)
    result = dict(launch_id="owed", outcome="COVERAGE_GAP", report_sha256="b"*64, event_id="finish",
                  active_seconds_spent=3601, test_seconds_spent=1201, expected_generation=3)
    ops.complete_launch(ledger, **result)
    assert ops.complete_launch(ledger, **result)["at_ceiling"] and ledger["usage"]["full_starts"] == 1
    ops._expect_fail(ops.reserve_validation, ledger, event_id="no", reservation_id="no", level="FULL",
                     active_seconds=1, test_seconds=1, expected_generation=4)
    notices = _new_warnings(ledger)
    ops._append_event(ledger, event_id="verified-owed", op="verified_cycle", expected_generation=4,
                      detail=dict(launch="owed", report_sha256="b"*64, budget_warnings=notices, regression="PASS",
                                  receipt_sha256="c"*64, summary_sha256="d"*64, plan_id="e"*64))
    assert not _new_warnings(ledger)
    request = dict(request_id="overrun", event_id="question", expected_generation=5, completed_ids=["owed"],
                   remaining_ids=["repair"], minimum_deltas=dict(active_seconds=20, local_test_seconds=10),
                   reason="measured overrun")
    ops.request_extension(ledger, **request)
    ops.request_extension(ledger, **request)
    assert ledger["paused"] and ledger["generation"] == 6 and ledger["usage"]["active_seconds"] == 3601
    ops._validate_ledger(ledger)


if __name__ == "__main__":
    raise SystemExit(main())
