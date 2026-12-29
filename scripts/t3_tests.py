"""Synthetic continuous-repair, owner control and checkpoint tests. No project state."""
import copy
import json
import os
from pathlib import Path
import subprocess as sp
import sys
import tempfile
import shutil
from unittest.mock import patch

import checkpoint as cp
import review_state as rs
import task_ops as op


def task(**kw):
    return op.new_ledger(task_id="fresh", size="SMALL", risk="HIGH", client="codex", writer_id="writer",
                         base_commit="a"*64, base_tree="b"*64, **kw)


def step(doc, fn, **kw):
    return fn(doc, expected_generation=doc["generation"], event_id=f"step-{doc['generation']}", **kw)


def repair(folder):
    # Execute a real compiler on synthetic bytes. Model the validation obligation,
    # never pass a fixture receipt to review or publication.
    doc = task()
    source = folder / "sample.py"
    for index in range(5):
        key = f"edit-{index}"
        step(doc, op.reserve_validation, reservation_id=key, cause_id="syntax", level="FULL",
             active_seconds=1000, test_seconds=900)
        step(doc, op.record_write_intent, reservation_id=key, intent_id=key, paths=[source.name], backup_sha256="b"*64)
        if index == 3:
            # Reassess the compiler failure with a separate tokenizer before changing strategy.
            import io
            import tokenize
            try:
                list(tokenize.tokenize(io.BytesIO(source.read_bytes()).readline))
            except tokenize.TokenError as error:
                assert "multi-line" in str(error)
            else:
                raise AssertionError("unclosed expression was missed")
            assert doc["causes"]["syntax"]["attempts"] == 3
            step(doc, op.begin_owner_pause, reason="STOP")
            op._expect_fail(step, doc, op.reserve_validation, reservation_id="held", level="FULL",
                            purpose="owed_verification", active_seconds=10, test_seconds=10)
            step(doc, op.end_owner_pause)
        source.write_text(f"x = ({index} + 1\n" if index < 4 else "x = sum([4, 1])\n")
        digest = rs.sha256_bytes(source.read_bytes())
        step(doc, op.record_frozen_candidate, candidate_id=key, reservation_id=key,
             candidate_digest=digest, tree_oid=digest)
        fields = op._fixture_cycle_fields(doc, key)
        step(doc, op.start_launch, reservation_id=key, launch_id=key, candidate_digest=digest, **fields)
        try:
            compile(source.read_bytes(), str(source), "exec")
            outcome = "PASS"
        except SyntaxError:
            outcome = "FAIL"
        assert (outcome == "PASS") == (index == 4)
        args = dict(launch_id=key, outcome=outcome, report_sha256=digest, active_seconds_spent=901,
                    test_seconds_spent=901, expected_generation=doc["generation"], event_id=key)
        op.complete_launch(doc, **args)
        if index == 1:
            step(doc, op.begin_owner_pause, reason="STOP awaiting settlement")
            op.complete_launch(doc, **args)
            step(doc, op.end_owner_pause)
        summary = dict(launch=key, regression=outcome, report_sha256=digest, plan_id=fields["cycle_plan"]["plan_id"],
                       receipt_sha256="e"*64, summary_sha256="f"*64)
        assert op.settle_cycle(doc, "verified_cycle", summary, doc["generation"])
        assert not op.settle_cycle(doc, "verified_cycle", summary, doc["generation"]-1)
        op.save_ledger(folder, doc)
        doc = op.load_ledger(folder)
    step(doc, op.record_cause_attempt, cause_id="syntax", resolved=True, proof_launch=key, note="compiler verified")
    assert doc["causes"]["syntax"] == dict(attempts=4, resolved=True, stop_required=False)
    assert not doc["grants"] and not op.evaluate_budget(doc)["binding"] and not doc["paused"]
    assert doc["usage"]["full_starts"] == 5 and doc["usage"]["local_test_seconds"] == 4505
    step(doc, op.close_task)
    assert doc["closed"]


