"""Git index and working-file checkpoints for task_ops. No commits or remotes."""
from contextlib import contextmanager
import ctypes
import subprocess as sp
import fcntl
import hashlib
import os
from pathlib import Path
import stat
import tempfile

import review_state as rs
import task_ops as ops

OWNER = "revolution-drive-edit"
MAX_BLOB = 64 << 20


@contextmanager
def exclusive(repo, task):
    """Serialize coordinators across task directories. A pending edit spans short CLI calls."""
    info = rs.inspect_repo(str(repo))
    root = Path(info["git_dir"])
    fd = rs._open_dir_nofollow(root)
    try:
        fcntl.flock(fd, fcntl.LOCK_EX | fcntl.LOCK_NB)
        token = owner_token(task)
        # A dangling symlink or an unreadable marker is uncertainty, never availability.
        if OWNER in os.listdir(fd):
            rs.require(rs._read_private_file_dirfd(fd, OWNER) == token, "another checkout operation is pending")
        if task.exists():
            source = rs._open_dir_nofollow(task)
            try:
                verify_exchanges(source)
                if "checkpoints" in os.listdir(source):
                    store = rs._open_sub_dir_nofollow(source, "checkpoints")
                    try:
                        verify_exchanges(store)
                    finally:
                        os.close(store)
            finally:
                os.close(source)
        _recover_lock(root, fd, token)
        rs.require("index.lock" not in os.listdir(fd), "index locked")
        rs.check_no_unfinished_ops(root)
        yield fd, token
    finally:
        os.close(fd)


def claim(fd, token):
    if OWNER not in os.listdir(fd):
        rs._atomic_write_dirfd(fd, OWNER, token, allow_replace=False)


def settle(fd, token):
    if OWNER in os.listdir(fd):
        rs.require(rs._read_private_file_dirfd(fd, OWNER) == token, "checkout owner changed")
        os.unlink(OWNER, dir_fd=fd)
        os.fsync(fd)


def reconcile_marker(task, writer, guard):
    import test_cycle
    current, _ = test_cycle._state(task, writer)
    if not ops.outstanding(current) and not any(l["status"] == "running" for l in current["launches"].values()):
        settle(*guard)


def _put(fd, data):
    key = rs.sha256_bytes(data)
    if key not in os.listdir(fd):
        rs._atomic_write_dirfd(fd, key, data, allow_replace=False)
    rs.require(_get(fd, key) == data, "checkpoint storage mismatch")
    return key


def _get(fd, key):
    rs.validate_oid(key, "sha256", "private object")
    data = rs._read_private_file_dirfd(fd, key, MAX_BLOB)
    rs.require(rs.sha256_bytes(data) == key, "damaged checkpoint")
    return data


def _working(repo, name):
    item = ops._inspect_repo_file_nofollow(repo, name, {}, capture=True)
    rs.require(not item.get("unsupported"), "unsupported checkpoint file")
    if not item["exists"]:
        return None, None
    st = (repo / name).lstat()
    rs.require(stat.S_ISREG(st.st_mode) and st.st_uid == os.getuid() and st.st_nlink == 1
               and not (st.st_mode & 0o7000), "ambiguous file ownership or mode")
    return [stat.S_IMODE(st.st_mode), item["sha256"]], bytes.fromhex(item["data_hex"])