def legacy():
    doc = task(binding=True)
    del doc["events"][0]["detail"]["binding"]
    for i in range(3):
        step(doc, op.record_cause_attempt, cause_id="same", resolved=False, note=f"approach {i}")
        del doc["events"][-1]["detail"]["continuous"]
        doc["causes"]["same"]["stop_required"] = i == 2
        step(doc, op.request_extension, request_id=f"cap-{i}", completed_ids=[], remaining_ids=["work"],
             reason="explicit resource cap", state_dir="/private", minimum_deltas={"full_starts": 1})
        if i == 2:
            del doc["events"][-1]["detail"]["pause_clock"]
            del doc["pending_extension_request"]["pause_clock"]
            step(doc, op.begin_owner_pause, reason="STOP")
        step(doc, op.apply_owner_grant, grant=dict(task_id="fresh", grant_id=f"grant-{i}", request_id=f"cap-{i}",
             issued_at_generation=doc["generation"], approved_by="owner", decision="GRANTED",
             at=rs.utc_now(), reason="specified cap", deltas={"full_starts": 1}))
    op._validate_ledger(doc)
    assert op.owner_stopped(doc) and len(doc["grants"]) == 3
    args = dict(reservation_id="next", cause_id="same", level="FULL", active_seconds=10, test_seconds=8)
    op._expect_fail(step, doc, op.reserve_validation, **args)
    step(doc, op.end_owner_pause)
    step(doc, op.reserve_validation, **args)
    step(doc, op.record_write_intent, reservation_id="next", intent_id="next", paths=["sample"], backup_sha256="d"*64)
    assert doc["causes"]["same"]["attempts"] == 3
    op._validate_ledger(doc)


def allocation():
    op._expect_fail(task, binding=True, units=[dict(id="wrong", active_seconds=600, local_test_seconds=600)])
    protected = task(binding=True, units=[dict(id="open", active_seconds=2310, local_test_seconds=420)])
    prior = op.evaluate_budget(protected)["free"]
    for purpose in ("final_candidate", "post_publication"):
        step(protected, op.reserve_validation, reservation_id=purpose, purpose=purpose, level="FULL",
             active_seconds=360, test_seconds=210)
        assert op._write_funded(protected, purpose)
        assert op.evaluate_budget(protected)["free"] == prior
        step(protected, op.cancel_reservation, reservation_id=purpose, reason="withdraw")
        assert op.evaluate_budget(protected)["free"] == prior
    cap = dict(id="work", active_seconds=1000, local_test_seconds=420, local_starts=10, full_starts=3)
    split = task(binding=True, units=[cap])
    prior = op.evaluate_budget(split)["free"]
    for purpose in ("final_candidate", "post_publication"):
        fields = dict(reservation_id=purpose, purpose=purpose, level="FULL", active_seconds=210, test_seconds=210)
        op._expect_fail(step, split, op.reserve_validation, unit_id="work", **fields)
        step(split, op.reserve_validation, **fields)
        assert op.evaluate_budget(split)["free"] == prior
        for key in ("local_starts", "full_starts", "local_test_seconds"):
            op._expect_fail(step, split, op.assign_free, amounts={"work": {key: 1}})
        step(split, op.cancel_reservation, reservation_id=purpose, reason="withdraw")
        assert op.evaluate_budget(split)["free"] == prior
        assert op.unit_balance(split, "work")["local_test_seconds"] == 420
    gates = task(binding=True)
    free = op.evaluate_budget(gates)["free"]
    step(gates, op.reserve_validation, reservation_id="first", purpose="final_candidate", level="FULL",
         active_seconds=210, test_seconds=210)
    assert op.evaluate_budget(gates)["free"] == free
    step(gates, op.cancel_reservation, reservation_id="first", reason="stop")
    assert op.evaluate_budget(gates)["free"] == free
    doc = task(binding=True, protected_reserve=dict(active_seconds=180, local_test_seconds=120,
                                                    local_starts=2, full_starts=2))
    step(doc, op.allocate_units, units=[dict(id="open", objective="verify", exit_condition="pass",
         local_test_seconds=540, active_seconds=1200, local_starts=4, full_starts=3)])
    original = op.evaluate_budget(doc)
    assert original["usable"]["local_test_seconds"] == 1080 and original["free"]["local_test_seconds"] == 540
    amount = {"open": {"local_test_seconds": 90}}
    args = dict(amounts=amount, event_id="fund", expected_generation=doc["generation"])
    op.assign_free(doc, **args)
    saved = copy.deepcopy(doc)
    op.assign_free(doc, **args)
    assert saved == doc and op.unit_balance(doc, "open")["local_test_seconds"] == 3*210
    op._expect_fail(step, doc, op.assign_free, amounts={"open": {"local_test_seconds": 451}})
    op._expect_fail(step, doc, op.reserve_validation, reservation_id="steal", purpose="handoff",
                    level="FULL", active_seconds=1, test_seconds=1)
    for n in range(3):
        step(doc, op.reserve_validation, reservation_id=f"test{n}", unit_id="open", level="FULL",
             active_seconds=210, test_seconds=210)
    step(doc, op.start_launch, reservation_id="test0", launch_id="test0", candidate_digest="b"*64)
    step(doc, op.complete_launch, launch_id="test0", outcome="PASS", report_sha256="a"*64,
         active_seconds_spent=120, test_seconds_spent=120)
    assert op.unit_balance(doc, "open")["local_test_seconds"] == 90
    step(doc, op.assign_free, amounts={"open": {"local_test_seconds": 10}})
    b = op.evaluate_budget(doc)
    assert b["reserved"]["local_test_seconds"] == 420 and b["free"]["local_test_seconds"] == 440
    assert b["limits"] == original["limits"] and b["protected_reserve"] == original["protected_reserve"]
    assert b["usage"]["local_test_seconds"] == 120 and not doc["grants"]
    step(doc, op.begin_owner_pause, reason="STOP")
    op._expect_fail(step, doc, op.assign_free, amounts=amount)
    op._validate_ledger(doc)