def image(repo, fd=None, include=()):
    """Capture a complete Git index map and independent nonignored working bytes."""
    info = rs.inspect_repo(str(repo))
    index, conflicts = ops._git_index_map(repo)
    rs.require(not conflicts and all(m in ops.ALLOWED_FILE_MODES for m, _ in index.values()), "unsafe index")
    raw = rs.git_bytes(repo, "ls-files", "-s", "-z")
    names = rs.git_bytes(repo, "ls-files", "-co", "--exclude-standard", "-z")
    rs.require(all(row.startswith(b"H ") for row in rs.git_bytes(repo, "ls-files", "-v", "-z").split(b"\0")
                   if row), "unsupported index flag")
    work = {}
    for name in sorted(set(names.split(b"\0")) - {b""}):
        path = ops._validate_manifest_rel_path(name.decode())
        item, data = _working(repo, path)
        if item is None:
            continue
        work[path] = item
        if fd is not None and (path in index or path in include):
            _put(fd, data)
    if fd is not None:
        for _, oid in set(index.values()):
            data = rs.git_bytes(repo, "cat-file", "blob", oid)
            rs.require(rs._blob_oid_bytes(data, info["object_format"]) == oid, "corrupt index blob")
            if oid not in os.listdir(fd):
                rs._atomic_write_dirfd(fd, oid, data, allow_replace=False)
            rs.require(rs._read_private_file_dirfd(fd, oid, MAX_BLOB) == data, "damaged index backup")
    rs.require(raw == rs.git_bytes(repo, "ls-files", "-s", "-z") and info == rs.inspect_repo(str(repo)),
               "Git drift during checkpoint")
    doc = dict(info=info, index={k: list(v) for k, v in index.items()}, work=work)
    return dict(doc, digest=fingerprint(doc))


def fingerprint(doc):
    raw = b"".join(f"{mode} {oid} 0\t{name}\0".encode() for name, (mode, oid) in sorted(doc["index"].items()))
    digest = hashlib.sha256(raw)
    for name in sorted(doc["index"].keys() | doc["work"].keys()):
        digest.update(name.encode() + b"\0")
        if name in doc["work"]:
            mode, sha = doc["work"][name]
            digest.update(str(mode & 0o111).encode() + bytes.fromhex(sha))
        else:
            digest.update(b"deleted")
    return digest.hexdigest()


def capture(repo, fd, include=()):
    doc = image(repo, fd, include)
    rs.require(doc == image(repo), "checkout changed during checkpoint")
    return _put(fd, rs.canonical_json_bytes(doc))


def changed(a, b):
    return {p for side in ("work", "index") for p in a[side].keys() | b[side].keys()
            if a[side].get(p) != b[side].get(p)}


def verify_exchanges(fd, only=None):
    """Retain the name and expected displaced bytes even across a crash inside renameat2."""
    for entry in ([only] if only else os.listdir(fd)):
        if not entry.startswith("exchange-"):
            continue
        record = rs.strict_json_loads(rs._read_private_file_dirfd(fd, entry))
        name = ops._validate_manifest_rel_path(record["path"])
        saved = "displaced-" + entry[len("exchange-"):]
        expected = record["old"]
        try:
            st = os.stat(saved, dir_fd=fd, follow_symlinks=False)
        except FileNotFoundError:
            # An interrupted removal may not yet have moved the original inode.
            rs.require(record["staged"] is None and _working(Path(record["repo"]), name)[0] == expected,
                       f"missing displaced file for {name}")
            # A crash before a removal left the original intact. Keep its unused preparation separate.
            os.rename(entry, "unused-" + entry, src_dir_fd=fd, dst_dir_fd=fd)
            os.fsync(fd)
            continue
        if st.st_ino == record["staged"]:
            continue  # the pre-exchange temporary is still in place
        conflict = f"concurrent edit in {name} retained as {saved}"
        rs.require(stat.S_ISREG(st.st_mode) and st.st_nlink == 1 and stat.S_IMODE(st.st_mode) == expected[0],
                   conflict)
        with os.fdopen(os.open(saved, os.O_RDONLY | os.O_NOFOLLOW, dir_fd=fd), "rb") as stream:
            rs.require(rs.sha256_bytes(stream.read(MAX_BLOB+1)) == expected[1], conflict)


def _replace(repo, name, old, target, fd):
    """Linux atomic exchange leaves the destination either old or new on interruption."""
    path = repo / name
    ops._validate_manifest_rel_path(name)
    parent = rs._open_dir_nofollow(repo)
    try:
        for part in Path(name).parts[:-1]:
            flags = os.O_DIRECTORY | os.O_NOFOLLOW | os.O_RDONLY
            try:
                child = os.open(part, flags, dir_fd=parent)
            except FileNotFoundError:
                rs.require(target and old is None, "missing parent for existing path")
                os.mkdir(part, mode=0o700, dir_fd=parent)
                os.fsync(parent)
                child = os.open(part, flags, dir_fd=parent)
            os.close(parent)
            parent = child
        # Keep the displaced inode private, including changes via an already open descriptor.
        displaced = "displaced-" + os.urandom(16).hex()
        if target:
            data = _get(fd, target[1])
            rs._atomic_write_dirfd(fd, displaced, data, allow_replace=False)
            os.chmod(displaced, target[0], dir_fd=fd, follow_symlinks=False)
        if old:
            staged = os.stat(displaced, dir_fd=fd, follow_symlinks=False).st_ino if target else None
            record = dict(repo=str(repo), path=name, old=old, staged=staged)
            journal = "exchange-" + displaced[len("displaced-"):]
            rs._atomic_write_dirfd(fd, journal,
                                   rs.canonical_json_bytes(record), allow_replace=False)
        rs.require(_working(repo, name)[0] == old, "foreign working edit")
        swap = ctypes.CDLL(None, use_errno=True).renameat2
        if target:
            rc = swap(fd, displaced.encode(), parent, os.fsencode(path.name), 2 if old else 1)
        else:
            rc = swap(parent, os.fsencode(path.name), fd, displaced.encode(), 1)
        if rc:
            raise OSError(ctypes.get_errno(), "atomic checkpoint exchange failed")
        os.fsync(parent)
        os.fsync(fd)
        if old:
            verify_exchanges(fd, journal)
    finally:
        os.close(parent)


def owner_token(task):
    return rs.sha256_bytes(os.fsencode(task.resolve())).encode()


JOURNAL = "revolution-drive-index"


def _recover_lock(root, fd, token):
    """Only retire the extra link to our exact staged inode under exclusive ownership."""
    if JOURNAL not in os.listdir(fd):
        return
    record = rs.strict_json_loads(rs._read_private_file_dirfd(fd, JOURNAL))
    name = record["stage"]
    rs.require(record["owner"] == token.decode() and name.startswith("tmp")
               and Path(name).name == name, "foreign index transaction")
    stage = root / name
    staged, lock, index = stage / "index", root / "index.lock", root / "index"
    rs.require(not stage.is_symlink() and not staged.is_symlink() and not index.is_symlink()
               and not lock.is_symlink(), "uncertain index path")
    if "index.lock" in os.listdir(fd):
        st = staged.stat()
        rs.require(lock.samefile(staged) and st.st_nlink == 2 and st.st_ino == record["inode"]
                   and rs.sha256_bytes(staged.read_bytes()) == record["digest"]
                   and rs.sha256_bytes(index.read_bytes()) == record["prior"], "unverified index lock")
        lock.unlink()
        os.fsync(fd)
    if staged.exists():
        rs.require(staged.stat().st_ino == record["inode"] and rs.sha256_bytes(staged.read_bytes()) == record["digest"],
                   "changed private staged index")
        staged.unlink()
        stage.rmdir()
    os.unlink(JOURNAL, dir_fd=fd)
    os.fsync(fd)


def update_index(repo, expected, records, check, task):
    """Build privately with Git, then compare and install under Git's index lock."""
    root = Path(rs.inspect_repo(str(repo))["git_dir"])
    index = root / "index"
    rs.require(index.is_file() and not index.is_symlink(), "invalid index")
    raw = index.read_bytes()
    rs.require(ops._git_index_map(repo) == (expected, []), "index changed before update")
    with tempfile.TemporaryDirectory(dir=root) as tmp:
        staged = Path(tmp) / "index"
        staged.write_bytes(raw)
        staged.chmod(0o600)
        sp.run(["git", "-c", "core.hooksPath=/dev/null", "-c", "core.fsmonitor=false",
                "update-index", "-z", "--index-info"], cwd=repo, input=records, check=True,
               env=dict(rs._git_env(), GIT_INDEX_FILE=str(staged)), capture_output=True, timeout=60)
        with staged.open("rb") as source:
            os.fsync(source.fileno())
        check()
        lock = root / "index.lock"
        directory = rs._open_dir_nofollow(root)
        try:
            record = dict(owner=owner_token(task).decode(), stage=staged.parent.name,
                          inode=staged.stat().st_ino, prior=rs.sha256_bytes(raw),
                          digest=rs.sha256_bytes(staged.read_bytes()))
            rs._atomic_write_dirfd(directory, JOURNAL, rs.canonical_json_bytes(record), allow_replace=False)
            try:
                os.link(staged, lock)
                try:
                    rs.require(index.read_bytes() == raw and lock.samefile(staged), "concurrent index change")
                    os.replace(lock, index)
                    os.fsync(directory)
                finally:
                    if lock.exists() and not lock.is_symlink() and lock.samefile(staged):
                        lock.unlink()
            finally:
                os.unlink(JOURNAL, dir_fd=directory)
                os.fsync(directory)
        finally:
            os.close(directory)