def reporting():
    with tempfile.TemporaryDirectory() as tmp:
        td = Path(tmp)
        progress = td / rs.PROGRESS_FILE
        for summary in (op.render_progress_md(task()), "# POSTEP-PL · fresh\n- Generation / Seq: 1\n- FULL starts: 3"):
            progress.write_text(summary)
            progress.chmod(0o600)
            op._expect_fail(op.save_ledger, td, task())
            assert not (td / op.LEDGER_FILE).exists()

    with tempfile.TemporaryDirectory() as tmp:
        op.save_ledger(Path(tmp), task())
        cmd = [sys.executable, "-IB", op.__file__, "chat-status", "--task-dir", tmp, "--writer", "writer",
               "--expected-generation", "1", "--activity", "testem", "--delivered", "receipt", "--opened", "a"]
        first = sp.run(cmd, check=True, capture_output=True)
        assert first.stdout == sp.run(cmd, check=True, capture_output=True).stdout
        assert sp.run(cmd + ["--verified", "a"], capture_output=True).returncode == 1
        assert op.load_ledger(Path(tmp))["events"][-1]["detail"]["open"] == ["a"]
    doc = task()
    for now, opened, fixed, counts in [(0, [], [], [0, 0, 0]), (900, ["a", "a"], [], [1, 1, 0]),
                                        (1800, [], [], [1, 0, 0]), (2700, [], ["a"], [0, 0, 1]),
                                        (3600, ["a"], [], [1, 0, 0])]:
        doc = json.loads(json.dumps(doc))
        state = op.chat_status(doc, now=now, opened=opened, verified=fixed, activity="długim testem")
        assert len(state["message"].splitlines()) >= 4 and state["due"] and state["counts"] == counts and state["next"] == now+900
        assert ("Ponownie" in state["message"]) == (now == 3600)
        step(doc, op._append_event, op="chat_delivery", detail=state)
        assert not op.chat_status(doc, now=now+899, opened=[], verified=[], activity="testem")["due"]


def run():
    with tempfile.TemporaryDirectory() as tmp:
        repair(Path(tmp))
        recovery(Path(tmp)/"checkpoint")
        independence(Path(tmp)/"tasks")
    legacy()
    allocation()
    reporting()