def verify_target(doc, fd):
    rs.require(doc["index"].keys() == doc["work"].keys(), "target has untracked or missing files")
    for path, (mode, oid) in doc["index"].items():
        bits, sha = doc["work"][path]
        data = _get(fd, sha)
        rs.require(mode == ("100755" if bits & 0o111 else "100644")
                   and rs._blob_oid_bytes(data, doc["info"]["object_format"]) == oid, "unstaged target")


def apply(repo, fd, before, after, *, task, transfer=False, check=lambda: None):
    """Complete only old or new states. Git updates the affected index entries atomically."""
    live = image(repo)
    paths = changed(before, after)
    rs.require(paths and live["info"] == before["info"] and before["info"]["head"] == after["info"]["head"]
               and before["info"]["object_format"] == after["info"]["object_format"], "changed base")
    if transfer:
        rs.require(changed(live, before) <= paths, "transfer inputs drifted")
    for name in paths:
        for side in ("work", "index"):
            rs.require(live[side].get(name) in (before[side].get(name), after[side].get(name)),
                       f"foreign {side} edit in {name}")
    updates = bytearray()
    for name in sorted(paths):
        ops._validate_manifest_rel_path(name)
        entry = after["index"].get(name)
        if live["index"].get(name) != entry:
            if entry:
                mode, oid = entry
                rs.validate_oid(oid, live["info"]["object_format"])
                data = rs._read_private_file_dirfd(fd, oid, MAX_BLOB)
                rs.require(mode in ops.ALLOWED_FILE_MODES and
                           rs.git_bytes(repo, "hash-object", "-w", "--stdin", input_bytes=data).decode().strip() == oid,
                           "wrong target blob")
            else:
                mode, oid = "0", "0" * len(live["info"]["head"])
            updates.extend(f"{mode} {oid}\t{name}\0".encode())
    for name in paths:
        if after["work"].get(name):
            _get(fd, after["work"][name][1])
    for name in sorted(paths):
        old, new = live["work"].get(name), after["work"].get(name)
        if old != new:
            check()
            _replace(repo, name, old, new, fd)
    check()
    verify_exchanges(fd)
    indexed = image(repo)
    rs.require(indexed["info"] == live["info"] and indexed["index"] == live["index"]
               and all(indexed["work"].get(p) == after["work"].get(p) for p in paths), "concurrent edit")
    if updates:
        update_index(repo, {k: tuple(v) for k, v in live["index"].items()}, bytes(updates), check, task)
    result = image(repo)
    rs.require(result["info"] == live["info"] and not paths.intersection(changed(result, after)),
               "recovery incomplete")
    if transfer:
        rs.require(not changed(result, after) and result["digest"] == after["digest"]
                   and rs.verify_index_matches_worktree(repo, Path(live["info"]["git_dir"]),
                                                        live["info"]["object_format"]) == after["digest"],
                   "transfer fingerprint mismatch")
    return result["digest"]


def transfer_status(task, ledger, edit, repo):
    event = ops.transfer_event(ledger, edit)
    if not event:
        return None
    if event["op"] != "transfer_done":
        return "RESUME_TRANSFER" if event["op"] == "transfer_start" else "APPLY_TRANSFER"
    with rs.open_task_context(task.parents[2], task.name) as (fd, location):
        store = rs._open_sub_dir_nofollow(fd, "checkpoints")
        try:
            target = rs.strict_json_loads(_get(store, event["detail"]["after"]), max_bytes=MAX_BLOB)
            live = image(repo)
            rs.require(location == task and not changed(live, target) and live["digest"] == target["digest"],
                       "transferred candidate drift")
        finally:
            os.close(store)
    return None


def _record_checkout(fd, ledger, kind, detail):
    gen = ledger["generation"]
    ops._append_event(ledger, op=kind, event_id=ops._auto_event(ledger, kind),
                      detail=detail, expected_generation=gen)
    ops._save_ledger_locked(fd, ledger, expected_on_disk_generation=gen)


def reclaim(repo, task, writer, ledger, review):
    import test_cycle
    pending = ops.suspended_edit(ledger)
    edit = pending["edit"]
    with exclusive(repo, task) as guard, rs.open_task_context(task.parents[2], task.name, write=True) as (fd, location):
        rs.require(location == task and rs.read_state_file(fd) == review and rs._linked(fd, review) == ledger
                   and rs.HANDOFF_TX not in os.listdir(fd), "reclaim drift")
        rs.require(rs.sha256_bytes(rs.canonical_json_bytes(image(repo))) == pending["image"]
                   and test_cycle._check_edit(task, edit, ledger["write_intents"][edit], repo,
                       test_cycle._identity(repo, review)) == "AWAIT_EDIT", "suspended checkout changed")
        if not ops._write_funded(ledger, edit):
            return "BLOCKED_BEFORE_EDIT"
        claim(*guard)
        _record_checkout(fd, ledger, "reclaim_edit", pending)
        return "AWAIT_EDIT"


def execute(args):
    repo, task = Path.cwd(), Path(args.task_dir)
    with exclusive(repo, task) as guard:
        return _execute(args, repo, task, guard)