def recovery(tmp):
    from review_state_tests import Harness, _git, _temp_cwd, _run_cli
    import test_cycle
    from types import SimpleNamespace
    h = Harness(tmp)
    repo = h.repo
    assert h.init(client="codex", writer="writer", risk="HIGH")[0] == 0
    td = h.state_dir()
    with _temp_cwd(repo):
        doc = op.new_ledger(binding=True, task_id=td.name, size="SMALL", risk="HIGH", client="codex", writer_id="writer",
                            base_commit=h.base_commit, base_tree=h.base_tree, start_clock=True)
        op.save_ledger(td, doc)
        writer = "writer"
        def command(name, **args):
            return cp.execute(SimpleNamespace(cmd=name, task_dir=str(td), writer=writer, source=None, **args))

        def git(*args):
            return _git(repo, h.git_env, *args).stdout

        def snap(**kw):
            return command("checkpoint", include=["loose"], **kw)["checkpoint"]

        old = task()
        for i in range(4):
            step(old, op.record_cause_attempt, cause_id="unchanged", resolved=False)
        step(old, op.begin_owner_pause, reason="STOP")
        previous = tmp / "inactive"
        previous.mkdir(mode=0o700)
        op.save_ledger(previous, old)
        original = (previous / op.LEDGER_FILE).read_bytes()
        with cp.exclusive(repo, previous):
            op._expect_fail(snap)
        git_dir = repo / ".git"
        busy = git_dir / "index.lock"
        busy.touch()
        op._expect_fail(snap)
        busy.unlink()
        file = repo / "app.txt"
        extra = repo / "loose"
        extra.write_bytes(b"old")
        old_record, _ = cp._working(repo, "loose")
        stage = rs._open_dir_nofollow(previous)
        try:
            target = [0o600, cp._put(stage, b"own replacement")]
            cp._replace(repo, "new/sub/entry", None, target, stage)
            assert (repo / "new/sub/entry").read_bytes() == b"own replacement"
            cp._replace(repo, "new/sub/entry", target, None, stage)
            inspected = cp._working
            def race_after_read(*args):
                result = inspected(*args)
                extra.write_bytes(b"concurrent bytes")
                return result
            with patch.object(cp, "_working", race_after_read):
                op._expect_fail(cp._replace, repo, "loose", old_record, target, stage)
            assert extra.read_bytes() == b"own replacement"
            op._expect_fail(cp.verify_exchanges, stage)
            def retry_conflict():
                with cp.exclusive(repo, previous):
                    raise AssertionError("unresolved exchange")
            op._expect_fail(retry_conflict)
            assert any(p.read_bytes() == b"concurrent bytes" for p in previous.glob("displaced-*"))
        finally:
            os.close(stage)
        partial = repo / "docs/tests.md"
        partial.write_bytes(b"index")
        git("add", "docs/tests.md")
        partial.write_bytes(b"work")
        partial.chmod(0o600)
        extra.write_bytes(b"private")
        planned = cp.image(repo)
        changed = rs.sha256_bytes(b"broken")
        planned["work"]["docs/tests.md"][1] = changed
        planned["work"]["loose"][1] = rs.sha256_bytes(b"overwritten")
        oid = rs._blob_oid_bytes(b"broken", "sha256")
        planned["index"]["docs/tests.md"][1] = oid
        # The coordinator binds one predicted result for the whole correction.
        planned["digest"] = cp.fingerprint(planned)
        prediction = tmp / "predicted"
        prediction.write_bytes(rs.canonical_json_bytes(planned))
        prediction.chmod(0o600)
        expected = rs.sha256_bytes(prediction.read_bytes())
        good = snap(planned_digest=expected, planned_image=str(prediction))
        partial.write_bytes(b"broken")
        git("add", "docs/tests.md")
        other = repo / "independent"
        other.write_bytes(b"foreign")
        command("restore", before=expected, after=good, paths=["docs/tests.md", "loose"])
        assert partial.read_bytes() == b"work" and git("show", ":docs/tests.md") == b"index"
        assert other.read_bytes() == b"foreign" and extra.read_bytes() == b"private"
        other.unlink()
        partial.write_bytes(b"broken")
        git("add", "docs/tests.md")
        extra.write_bytes(b"overwritten")
        bad = snap()
        assert bad == rs.sha256_bytes(rs.canonical_json_bytes(planned))
        foreign = repo / "other"
        foreign.write_bytes(b"independent")
        restore = dict(before=bad, after=good, paths=["docs/tests.md", "loose"])
        extra.write_bytes(b"concurrent")
        op._expect_fail(command, "restore", **restore)
        assert extra.read_bytes() == b"concurrent"
        extra.write_bytes(b"overwritten")
        def interrupt(*args, **kw):
            raise InterruptedError()
        with patch.object(cp, "update_index", interrupt):
            op._expect_fail(command, "restore", **restore)
            op._expect_fail(command, "restore", **restore)
        original_link = os.link
        def crash(src, dst, *args, **kw):
            original_link(src, dst, *args, **kw)
            if Path(dst).name == "index.lock":
                os._exit(73)
        pid = os.fork()
        if not pid:
            with patch.object(os, "link", crash):
                command("restore", **restore)
            os._exit(74)
        assert os.waitpid(pid, 0)[1] == 73 << 8 and busy.exists()
        def foreign_entry():
            with cp.exclusive(repo, previous):
                raise AssertionError("foreign lock released")
        op._expect_fail(foreign_entry)
        assert busy.exists()
        snap()
        assert not busy.exists() and git("show", ":docs/tests.md") == b"broken"

        def race(src, dst, *args, **kwargs):
            if Path(dst).name == "index.lock":
                git("update-index", "--add", "--cacheinfo", "100644", git("rev-parse", "HEAD:app.txt").decode().strip(),
                    "docs/tests.md")
            return original_link(src, dst, *args, **kwargs)
        with patch.object(os, "link", race):
            op._expect_fail(command, "restore", **restore)
        assert git("show", ":docs/tests.md") == b"base\n"
        git("update-index", "--cacheinfo", "100644", oid, "docs/tests.md")
        command("restore", **restore)
        op._expect_fail(command, "restore", before=good, after=bad, paths=restore["paths"])
        assert git("show", ":docs/tests.md") == b"index" and partial.read_bytes() == b"work"
        assert partial.stat().st_mode & 0o777 == 0o600 and extra.read_bytes() == b"private"
        assert foreign.read_bytes() == b"independent"
        foreign.unlink()
        extra.unlink()
        git("restore", "--source=HEAD", "--staged", "--worktree", "docs/tests.md")
        file.write_bytes(b"broken("*180000)
        file.chmod(0o600)
        executable = repo / "scripts/check.sh"
        executable.chmod(0o750)
        git("add", "app.txt", "scripts/check.sh")
        before = snap()
        old_bytes = file.read_bytes()
        isolated = tmp / "private"
        shutil.copytree(repo, isolated)
        (isolated / "app.txt").write_bytes(b"corrected")
        (isolated / "app.txt").chmod(0o644)
        executable_copy = isolated / "scripts/repaired.sh"
        executable_copy.write_bytes(b"#!/bin/sh\nexit 0\n")
        executable_copy.chmod(0o750)
        _git(isolated, h.git_env, "add", "app.txt", "scripts/repaired.sh")
        after = cp.execute(SimpleNamespace(cmd="checkpoint", task_dir=str(td), writer="writer",
                                           source=str(isolated)))["checkpoint"]
        assert snap() == before and len(old_bytes) > 1024**2
        step(doc, op.reserve_validation, reservation_id="edit", cause_id="compile", level="FULL",
             active_seconds=100, test_seconds=90)
        op.save_ledger(td, doc)
        test_cycle.announce(td, "writer", "edit", ["app.txt", "scripts/repaired.sh"], doc["generation"])
        doc = op.load_ledger(td)
        step(doc, op.begin_owner_pause, reason="await transfer")
        doc["events"][-1]["detail"]["transfer"] = "edit"
        op.save_ledger(td, doc)
        terms = dict(before=before, after=after, edit="edit", cause="compile", base=h.base_commit, approval="once")
        step(doc, op.request_extension, request_id="extra", completed_ids=[], remaining_ids=["work"],
             reason="explicit resource cap", state_dir="/private", minimum_deltas={"full_starts": 1})
        step(doc, op.apply_owner_grant, grant=dict(task_id=td.name, grant_id="fund", request_id="extra",
             issued_at_generation=doc["generation"], approved_by="owner", decision="GRANTED",
             at=rs.utc_now(), reason="specified cap", deltas={"full_starts": 1}))
        op.save_ledger(td, doc)
        assert op.transfer_wait(doc) == "edit"
        op._expect_fail(step, doc, op.end_owner_pause)
        op._expect_fail(command, "apply-transfer", **terms)
        op._expect_fail(command, "transfer-consent", **terms, expected_generation=1)
        (isolated / "scripts/check.sh").chmod(0o700)
        extra_mode = cp.execute(SimpleNamespace(cmd="checkpoint", task_dir=str(td), writer="writer",
                                                source=str(isolated)))["checkpoint"]
        (isolated / "scripts/check.sh").chmod(0o750)
        op._expect_fail(command, "transfer-consent", **dict(terms, after=extra_mode), expected_generation=doc["generation"])
        assert not op.transfer_event(op.load_ledger(td), "edit")
        status = op.chat_status(doc, now=0, opened=["compile"], verified=[], activity="przeniesieniem")
        step(doc, op._append_event, op="chat_delivery", detail=status)
        op.save_ledger(td, doc)
        release = ["handoff", "--task", td.name, "--phase", "release", "--client", "codex", "--writer", writer,
                   "--to-client", "antigravity", "--expected-generation", "1", "--ledger-generation", str(doc["generation"])]
        assert _run_cli(h.env, *release)[0] == 0
        writer = "successor"
        claim = ["handoff", "--task", td.name, "--phase", "claim", "--client", "antigravity", "--writer", writer,
                 "--expected-generation", "2", "--ledger-generation", str(op.load_ledger(td)["generation"])]
        assert _run_cli(h.env, *claim)[0] == 0
        doc = op.load_ledger(td)
        assert op.chat_status(doc, now=900, opened=[], verified=["compile"], activity="testem")["counts"] == [0, 0, 1]
        assert op.transfer_wait(doc) == "edit"
        original_terms = dict(terms, approval="withdrawn")
        command("transfer-consent", **original_terms, expected_generation=doc["generation"])
        command("revoke-transfer", **original_terms, expected_generation=op.load_ledger(td)["generation"])
        doc = op.load_ledger(td)
        assert op.transfer_wait(doc) == "edit" and op.owner_stopped(doc)
        op._expect_fail(command, "transfer-consent", **original_terms, expected_generation=doc["generation"])
        command("transfer-consent", **terms, expected_generation=doc["generation"])
        op._expect_fail(command, "apply-transfer", **original_terms)
        frozen = dict(reservation_id="edit", candidate_id="edit", tree_oid="a"*64, candidate_digest=cp.image(isolated)["digest"])
        op._expect_fail(step, op.load_ledger(td), op.record_frozen_candidate, **frozen)
        assert test_cycle.resume_state(td, writer, "") == "APPLY_TRANSFER"
        for key in ("base", "after", "approval", "cause"):
            op._expect_fail(command, "apply-transfer", **dict(terms, **{key: "c"*64 if key != "after" else before}))
        real_replace = cp._replace
        def stop_during(*args):
            real_replace(*args)
            current = op.load_ledger(td)
            step(current, op.begin_owner_pause, reason="STOP")
            op.save_ledger(td, current)
        with patch.object(cp, "_replace", stop_during):
            op._expect_fail(command, "apply-transfer", **terms)
        assert file.read_bytes() == b"corrected" and git("show", ":app.txt") == old_bytes
        doc = op.load_ledger(td)
        assert op.owner_stopped(doc)
        op._expect_fail(command, "resume-transfer", **terms)
        step(doc, op.end_owner_pause)
        op.save_ledger(td, doc)
        with patch.object(cp, "update_index", interrupt):
            op._expect_fail(command, "resume-transfer", **terms)
        assert test_cycle.resume_state(td, writer, "") == "RESUME_TRANSFER"
        result = command("resume-transfer", **terms)
        assert test_cycle.resume_state(td, writer, "") == "FREEZE_AND_EXECUTE"
        finished = op.load_ledger(td)
        op._expect_fail(step, finished, op.record_frozen_candidate, **dict(frozen, candidate_digest="b"*64))
        step(finished, op.record_frozen_candidate, **dict(frozen, tree_oid=rs.capture_index_tree(repo, "sha256")))
        op._validate_ledger(finished)
        assert cp.image(repo)["digest"] == result["digest"] and not cp.changed(cp.image(repo), cp.image(isolated))
        assert (repo / "scripts/repaired.sh").stat().st_mode & 0o777 == 0o750
        assert executable.stat().st_mode & 0o777 == 0o750 and file.stat().st_mode & 0o777 == 0o644
        op._expect_fail(command, "apply-transfer", **terms)
        op._expect_fail(command, "resume-transfer", **terms)
        assert [e["op"] for e in op.load_ledger(td)["events"] if e["op"].startswith("transfer_")] == [
            "transfer_consent", "transfer_revoke", "transfer_consent", "transfer_start", "transfer_done"]
        assert original == (previous / op.LEDGER_FILE).read_bytes() and op.owner_stopped(op.load_ledger(previous))