def _execute(args, repo, task, guard):
    import test_cycle
    from contextlib import ExitStack
    with ExitStack() as locks:
        def acquire():
            return locks.enter_context(rs.open_task_context(task.parents[2], task.name, write=True))
        fd, location = acquire()
        ledger = rs.strict_json_loads(rs._read_private_file_dirfd(fd, ops.LEDGER_FILE))
        ops._validate_ledger(ledger)
        state = rs.read_state_file(fd)
        test_cycle._check_pair(task, args.writer, ledger, state)
        info = rs.inspect_repo(str(repo))
        rs.require(rs.HANDOFF_TX not in os.listdir(fd) and location == task and rs._linked(fd, state) == ledger and state["base_commit"] == info["head"]
                   and all(state[k] == info[k] for k in ("checkout_path", "git_dir", "git_common_dir",
                                                        "branch", "object_format")), "wrong original")
        store = rs._open_sub_dir_nofollow(fd, "checkpoints", create=True)
        try:
            if args.cmd == "suspend-edit":
                pending = ops.outstanding(ledger)
                rs.require(ops.owner_stopped(ledger) and len(pending) == 1 and not ops.transfer_wait(ledger)
                           and not any(l["status"] == "running" for l in ledger["launches"].values()),
                           "requires an idle owner stop")
                edit = next(iter(pending))
                snapshot = image(repo)
                rs.require(not ops.transfer_event(ledger, edit) and edit not in ledger["candidates"]
                           and test_cycle._check_edit(task, edit, ledger["write_intents"][edit], repo,
                               snapshot["digest"]) == "AWAIT_EDIT", "cannot release changed inputs")
                rs.require(snapshot["digest"] == test_cycle._identity(repo, state)
                           and snapshot == image(repo), "checkout changed during suspension")
                detail = dict(edit=edit, image=rs.sha256_bytes(rs.canonical_json_bytes(snapshot)))
                if ops.suspended_edit(ledger):
                    rs.require(ops.suspended_edit(ledger) == detail, "suspended checkout changed")
                else:
                    _record_checkout(fd, ledger, "suspend_edit", detail)
                settle(*guard)
                return dict(paused=True, suspended=edit, generation=ledger["generation"])
            if args.cmd == "checkpoint":
                source = Path(args.source) if args.source else repo
                key = capture(source, store, getattr(args, "include", ()))
                expected = getattr(args, "planned_digest", None)
                planned = getattr(args, "planned_image", None)
                if planned:
                    doc = rs.strict_json_loads(rs.read_private_input(planned), max_bytes=MAX_BLOB)
                    rs.require(doc["info"] == info and fingerprint(doc) == doc["digest"]
                               and rs.sha256_bytes(rs.canonical_json_bytes(doc)) == expected, "wrong planned image")
                    _put(store, rs.canonical_json_bytes(doc))
                if expected:
                    rs.validate_oid(expected, "sha256", "planned digest")
                    rs.require(source == repo and not ledger["paused"], "scope requires active original")
                    record = rs.canonical_json_bytes(dict(target=key, planned=expected, generation=ledger["generation"]))
                    rs._atomic_write_dirfd(store, "scope-" + expected, record, allow_replace=False)
                return dict(checkpoint=key)
            rs.require(not ops.suspended_edit(ledger), "reclaim original before writing")
            rs.require((not ledger["paused"] or args.cmd == "transfer-consent") and not any(l["status"] == "running" for l in ledger["launches"].values()),
                       "paused or running")
            before, after = [rs.strict_json_loads(_get(store, key), max_bytes=MAX_BLOB)
                             for key in (args.before, args.after)]
            rs.require(before["info"] == info, "wrong base")
            if args.cmd == "restore":
                rs.require(not any(ops.transfer_event(ledger, edit) for edit in ops.outstanding(ledger)),
                           "transfer requires its own recovery")
                receipt = rs.strict_json_loads(rs._read_private_file_dirfd(store, "scope-" + args.before))
                rs.require(after["info"] == info and changed(before, after) == set(args.paths)
                           and receipt["target"] == args.after and receipt["planned"] == args.before
                           and receipt["generation"] <= ledger["generation"], "restore only the planned task delta")
                return dict(digest=apply(repo, store, before, after, task=task))
            intent = ledger["write_intents"][args.edit]
            rs.require(args.edit not in ledger["candidates"] and intent["cause_id"] == args.cause
                       and changed(before, after) == set(intent["paths"]) and info["head"] == args.base
                       and before["digest"] != after["digest"] and after["info"]["head"] == args.base,
                       "transfer outside intent")
            verify_target(after, store)
            for name in intent["paths"]:
                parent = (repo / name).parent
                rs.require(parent.resolve() == parent and parent.is_dir()
                           and parent.stat().st_dev == os.fstat(store).st_dev and os.access(parent, os.W_OK | os.X_OK),
                           "prepare safe same-device destination directories before consent")
            git_delta = {p for p in before["index"].keys() | after["index"].keys()
                         if before["index"].get(p) != after["index"].get(p)}
            rs.require(git_delta == set(intent["paths"]), "transfer needs the exact staged path set")
            proof = rs.read_private_input(str(task / "evidence" / (args.edit + "-before.json")))
            rs.require(rs.sha256_bytes(proof) == intent["backup_sha256"] and
                       rs.strict_json_loads(proof)["digest"] == before["digest"], "wrong original checkpoint")
            for row in rs.strict_json_loads(proof).get("manifest", []):
                path = row["path"]
                staged = after["index"].get(path)
                actual = dict(exists=bool(staged), mode=staged[0] if staged else None,
                              sha256=after["work"][path][1] if staged else None,
                              index_oid=staged[1] if staged else None)
                rs.require(row["new"] == actual, "transfer conflicts with edit manifest")
            detail = dict(task=task.name, cause=args.cause, base=args.base, edit=args.edit, before=args.before,
                          digest=after["digest"],
                          after=args.after, approval=rs.validate_id(args.approval, "approval"))
            def save(kind):
                gen = ledger["generation"]
                ops._append_event(ledger, op=kind, event_id=ops._auto_event(ledger, kind + "-" + args.approval),
                                  detail=detail, expected_generation=gen)
                ops._save_ledger_locked(fd, ledger, expected_on_disk_generation=gen)
            events = [e for e in ledger["events"] if e["op"].startswith("transfer_")
                      and e["detail"]["approval"] == args.approval]
            wait = next((e for e in reversed(ledger["events"])
                         if e["op"] in ("pause_begin", "owner_stop", "resume_wait", "pause_end")), None)
            if args.cmd == "transfer-consent":
                rs.require(not events and image(repo) == before and ledger["paused"]
                           and wait and wait["op"] in ("pause_begin", "resume_wait")
                           and ops.transfer_wait(ledger) == args.edit and not ops.transfer_event(ledger, args.edit)
                           and ledger["generation"] == args.expected_generation, "stale or used permission")
                prior = ledger["generation"]
                ops.end_owner_pause(ledger, transfer=args.edit, event_id=ops._auto_event(ledger, "authorized-" + args.approval),
                                    expected_generation=prior)
                ops._append_event(ledger, op="transfer_consent", event_id=ops._auto_event(ledger, "consent-" + args.approval),
                                  detail=detail, expected_generation=ledger["generation"])
                ops._save_ledger_locked(fd, ledger, expected_on_disk_generation=prior)
                return dict(authorized=True)
            rs.require(events and all(e["detail"] == detail for e in events), "missing or changed permission")
            if args.cmd == "revoke-transfer":
                prior = ledger["generation"]
                rs.require(prior == args.expected_generation and len(events) == 1
                           and events[0]["op"] == "transfer_consent" and image(repo) == before,
                           "only untouched consent can be revoked")
                ops._append_event(ledger, op="transfer_revoke", event_id=ops._auto_event(ledger, "revoke-" + args.approval),
                                  detail=detail, expected_generation=prior)
                ops.begin_owner_pause(ledger, event_id=ops._auto_event(ledger, "await-" + args.approval),
                                      reason="replacement transfer decision", expected_generation=ledger["generation"])
                ledger["events"][-1]["detail"]["transfer"] = args.edit
                ops._save_ledger_locked(fd, ledger, expected_on_disk_generation=prior)
                return dict(paused=True, revoked=args.approval)
            if args.cmd == "apply-transfer":
                rs.require(len(events) == 1 and image(repo) == before
                           and ops._write_funded(ledger, args.edit), "stale or used permission")
                save("transfer_start")
            else:
                rs.require([e["op"] for e in events] == ["transfer_consent", "transfer_start"],
                           "no interrupted transfer")
            untouched = image(repo) == before
            claim(*guard)
            locks.close()
            def check():
                current = ops.load_ledger(task)
                if untouched and image(repo) == before:
                    rs.require(ops._write_funded(current, args.edit), "transfer funding expired")
                rs.require(not current["paused"] and not current["pending_handoff"] and not current["closed"]
                           and current["writer"] == ledger["writer"] and not (task / rs.HANDOFF_TX).exists()
                           and all(e["op"] in ("chat_delivery", "account_time")
                                   for e in current["events"][ledger["seq"]:]), "transfer paused or changed")
            check()
            digest = apply(repo, store, before, after, task=task, transfer=True, check=check)
            fd, location = acquire()
            latest = rs.strict_json_loads(rs._read_private_file_dirfd(fd, ops.LEDGER_FILE))
            rs.require(not latest["paused"] and latest["writer"] == ledger["writer"]
                       and all(e["op"] in ("chat_delivery", "account_time")
                               for e in latest["events"][ledger["seq"]:]), "reconcile interrupted transfer")
            ledger = latest
            save("transfer_done")
            return dict(digest=digest)
        finally:
            os.close(store)


COMMANDS = ("checkpoint", "suspend-edit", "restore", "transfer-consent", "revoke-transfer", "apply-transfer", "resume-transfer")


def arguments(sub):
    for name in COMMANDS:
        cli = sub.add_parser(name)
        cli.add_argument("--task-dir", required=True)
        cli.add_argument("--writer", required=True)
        if name == "suspend-edit":
            continue
        if name == "checkpoint":
            cli.add_argument("--planned-image", help="Private predicted image for interrupted aggregate edits")
            cli.add_argument("--include", nargs="*", default=(), help="Required safe untracked paths")
            cli.add_argument("--planned-digest", help="Pre-bind the expected aggregate result for rollback")
            cli.add_argument("--source", help="Private candidate checkout")
            continue
        cli.add_argument("--before", required=True)
        cli.add_argument("--after", required=True)
        if name == "restore":
            cli.add_argument("--paths", nargs="+", required=True)
            continue
        for key in ("approval", "cause", "base", "edit"):
            cli.add_argument("--" + key, required=True)
        if name in ("transfer-consent", "revoke-transfer"):
            cli.add_argument("--expected-generation", type=int, required=True)