def independence(tmp):
    from review_state_tests import Harness, _run_cli
    h = Harness(tmp)
    def create(name):
        assert h.init(task=name, risk="HIGH", client="codex", writer="writer")[0] == 0
        ledger = op.new_ledger(task_id=name, size="SMALL", risk="HIGH", client="codex", writer_id="writer",
                               base_commit=h.base_commit, base_tree=h.base_tree)
        op.save_ledger(h.state_dir(name), ledger)
        return ledger

    a = create("inactive")
    for n in range(4):
        step(a, op.record_cause_attempt, cause_id="compile", resolved=False, note=f"approach {n}")
    from review_state_tests import _temp_cwd
    from types import SimpleNamespace
    import test_cycle
    td = h.state_dir("inactive")
    step(a, op.reserve_validation, reservation_id="intent", level="FULL", cause_id="compile",
         active_seconds=100, test_seconds=90)
    op.save_ledger(td, a)
    with _temp_cwd(h.repo):
        test_cycle.announce(td, "writer", "intent", ["app.txt"], a["generation"])
        a = op.load_ledger(td)
        suspend = SimpleNamespace(cmd="suspend-edit", task_dir=str(td), writer="writer")
        op._expect_fail(cp.execute, suspend)
        step(a, op.begin_owner_pause, reason="STOP")
        op.save_ledger(td, a)
        with cp.exclusive(h.repo, td):
            op._expect_fail(cp.execute, suspend)
        with patch.object(cp, "settle", side_effect=OSError("interrupted release")):
            op._expect_fail(cp.execute, suspend)
        a = op.load_ledger(td)
        assert op.suspended_edit(a) and op.owner_stopped(a)
        assert cp.execute(suspend)["paused"] and op.load_ledger(td) == a
    files = {f: f.read_bytes() for f in td.rglob("*") if f.is_file()}
    b = create("independent")
    assert not b["causes"] and not b["paused"] and not b["usage"]["full_starts"]
    fresh = h.state_dir("independent")
    with cp.exclusive(h.repo, fresh):
        denied = tmp / "non-executable"
        denied.write_bytes(b"synthetic")
        denied.chmod(0o600)
        try:
            sp.run([str(denied)], check=True)
        except PermissionError as error:
            assert error.errno == 13
        else:
            raise AssertionError("environment denial missing")
    close = ["close", "--task", "independent", "--expected-generation", "1",
             "--ledger-generation", str(b["generation"]), "--writer", "writer",
             "--client", "codex", "--confirm-completed"]
    # Crash after saving settlement and before dropping the checkout marker.
    from review_state_tests import _git
    path = h.repo / "app.txt"
    original = path.read_bytes()
    with cp.exclusive(h.repo, fresh) as guard:
        cp.claim(*guard)
        path.write_bytes(b"independent change")
        _git(h.repo, h.git_env, "add", "app.txt")
    assert _run_cli(h.env, *close)[0] == 1 and not op.load_ledger(fresh)["closed"]
    with _temp_cwd(h.repo):
        assert test_cycle.resume_state(fresh, "writer", "READY") == "READY"
    assert op.load_ledger(fresh) == b
    rc, result = _run_cli(h.env, *close)
    assert rc == 0 and op.load_ledger(fresh)["closed"], result
    assert op.owner_stopped(op.load_ledger(td)) and all(f.read_bytes() == data for f, data in files.items())
    with _temp_cwd(h.repo):
        assert test_cycle.resume_state(td, "writer", "") == "BLOCKED_BEFORE_EDIT"
        step(a, op.end_owner_pause)
        op.save_ledger(td, a)
        other = cp.image(h.repo)
        op._expect_fail(test_cycle.resume_state, td, "writer", "")
        op._expect_fail(test_cycle.run_cycle, td, "writer", "intent")
        assert op.load_ledger(td) == a and cp.image(h.repo) == other
        # Only the synthetic second writer restores its bytes and mode.
        with cp.exclusive(h.repo, fresh):
            path.write_bytes(original)
            _git(h.repo, h.git_env, "add", "app.txt")
            mode = path.stat().st_mode & 0o777
            path.chmod(mode ^ 0o020)
        op._expect_fail(test_cycle.resume_state, td, "writer", "")
        path.chmod(mode)
        assert test_cycle.resume_state(td, "writer", "") == "AWAIT_EDIT"
        resumed = op.load_ledger(td)
        assert not op.suspended_edit(resumed) and resumed["generation"] == a["generation"] + 1
        assert test_cycle.resume_state(td, "writer", "") == "AWAIT_EDIT" and op.load_ledger(td) == resumed
        with cp.exclusive(h.repo, td) as (fd, token):
            assert rs._read_private_file_dirfd(fd, cp.OWNER) == token
