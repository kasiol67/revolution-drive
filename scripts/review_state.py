"""Portable local code-review state helper for Revolution Drive.

Implements the decision rules in docs/agent-reviews.md using Python's standard
library and local Git commands only. No network, remote operations, provider
SDKs, daemons, or arbitrary repository execution.

Exit codes:
  0  Completed valid command, or verified acceptance-eligible state.
  1  Validation, security, integrity, drift, conflict, or Git error.
  2  Valid state that is awaiting review, blocked, or not eligible for acceptance.
"""
from __future__ import annotations

import argparse
from contextlib import contextmanager
from datetime import datetime, timezone
import errno
import fcntl
import hashlib
import json
import os
from pathlib import Path
import re
import stat
import subprocess as sp
import sys
import tempfile

SCHEMA_VERSION = 1
SEED = 673103
TASK_ID_RE = re.compile(r"^[a-z0-9]+(?:-[a-z0-9]+)*$")
ID_RE = re.compile(r"^[A-Za-z0-9][A-Za-z0-9._:-]{0,95}$")
RECEIPT_ID_RE = re.compile(r"^[A-Za-z0-9][A-Za-z0-9._-]{0,95}$")
REPO_RE = re.compile(r"^[A-Za-z0-9_.-]+/[A-Za-z0-9_.-]+$")
UTC_RE = re.compile(r"^\d{4}-\d{2}-\d{2}T\d{2}:\d{2}:\d{2}Z$")

REVIEW_ROLES = ("security", "contract_review")
ALL_ROLES = frozenset(REVIEW_ROLES)
CLIENTS = ("codex", "antigravity")
RISK_ORDER = {"LOW": 0, "MEDIUM": 1, "HIGH": 2}
INCR_LIMITS = {"MEDIUM": 3, "HIGH": 2}
SCOPES = ("FULL", "INCREMENTAL")
SESSION_MODES = ("FRESH", "RESUME", "RESTORE")
VERDICTS = ("APPROVE", "VERIFIED", "CHANGES_REQUIRED", "BLOCKED")
FINDING_STATUSES = ("NEW", "OPEN", "RESOLVED", "REOPENED")
UNRESOLVED_STATUSES = frozenset({"NEW", "OPEN", "REOPENED"})
PURPOSES = ("review", "pre_edit_consultation")
REF_PREFIX = "refs/revolution-drive/reviews"
STATE_FILE = "review-state.json"
LEDGER_FILE = "task-ledger.json"
PAIR_FILE = "budget-pair.json"
PROGRESS_FILE = "POSTEP-PL.md"
LOCK_FILE = ".review-state.lock"
EVIDENCE_DIR = "evidence"

MAX_JSON_BYTES = 1024 * 1024
MAX_TASK_LEDGER_BYTES = 2 * 1024 * 1024
MAX_REVIEW_STATE_BYTES = 10 * 1024 * 1024
# Compact images take at most 10 + 2 MiB, leaving 4 MiB for the request, hashes and four refs.
MAX_HANDOFF_BYTES = 16 * 1024 * 1024
MAX_REPORT_BYTES = 16 * 1024 * 1024
MAX_DIFF_BYTES = 2 * 1024 * 1024
DEFAULT_LOCAL_RUN_LIMIT = 5
DEFAULT_ATTEMPT_LIMIT = 0  # Legacy counter field, no repair ceiling.
DEFAULT_TIME_LIMIT_MINUTES = 60

FORBIDDEN_GIT_ENV_PREFIXES = (
    "GIT_DIR",
    "GIT_WORK_TREE",
    "GIT_INDEX_FILE",
    "GIT_OBJECT_DIRECTORY",
    "GIT_ALTERNATE_OBJECT_DIRECTORIES",
    "GIT_COMMON_DIR",
    "GIT_NAMESPACE",
    "GIT_CONFIG",
    "GIT_EXTERNAL_DIFF",
    "GIT_EXEC_PATH",
    "GIT_SSH",
    "GIT_ASKPASS",
    "GIT_TEMPLATE_DIR",
    "GIT_REPLACE_REF_BASE",
    "GIT_NO_REPLACE_OBJECTS",
)

DANGEROUS_CONFIG_KEYS = frozenset({
    "core.fsmonitor",
    "core.hookspath",
    "core.sshcommand",
    "core.pager",
    "core.editor",
    "core.askpass",
    "core.alternaterefscommand",
    "diff.external",
    "include.path",
})

TOP_KEYS = frozenset({
    "schema_version",
    "task_id",
    "scope_description",
    "repository",
    "checkout_path",
    "git_dir",
    "git_common_dir",
    "object_format",
    "branch",
    "base_commit",
    "base_tree",
    "policy_id",
    "highest_risk",
    "risk_reason",
    "coordinator",
    "writer",
    "writer_history",
    "generation",
    "updated_at",
    "closed",
    "closed_at",
    "pending_handoff",
    "candidate",
    "published",
    "roles",
    "task_incremental_streak",
    "active_round",
    "rounds",
    "receipts",
    "findings",
    "counters",
    "refs",
})

ROLE_KEYS = frozenset({
    "last_full_tree",
    "last_full_policy_id",
    "last_full_risk",
    "last_reviewed_tree",
    "last_reviewed_policy_id",
    "last_reviewed_risk",
    "incremental_count",
    "last_verdict",
    "last_scope",
    "last_session_mode",
    "last_candidate_tree",
    "last_receipt_id",
    "prior_provider",
    "session_ref",
})

ATTESTATION_NOTICE = (
    "Local review state indexes machine facts and reviewer attestations only. "
    "It does not prove provider identity, remote GitHub state, or grant publication authority."
)

EXIT_OK = 0
EXIT_ERROR = 1
EXIT_NOT_ACCEPTED = 2


class ReviewError(ValueError):
    """Expected validation, integrity, security, drift, or Git error."""


class NotAcceptedError(Exception):
    """Valid state that is awaiting review, blocked, or ineligible for acceptance."""

    def __init__(self, payload: dict):
        super().__init__(payload.get("review_status", "not_accepted"))
        self.payload = payload


def require(condition: bool, message: str) -> None:
    if not condition:
        raise ReviewError(message)


def utc_now() -> str:
    return datetime.now(timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ")


def sha256_bytes(data: bytes) -> str:
    return hashlib.sha256(data).hexdigest()


def oid_length(object_format: str) -> int:
    if object_format == "sha256":
        return 64
    if object_format == "sha1":
        return 40
    raise ReviewError(f"unsupported object format: {object_format}")


def zero_oid(object_format: str) -> str:
    return "0" * oid_length(object_format)


def validate_oid(value: object, object_format: str, label: str = "object ID") -> str:
    require(isinstance(value, str), f"invalid {label}")
    expected = oid_length(object_format)
    require(bool(re.fullmatch(rf"[0-9a-f]{{{expected}}}", value)), f"invalid full {object_format} {label}")
    return value


def validate_task_id(task_id: object) -> str:
    require(isinstance(task_id, str) and 1 <= len(task_id) <= 64, "invalid task ID")
    require(bool(TASK_ID_RE.fullmatch(task_id)), "task ID must match lowercase alphanumeric hyphen segments")
    return task_id


def validate_role(role: object) -> str:
    require(isinstance(role, str) and role in ALL_ROLES, f"invalid review role: {role!r}")
    return role


class IntegrityVerifyError(Exception):
    """Integrity, drift, tamper, or environment mismatch discovered during verify (exit 1)."""

    def __init__(self, payload: dict):
        super().__init__(payload.get("review_status", "integrity_error"))
        self.payload = payload


def validate_receipt_id(value: object) -> str:
    require(isinstance(value, str) and bool(RECEIPT_ID_RE.fullmatch(value)), "invalid receipt_id")
    return value


def validate_id(value: object, label: str) -> str:
    require(isinstance(value, str) and bool(ID_RE.fullmatch(value)), f"invalid {label}")
    return value


def validate_nonempty_str(value: object, label: str, max_len: int = 512) -> str:
    require(isinstance(value, str) and 0 < len(value.strip()) <= max_len, f"invalid {label}")
    require("\x00" not in value, f"NUL byte in {label}")
    return value.strip()


def validate_int(value: object, label: str, minimum: int = 0) -> int:
    require(type(value) is int and value >= minimum, f"invalid {label}")
    return value


def validate_bool(value: object, label: str) -> bool:
    require(type(value) is bool, f"invalid {label}")
    return value


def validate_utc(value: object, label: str) -> str:
    require(isinstance(value, str) and bool(UTC_RE.fullmatch(value)), f"invalid UTC timestamp for {label}")
    return value


def validate_rel_evidence_path(rel: object) -> str:
    require(isinstance(rel, str) and bool(rel) and "\x00" not in rel and "\\" not in rel, "invalid evidence path")
    require(not rel.startswith("/") and not rel.endswith("/"), "evidence path must be relative file path")
    parts = rel.split("/")
    require(parts[0] == EVIDENCE_DIR and len(parts) >= 2, "evidence path must reside under evidence/")
    for part in parts:
        require(part not in ("", ".", ".."), "invalid path traversal in evidence path")
        require(bool(re.fullmatch(r"[A-Za-z0-9._-]+", part)), "unsafe character in evidence path")
    return rel


def strict_json_loads(raw: bytes | str, max_bytes: int = MAX_JSON_BYTES):
    if isinstance(raw, bytes):
        require(len(raw) <= max_bytes, "JSON input exceeds size limit")
        require(b"\x00" not in raw, "NUL byte in JSON input")
        try:
            text = raw.decode("utf-8")
        except UnicodeDecodeError as exc:
            raise ReviewError("invalid UTF-8 in JSON input") from exc
    else:
        require(len(raw.encode("utf-8")) <= max_bytes, "JSON input exceeds size limit")
        require("\x00" not in raw, "NUL byte in JSON input")
        text = raw

    def unique_pairs(pairs):
        out = {}
        for k, v in pairs:
            require(k not in out, f"duplicate JSON key: {k}")
            out[k] = v
        return out

    def reject_constant(token):
        raise ReviewError(f"non-finite JSON constant: {token}")

    try:
        return json.loads(text, object_pairs_hook=unique_pairs, parse_constant=reject_constant)
    except json.JSONDecodeError as exc:
        raise ReviewError(f"invalid JSON: {exc.msg}") from None


def canonical_json_bytes(obj) -> bytes:
    return (json.dumps(obj, sort_keys=True, indent=2, ensure_ascii=True, allow_nan=False) + "\n").encode("utf-8")


# ---------------------------------------------------------------------------
# Filesystem & OS privacy helpers
# ---------------------------------------------------------------------------


def check_env_clean() -> None:
    for key in os.environ:
        for prefix in FORBIDDEN_GIT_ENV_PREFIXES:
            if key == prefix or key.startswith(prefix + "_"):
                raise ReviewError(f"forbidden Git environment override: {key}")


def _check_ancestor_permissions(path: Path) -> None:
    current = path
    while True:
        st = os.lstat(current)
        if not stat.S_ISDIR(st.st_mode):
            raise ReviewError(f"ancestor is not a directory: {current}")
        mode = stat.S_IMODE(st.st_mode)
        if (mode & 0o022) and not (mode & stat.S_ISVTX):
            raise ReviewError(f"unsafe writable ancestor directory: {current}")
        if current == current.parent:
            break
        current = current.parent


def resolve_state_root(explicit_root: str | None = None) -> Path:
    if explicit_root is not None:
        require(bool(explicit_root) and "\x00" not in explicit_root, "invalid state root")
        raw = Path(explicit_root)
    elif "XDG_STATE_HOME" in os.environ:
        val = os.environ["XDG_STATE_HOME"]
        require(bool(val) and "\x00" not in val, "XDG_STATE_HOME must not be empty")
        raw = Path(val)
    else:
        home = os.environ.get("HOME", "")
        require(bool(home) and "\x00" not in home, "HOME must be set and absolute")
        raw = Path(home) / ".local" / "state"
    require(raw.is_absolute(), "state root must be an absolute path")
    require(".." not in raw.parts, "state root must not contain '..'")
    return Path(os.path.realpath(raw))


def _ensure_not_overlapping(task_path: Path, repo_paths: list[Path]) -> None:
    resolved_task = Path(os.path.realpath(task_path))
    for rp in repo_paths:
        resolved_rp = Path(os.path.realpath(rp))
        require(
            resolved_task != resolved_rp
            and resolved_rp not in resolved_task.parents
            and resolved_task not in resolved_rp.parents,
            "state directory must be strictly outside repository and Git metadata",
        )


def _open_dir_nofollow(path: Path) -> int:
    flags = os.O_RDONLY | os.O_DIRECTORY | getattr(os, "O_NOFOLLOW", 0)
    try:
        return os.open(str(path), flags)
    except OSError as exc:
        raise ReviewError(f"cannot open private directory {path.name}: {exc.strerror}") from None


def _open_sub_dir_nofollow(parent_fd: int, name: str, create: bool = False) -> int:
    require(name not in ("", ".", "..") and "/" not in name and "\x00" not in name, "invalid directory segment")
    if create:
        try:
            os.mkdir(name, mode=0o700, dir_fd=parent_fd)
        except FileExistsError:
            pass
        except OSError as exc:
            raise ReviewError(f"cannot create private directory {name}: {exc.strerror}") from None
    flags = os.O_RDONLY | os.O_DIRECTORY | getattr(os, "O_NOFOLLOW", 0)
    try:
        fd = os.open(name, flags, dir_fd=parent_fd)
    except OSError as exc:
        if exc.errno == errno.ELOOP:
            raise ReviewError(f"symlink rejected at directory component: {name}") from None
        if exc.errno == errno.ENOTDIR:
            try:
                if stat.S_ISLNK(os.lstat(name, dir_fd=parent_fd).st_mode):
                    raise ReviewError(f"symlink rejected at directory component: {name}") from None
            except OSError:
                pass
        raise ReviewError(f"cannot open private directory {name}: {exc.strerror}") from None
    try:
        st = os.fstat(fd)
        require(stat.S_ISDIR(st.st_mode), f"not a directory: {name}")
        require(st.st_uid == os.geteuid(), f"directory not owned by current user: {name}")
        require((stat.S_IMODE(st.st_mode) & 0o777) == 0o700, f"directory must have mode 0700: {name}")
        return fd
    except Exception:
        os.close(fd)
        raise


def _check_private_file_stat(st: os.stat_result, label: str) -> None:
    require(stat.S_ISREG(st.st_mode), f"not a regular file: {label}")
    require(st.st_uid == os.geteuid(), f"file not owned by current user: {label}")
    require(st.st_nlink == 1, f"hardlink rejected: {label}")
    require((stat.S_IMODE(st.st_mode) & 0o077) == 0, f"file must have private mode (0600 or stricter): {label}")


def _read_private_file_dirfd(dir_fd: int, name: str, max_bytes: int = MAX_JSON_BYTES) -> bytes:
    flags = os.O_RDONLY | getattr(os, "O_NOFOLLOW", 0) | getattr(os, "O_NONBLOCK", 0)
    try:
        fd = os.open(name, flags, dir_fd=dir_fd)
    except OSError as exc:
        if exc.errno == errno.ELOOP:
            raise ReviewError(f"symlink rejected: {name}") from None
        raise ReviewError(f"cannot open {name}: {exc.strerror}") from None
    try:
        st = os.fstat(fd)
        _check_private_file_stat(st, name)
        require(st.st_size <= max_bytes, f"file exceeds size limit: {name}")
        chunks = []
        total = 0
        while True:
            chunk = os.read(fd, min(65536, max_bytes - total + 1))
            if not chunk:
                break
            total += len(chunk)
            require(total <= max_bytes, f"file exceeds size limit: {name}")
            chunks.append(chunk)
        return b"".join(chunks)
    finally:
        os.close(fd)


def _fsync_dir(dir_fd: int) -> None:
    try:
        os.fsync(dir_fd)
    except OSError as exc:
        raise ReviewError(f"directory fsync failed: {exc.strerror}") from None


def _atomic_write_dirfd(dir_fd: int, name: str, data: bytes, allow_replace: bool = True) -> None:
    require(name not in ("", ".", "..") and "/" not in name and "\x00" not in name, "invalid file name")
    nonce = os.urandom(8).hex()
    tmp_name = f".{name}.{nonce}.tmp"
    flags = os.O_WRONLY | os.O_CREAT | os.O_EXCL | getattr(os, "O_NOFOLLOW", 0)
    fd = os.open(tmp_name, flags, mode=0o600, dir_fd=dir_fd)
    try:
        os.fchmod(fd, 0o600)
        view = memoryview(data)
        written = 0
        while written < len(view):
            n = os.write(fd, view[written:])
            require(n > 0, "short write")
            written += n
        os.fsync(fd)
    except Exception:
        os.close(fd)
        try:
            os.unlink(tmp_name, dir_fd=dir_fd)
        except OSError:
            pass
        raise
    os.close(fd)
    if not allow_replace:
        try:
            os.stat(name, dir_fd=dir_fd, follow_symlinks=False)
        except FileNotFoundError:
            pass
        else:
            os.unlink(tmp_name, dir_fd=dir_fd)
            raise ReviewError(f"refusing to overwrite existing evidence file: {name}")
    try:
        os.replace(tmp_name, name, src_dir_fd=dir_fd, dst_dir_fd=dir_fd)
    except Exception:
        try:
            os.unlink(tmp_name, dir_fd=dir_fd)
        except OSError:
            pass
        raise
    _fsync_dir(dir_fd)


def read_private_input(path_arg: str, max_bytes: int = MAX_JSON_BYTES) -> bytes:
    if path_arg == "-":
        data = sys.stdin.buffer.read(max_bytes + 1)
        require(len(data) <= max_bytes, "stdin input exceeds size limit")
        return data
    p = Path(path_arg)
    require(p.is_absolute() and "\x00" not in path_arg, "input file path must be absolute")
    require(".." not in p.parts, "input file path must not contain '..'")
    parent_fd = _open_dir_nofollow(p.parent)
    try:
        return _read_private_file_dirfd(parent_fd, p.name, max_bytes=max_bytes)
    finally:
        os.close(parent_fd)


def read_external_report(path_arg: str) -> bytes:
    p = Path(path_arg)
    require(p.is_absolute() and "\x00" not in path_arg, "report path must be absolute")
    require(".." not in p.parts, "report path must not contain '..'")
    parent_fd = _open_dir_nofollow(p.parent)
    try:
        return _read_private_file_dirfd(parent_fd, p.name, max_bytes=MAX_REPORT_BYTES)
    finally:
        os.close(parent_fd)


def _open_task_dir_chain(state_root: Path, task_id: str, create_parent: bool = False, create_task: bool = False) -> tuple[int, Path]:
    if create_parent:
        state_root.mkdir(mode=0o700, parents=True, exist_ok=True)
    require(state_root.exists(), f"state root does not exist: {state_root}")
    _check_ancestor_permissions(state_root)
    base_fd = _open_dir_nofollow(state_root)
    rev_fd = tasks_fd = task_fd = -1
    try:
        rev_fd = _open_sub_dir_nofollow(base_fd, "revolution-drive-dev", create=create_parent)
        tasks_fd = _open_sub_dir_nofollow(rev_fd, "tasks", create=create_parent)
        if create_task:
            try:
                os.mkdir(task_id, mode=0o700, dir_fd=tasks_fd)
            except FileExistsError:
                pass
        task_fd = _open_sub_dir_nofollow(tasks_fd, task_id, create=False)
        task_path = state_root / "revolution-drive-dev" / "tasks" / task_id
        ret_fd = task_fd
        task_fd = -1
        return ret_fd, task_path
    finally:
        for fd in (task_fd, tasks_fd, rev_fd, base_fd):
            if fd >= 0:
                os.close(fd)


@contextmanager
def open_task_context(state_root: Path, task_id: str, write: bool = False, create_task: bool = False):
    task_fd, task_path = _open_task_dir_chain(
        state_root, task_id, create_parent=create_task, create_task=create_task
    )
    lock_fd = -1
    try:
        if write:
            flags = os.O_CREAT | os.O_RDWR | getattr(os, "O_NOFOLLOW", 0)
            try:
                lock_fd = os.open(LOCK_FILE, flags, mode=0o600, dir_fd=task_fd)
            except OSError as exc:
                if exc.errno == errno.ELOOP:
                    raise ReviewError("symlink rejected at lock file") from None
                raise ReviewError(f"cannot open lock file: {exc.strerror}") from None
            st = os.fstat(lock_fd)
            _check_private_file_stat(st, LOCK_FILE)
            try:
                fcntl.flock(lock_fd, fcntl.LOCK_EX | fcntl.LOCK_NB)
            except BlockingIOError:
                raise ReviewError("competing writer holds task lock") from None
        else:
            # Read-only commands must never create a lock file.
            flags = os.O_RDONLY | getattr(os, "O_NOFOLLOW", 0) | getattr(os, "O_NONBLOCK", 0)
            try:
                probe_fd = os.open(LOCK_FILE, flags, dir_fd=task_fd)
            except FileNotFoundError:
                probe_fd = -1
            except OSError as exc:
                if exc.errno == errno.ELOOP:
                    raise ReviewError("symlink rejected at lock file") from None
                raise ReviewError(f"cannot inspect lock file: {exc.strerror}") from None
            if probe_fd >= 0:
                try:
                    _check_private_file_stat(os.fstat(probe_fd), LOCK_FILE)
                    try:
                        fcntl.flock(probe_fd, fcntl.LOCK_SH | fcntl.LOCK_NB)
                        fcntl.flock(probe_fd, fcntl.LOCK_UN)
                    except BlockingIOError:
                        # Don't block reads, caller may surface lock status via warning if needed.
                        pass
                finally:
                    os.close(probe_fd)
        yield task_fd, task_path
    finally:
        if lock_fd >= 0:
            try:
                fcntl.flock(lock_fd, fcntl.LOCK_UN)
            except OSError:
                pass
            os.close(lock_fd)
        os.close(task_fd)


def detect_temp_artifacts(task_fd: int) -> list[str]:
    found = []
    prefixes = (f".{STATE_FILE}.", ".task-ledger.json.", f".{PROGRESS_FILE}.")
    for entry in os.listdir(task_fd):
        if entry.startswith(prefixes) and entry.endswith(".tmp"):
            found.append(entry)
    return sorted(found)


def check_existing_progress_log(task_fd: int) -> str | None:
    flags = os.O_RDONLY | getattr(os, "O_NOFOLLOW", 0) | getattr(os, "O_NONBLOCK", 0)
    try:
        fd = os.open(PROGRESS_FILE, flags, dir_fd=task_fd)
    except FileNotFoundError:
        return None
    except OSError as exc:
        if exc.errno == errno.ELOOP:
            raise ReviewError(f"symlink rejected: {PROGRESS_FILE}") from None
        raise ReviewError(f"cannot open {PROGRESS_FILE}: {exc.strerror}") from None
    try:
        st = os.fstat(fd)
        _check_private_file_stat(st, PROGRESS_FILE)
        require(st.st_size <= MAX_JSON_BYTES, f"file exceeds size limit: {PROGRESS_FILE}")
        chunks = []
        total = 0
        while True:
            chunk = os.read(fd, min(65536, MAX_JSON_BYTES - total + 1))
            if not chunk:
                break
            total += len(chunk)
            require(total <= MAX_JSON_BYTES, f"file exceeds size limit: {PROGRESS_FILE}")
            chunks.append(chunk)
        return sha256_bytes(b"".join(chunks))
    finally:
        os.close(fd)


def store_evidence_file(task_fd: int, filename: str, data: bytes) -> tuple[str, str]:
    require(bool(re.fullmatch(r"[A-Za-z0-9._-]+", filename)), "invalid evidence filename")
    ev_fd = _open_sub_dir_nofollow(task_fd, EVIDENCE_DIR, create=True)
    try:
        _atomic_write_dirfd(ev_fd, filename, data, allow_replace=False)
    finally:
        os.close(ev_fd)
    return f"{EVIDENCE_DIR}/{filename}", sha256_bytes(data)


def verify_evidence_file(task_fd: int, rel_path: str, expected_sha: str, max_bytes: int = MAX_REPORT_BYTES) -> bytes:
    rel = validate_rel_evidence_path(rel_path)
    parts = rel.split("/")
    cur_fd = _open_sub_dir_nofollow(task_fd, parts[0], create=False)
    try:
        for part in parts[1:-1]:
            nxt = _open_sub_dir_nofollow(cur_fd, part, create=False)
            os.close(cur_fd)
            cur_fd = nxt
        data = _read_private_file_dirfd(cur_fd, parts[-1], max_bytes=max_bytes)
    finally:
        os.close(cur_fd)
    actual = sha256_bytes(data)
    require(actual == expected_sha, f"evidence digest mismatch for {rel}")
    return data


def _check_budget_continuity(fd):
    """Distinguish a legacy review from a paired task whose ledger disappeared."""
    names = set(os.listdir(fd))
    if LEDGER_FILE in names:
        return
    require(not names.intersection({PAIR_FILE, HANDOFF_TX, "runs"}), "missing paired budget ledger")
    if PROGRESS_FILE in names:
        summary = _read_private_file_dirfd(fd, PROGRESS_FILE)
        signatures = ((b"- FULL starts:", b"- Generation / Seq:"),
                      (b"- Starty FULL:", b"- Generacja / sekwencja:"))
        require(not (summary.startswith("# POSTEP-PL · ".encode()) and
                     any(a in summary and b in summary for a, b in signatures)), "missing budget behind progress record")
    if EVIDENCE_DIR in names:
        evidence_fd = _open_sub_dir_nofollow(fd, EVIDENCE_DIR)
        try:
            require(not any(name.endswith(("-verified.json", "-plan.json", "-before.json", "-frozen.json"))
                            for name in os.listdir(evidence_fd)), "missing budget behind validation evidence")
        finally:
            os.close(evidence_fd)


def read_ledger_bytes(task_fd: int) -> bytes:
    """Only the fixed task ledger gets the larger private input allowance."""
    return _read_private_file_dirfd(task_fd, LEDGER_FILE, max_bytes=MAX_TASK_LEDGER_BYTES)


def parse_ledger(raw: bytes) -> dict:
    return strict_json_loads(raw, max_bytes=MAX_TASK_LEDGER_BYTES)


def read_ledger_file(task_fd: int) -> dict:
    return parse_ledger(read_ledger_bytes(task_fd))


def read_review_state_bytes(task_fd: int) -> bytes:
    """Read the exact saved image for parsing or checksum verification."""
    return _read_private_file_dirfd(task_fd, STATE_FILE, max_bytes=MAX_REVIEW_STATE_BYTES)


def read_state_file(task_fd: int) -> dict:
    _check_budget_continuity(task_fd)
    doc = strict_json_loads(read_review_state_bytes(task_fd), max_bytes=MAX_REVIEW_STATE_BYTES)
    validate_state_schema(doc)
    return doc


def _compact_bytes(doc: dict) -> bytes:
    return (json.dumps(doc, sort_keys=True, separators=(",", ":"), ensure_ascii=True,
                       allow_nan=False) + "\n").encode("utf-8")


def bounded_state_bytes(doc: dict, *, ledger=False) -> bytes:
    """Keep earlier images byte-identical. Bound even the compact ledger before installation."""
    raw = canonical_json_bytes(doc)
    # Preserve the original formatting threshold for existing offers and replay.
    if ledger and len(raw) > MAX_JSON_BYTES:
        raw = _compact_bytes(doc)
    limit = MAX_TASK_LEDGER_BYTES if ledger else MAX_REVIEW_STATE_BYTES
    require(len(raw) <= limit, "state image exceeds size limit")
    return raw


def write_state_file(task_fd: int, state: dict) -> None:
    validate_state_schema(state)
    _atomic_write_dirfd(task_fd, STATE_FILE, bounded_state_bytes(state), allow_replace=True)


# ---------------------------------------------------------------------------
# Hardened local Git helpers
# ---------------------------------------------------------------------------


def _git_env(optional_locks: bool = False) -> dict[str, str]:
    env = {
        "PATH": os.environ.get("PATH", "/usr/bin:/bin"),
        "LC_ALL": "C.UTF-8",
        "LANG": "C.UTF-8",
        "TZ": "UTC",
        "GIT_CONFIG_NOSYSTEM": "1",
        "GIT_CONFIG_GLOBAL": os.devnull,
        "GIT_ATTR_NOSYSTEM": "1",
        "GIT_NO_REPLACE_OBJECTS": "1",
        "GIT_TERMINAL_PROMPT": "0",
    }
    if optional_locks:
        env["GIT_OPTIONAL_LOCKS"] = "0"
    return env


def git_run(repo: Path, args: list[str], *, input_bytes: bytes | None = None, optional_locks: bool = True, check: bool = True) -> sp.CompletedProcess:
    cmd = [
        "git",
        "--no-replace-objects",
        "-C", str(repo),
        "-c", "core.hooksPath=/dev/null",
        "-c", "core.fsmonitor=false",
        "-c", "core.pager=cat",
        "-c", "diff.external=",
        "-c", "core.alternateRefsCommand=",
        "-c", "core.sshCommand=",
        "-c", "core.editor=false",
        "-c", "core.askPass=false",
        "-c", "diff.autoRefreshIndex=false",
        "-c", "core.quotepath=false",
        "-c", "gc.auto=0",
        *args,
    ]
    res = sp.run(
        cmd,
        input=input_bytes,
        stdout=sp.PIPE,
        stderr=sp.PIPE,
        env=_git_env(optional_locks=optional_locks),
        timeout=60,
        shell=False,
    )
    if check and res.returncode != 0:
        err = res.stderr.decode("utf-8", errors="replace").strip().splitlines()
        msg = err[0][:160] if err else f"exit {res.returncode}"
        raise ReviewError(f"git {args[0]} failed: {msg}")
    return res


def git_bytes(repo: Path, *args: str, input_bytes: bytes | None = None) -> bytes:
    return git_run(repo, list(args), input_bytes=input_bytes, optional_locks=True).stdout


def git_line(repo: Path, *args: str) -> str:
    return git_bytes(repo, *args).decode("utf-8").strip()


def _check_config_entries(raw: bytes, *, check_sparse: bool = True) -> None:
    """Validate raw NUL-delimited git config entries for dangerous keys and includes."""
    for entry in raw.split(b"\x00"):
        if not entry:
            continue
        decoded = entry.decode("utf-8", errors="replace")
        if "\n" not in decoded:
            lk = decoded.strip().lower()
            if check_sparse and lk == "core.sparsecheckout":
                raise ReviewError("sparse checkout is not supported")
            if lk in DANGEROUS_CONFIG_KEYS or lk == "include.path" or lk.startswith("includeif."):
                raise ReviewError(f"unsafe local Git config key: {decoded.strip()}")
            continue
        key, value = decoded.split("\n", 1)
        lk = key.lower()
        lv = value.strip().lower()
        if lk == "include.path" or lk.startswith("includeif."):
            raise ReviewError(f"unsafe local Git include config: {key}")
        elif lk in DANGEROUS_CONFIG_KEYS:
            if lv not in ("", "false", "0", "no", "cat", "/dev/null"):
                raise ReviewError(f"unsafe local Git config key: {key}")
        if lk.startswith("filter.") and (lk.endswith(".clean") or lk.endswith(".smudge") or lk.endswith(".process")):
            if lv != "":
                raise ReviewError(f"unsafe local Git filter config: {key}")
        if lk.startswith("diff.") and (lk.endswith(".command") or lk.endswith(".textconv")):
            if lv != "":
                raise ReviewError(f"unsafe local Git diff config: {key}")


def _query_bool_config(repo: Path, scope_args: list[str], key: str) -> bool | None:
    """Query a boolean Git config key via native --type=bool --no-includes normalization.

    Returns None only when Git confirms the key is absent (exit 1 with empty stdout/stderr).
    Fails closed on invalid booleans, malformed files, or any read error (including exit 128).
    """
    res = git_run(repo, ["config", "--no-includes", *scope_args, "--type=bool", "--get-all", "-z", key], check=False)
    if res.returncode == 1 and res.stdout == b"" and res.stderr == b"":
        return None
    if res.returncode != 0 or res.stderr != b"":
        raise ReviewError(f"unsafe or unreadable Git config value for {key}")
    require(res.stdout.endswith(b"\x00"), f"malformed Git boolean output for {key}")
    tokens = res.stdout[:-1].split(b"\x00")
    require(bool(tokens) and all(tok in (b"true", b"false") for tok in tokens),
            f"unexpected Git boolean output for {key}")
    return tokens[-1] == b"true"


def check_local_git_config(repo: Path) -> None:
    res = git_run(repo, ["config", "--no-includes", "--local", "--list", "-z"], check=False)
    require(res.returncode == 0 and res.stderr == b"", "cannot read local Git config safely")
    _check_config_entries(res.stdout, check_sparse=False)
    wt_enabled = _query_bool_config(repo, ["--local"], "extensions.worktreeConfig")
    local_sparse = _query_bool_config(repo, ["--local"], "core.sparseCheckout")
    if local_sparse is True:
        raise ReviewError("sparse checkout is not supported")
    if wt_enabled is True:
        wt_path_raw = git_line(repo, "rev-parse", "--git-path", "config.worktree")
        wt_path = Path(wt_path_raw) if Path(wt_path_raw).is_absolute() else repo / wt_path_raw
        try:
            st = os.lstat(wt_path)
        except FileNotFoundError:
            return
        except OSError:
            raise ReviewError("cannot inspect worktree Git config safely") from None
        require(stat.S_ISREG(st.st_mode), "unsafe worktree Git config file")
        wt_args = ["--file", str(wt_path)]
        wt_res = git_run(repo, ["config", "--no-includes", *wt_args, "--list", "-z"], check=False)
        require(wt_res.returncode == 0 and wt_res.stderr == b"", "cannot read worktree Git config safely")
        _check_config_entries(wt_res.stdout, check_sparse=False)
        _query_bool_config(repo, wt_args, "extensions.worktreeConfig")
        wt_sparse = _query_bool_config(repo, wt_args, "core.sparseCheckout")
        if wt_sparse is True:
            raise ReviewError("sparse checkout is not supported")


def inspect_repo(repo_arg: str) -> dict:
    check_env_clean()
    repo = Path(repo_arg)
    require(repo.is_absolute() and "\x00" not in repo_arg, "repo path must be absolute")
    repo = Path(os.path.realpath(repo))
    require(repo.is_dir(), "repository directory does not exist")
    check_local_git_config(repo)
    toplevel = Path(os.path.realpath(git_line(repo, "rev-parse", "--show-toplevel")))
    require(toplevel == repo, "command must target the repository worktree root")
    git_dir_raw = git_line(repo, "rev-parse", "--git-dir")
    git_common_raw = git_line(repo, "rev-parse", "--git-common-dir")
    git_dir = Path(os.path.realpath(repo / git_dir_raw if not Path(git_dir_raw).is_absolute() else git_dir_raw))
    git_common = Path(os.path.realpath(repo / git_common_raw if not Path(git_common_raw).is_absolute() else git_common_raw))
    require(git_line(repo, "rev-parse", "--is-shallow-repository") == "false", "shallow repository rejected")
    object_format = git_line(repo, "rev-parse", "--show-object-format")
    oid_length(object_format)
    branch = git_line(repo, "branch", "--show-current")
    require(bool(branch), "detached HEAD is not supported")
    head = validate_oid(git_line(repo, "rev-parse", "--verify", "HEAD"), object_format, "HEAD")
    head_tree = validate_oid(git_line(repo, "rev-parse", "--verify", "HEAD^{tree}"), object_format, "HEAD tree")
    return {
        "checkout_path": str(repo),
        "git_dir": str(git_dir),
        "git_common_dir": str(git_common),
        "object_format": object_format,
        "branch": branch,
        "head": head,
        "head_tree": head_tree,
    }


def check_no_unfinished_ops(git_dir: Path) -> None:
    markers = (
        "MERGE_HEAD",
        "CHERRY_PICK_HEAD",
        "REVERT_HEAD",
        "REBASE_HEAD",
        "AUTO_MERGE",
        "BISECT_LOG",
        "rebase-merge",
        "rebase-apply",
        "sequencer",
        "index.lock",
    )
    for marker in markers:
        require(not (git_dir / marker).exists(), f"unfinished Git operation present: {marker}")


def _blob_oid_bytes(data: bytes, object_format: str) -> str:
    header = f"blob {len(data)}\0".encode("ascii")
    h = hashlib.sha256() if object_format == "sha256" else hashlib.sha1()
    h.update(header)
    h.update(data)
    return h.hexdigest()


def verify_index_matches_worktree(repo: Path, git_dir: Path, object_format: str) -> str:
    """Verify ordinary complete index without running worktree clean/smudge filters."""
    check_no_unfinished_ops(git_dir)
    require(not git_bytes(repo, "ls-files", "-u", "-z"), "unmerged paths in index")
    require(not git_bytes(repo, "ls-files", "--others", "--exclude-standard", "-z"), "untracked non-ignored files present")
    # Reject skip-worktree ('S') and assume-unchanged (lowercase tag).
    for entry in git_bytes(repo, "ls-files", "-v", "-z").split(b"\x00"):
        if not entry:
            continue
        tag = chr(entry[0])
        if tag != "H":
            rel = os.fsdecode(entry[2:])
            raise ReviewError(f"unsupported index flag '{tag}' on {rel}")
    # Verify every staged entry matches worktree regular file / symlink / mode / content.
    # Also compute regression-style fingerprint directly.
    index_raw = git_bytes(repo, "ls-files", "-s", "-z")
    digest = hashlib.sha256()
    digest.update(index_raw)
    entries = []
    for rec in index_raw.split(b"\x00"):
        if not rec:
            continue
        meta, raw_path = rec.split(b"\t", 1)
        mode_s, oid_s, stage_s = meta.decode("ascii").split(" ")
        require(stage_s == "0", "non-zero index stage")
        if oid_s == zero_oid(object_format):
            raise ReviewError("intent-to-add entry in index")
        validate_oid(oid_s, object_format, "index blob")
        entries.append((mode_s, oid_s, raw_path))
    for mode_s, oid_s, raw_path in entries:
        rel = os.fsdecode(raw_path)
        full = repo / rel
        # Check no intermediate symlink inside repo
        parent = full.parent
        while parent != repo:
            require(not parent.is_symlink(), f"symlink directory inside tracked path: {rel}")
            parent = parent.parent
        try:
            st = os.lstat(full)
        except FileNotFoundError:
            raise ReviewError(f"unstaged deletion: {rel}") from None
        if mode_s == "120000":
            require(stat.S_ISLNK(st.st_mode), f"unstaged type change on {rel}")
            target = os.readlink(full).encode("utf-8", errors="surrogateescape")
            require(_blob_oid_bytes(target, object_format) == oid_s, f"unstaged symlink change on {rel}")
        elif mode_s in ("100644", "100755"):
            require(stat.S_ISREG(st.st_mode), f"unstaged type change on {rel}")
            expected_exec = mode_s == "100755"
            actual_exec = bool(st.st_mode & 0o111)
            require(expected_exec == actual_exec, f"unstaged mode change on {rel}")
            data = full.read_bytes()
            require(_blob_oid_bytes(data, object_format) == oid_s, f"unstaged content change on {rel}")
        else:
            raise ReviewError(f"unsupported index entry mode {mode_s} on {rel}")
    # Also compute exact fingerprint matching scripts/regression.py:fingerprint()
    for name in sorted(set(git_bytes(repo, "ls-files", "-co", "--exclude-standard", "-z").split(b"\x00")) - {b""}):
        path = repo / os.fsdecode(name)
        digest.update(name + b"\0")
        if path.resolve() != path:
            raise ReviewError("symlink in test inputs")
        if not path.exists():
            digest.update(b"deleted")
            continue
        mode = path.stat().st_mode
        if not stat.S_ISREG(mode):
            raise ReviewError("non-regular input")
        data = path.read_bytes()
        digest.update(str(mode & 0o111).encode() + hashlib.sha256(data).digest())
    return digest.hexdigest()


def current_index_tree_matches(repo: Path, expected_tree: str, object_format: str) -> bool:
    """Compare current staged index entries against expected_tree without running write-tree."""
    expected_oid = validate_oid(expected_tree, object_format, "expected tree")
    index_raw = git_bytes(repo, "ls-files", "-s", "-z")
    tree_res = git_run(repo, ["ls-tree", "-r", "-z", expected_oid], check=False)
    if tree_res.returncode != 0:
        return False
    def parse_index(raw: bytes) -> list[tuple[str, str, bytes]]:
        out = []
        for rec in raw.split(b"\x00"):
            if not rec:
                continue
            meta, path = rec.split(b"\t", 1)
            mode_s, oid_s, stage_s = meta.decode("ascii").split(" ")
            out.append((mode_s, oid_s, path))
        return sorted(out, key=lambda x: x[2])

    def parse_tree(raw: bytes) -> list[tuple[str, str, bytes]]:
        out = []
        for rec in raw.split(b"\x00"):
            if not rec:
                continue
            meta, path = rec.split(b"\t", 1)
            mode_s, _kind, oid_s = meta.decode("ascii").split(" ")
            out.append((mode_s, oid_s, path))
        return sorted(out, key=lambda x: x[2])

    return parse_index(index_raw) == parse_tree(tree_res.stdout)


def capture_index_tree(repo: Path, object_format: str) -> str:
    return validate_oid(git_line(repo, "write-tree"), object_format, "index tree")


def task_ref_prefix(task_id: str) -> str:
    return f"{REF_PREFIX}/{task_id}/"


def ref_name(task_id: str, role: str, slot: str) -> str:
    validate_task_id(task_id)
    validate_role(role)
    require(slot in ("full", "latest"), "invalid ref slot")
    return f"{REF_PREFIX}/{task_id}/{role}/{slot}"


def list_task_refs(repo: Path, task_id: str, object_format: str) -> dict[str, str]:
    prefix = task_ref_prefix(task_id)
    raw = git_bytes(
        repo,
        "for-each-ref",
        "--format=%(objectname)%00%(objecttype)%00%(symref)%00%(refname)%00",
        prefix,
    )
    refs: dict[str, str] = {}
    if not raw:
        return refs
    parts = raw.split(b"\x00")
    i = 0
    while i + 3 < len(parts):
        oid_b, otype_b, sym_b, name_b = parts[i], parts[i + 1], parts[i + 2], parts[i + 3]
        i += 4
        if not name_b:
            continue
        name = name_b.decode("utf-8").lstrip("\n")
        oid = oid_b.decode("ascii").lstrip("\n")
        otype = otype_b.decode("ascii")
        sym = sym_b.decode("utf-8")
        require(not sym, f"symbolic review ref rejected: {name}")
        require(otype == "tree", f"review ref must point directly to a tree: {name}")
        validate_oid(oid, object_format, f"ref {name}")
        chk = git_run(repo, ["cat-file", "-e", f"{oid}^{{tree}}"], check=False)
        require(chk.returncode == 0, f"missing tree object for ref {name}")
        refs[name] = oid
    return refs


def verify_refs_match_state(repo: Path, state: dict) -> list[str]:
    issues = []
    object_format = state["object_format"]
    task_id = state["task_id"]
    expected: dict[str, str] = state["refs"]
    try:
        actual = list_task_refs(repo, task_id, object_format)
    except ReviewError as exc:
        return [str(exc)]
    expected_keys = set(expected)
    actual_keys = set(actual)
    allowed_keys = {ref_name(task_id, role, slot) for role in REVIEW_ROLES for slot in ("full", "latest")}
    extra = sorted(actual_keys - allowed_keys)
    if extra:
        issues.append("unexpected extra refs under task namespace: " + ", ".join(extra))
    for name in sorted(expected_keys - actual_keys):
        issues.append(f"missing ref: {name}")
    for name in sorted(actual_keys - expected_keys):
        if name in allowed_keys:
            issues.append(f"ref ahead of state JSON: {name}")
    for name in sorted(expected_keys & actual_keys):
        if expected[name] != actual[name]:
            issues.append(f"ref mismatch: {name}")
    # Verify every tree referenced in role records exists and matches refs.
    for role in REVIEW_ROLES:
        r = state["roles"][role]
        for slot, field in (("full", "last_full_tree"), ("latest", "last_reviewed_tree")):
            val = r[field]
            rname = ref_name(task_id, role, slot)
            if val is None:
                if rname in expected or rname in actual:
                    issues.append(f"unexpected ref for empty baseline: {rname}")
            else:
                if expected.get(rname) != val or actual.get(rname) != val:
                    issues.append(f"role baseline ref drift: {rname}")
                chk = git_run(repo, ["cat-file", "-t", val], check=False)
                if chk.returncode != 0 or chk.stdout.decode().strip() != "tree":
                    issues.append(f"missing tree object for {role}.{field}")
    return issues


def update_refs_transaction(repo: Path, updates: list[tuple[str, str, str]], deletes: list[tuple[str, str]], object_format: str) -> None:
    if not updates and not deletes:
        return
    z = zero_oid(object_format)
    payload = [b"option no-deref\x00", b"start\x00"]
    for ref, new_oid, old_oid in updates:
        validate_oid(new_oid, object_format, "new ref OID")
        if old_oid != z:
            validate_oid(old_oid, object_format, "old ref OID")
        payload.append(f"update {ref}\x00{new_oid}\x00{old_oid}\x00".encode("utf-8"))
    for ref, old_oid in deletes:
        validate_oid(old_oid, object_format, "delete expected OID")
        payload.append(f"delete {ref}\x00{old_oid}\x00".encode("utf-8"))
    payload.append(b"prepare\x00")
    payload.append(b"commit\x00")
    git_run(repo, ["update-ref", "--stdin", "-z"], input_bytes=b"".join(payload), optional_locks=False, check=True)


def diff_summary(repo: Path, old_tree: str | None, new_tree: str, object_format: str) -> dict:
    validate_oid(new_tree, object_format, "new tree")
    if old_tree is None:
        return {"baseline_present": False, "requires_full_review": True, "changed_paths": 0, "paths": []}
    validate_oid(old_tree, object_format, "old tree")
    raw = git_bytes(
        repo,
        "diff-tree", "-r", "-M", "-z",
        "--no-ext-diff", "--no-textconv", "--raw",
        old_tree, new_tree,
    )
    items = []
    tokens = raw.split(b"\x00")
    i = 0
    while i < len(tokens):
        header = tokens[i]
        i += 1
        if not header:
            continue
        meta = header.decode("ascii").lstrip(":").split(" ")
        require(len(meta) >= 5, "unexpected diff-tree raw format")
        old_mode, new_mode, old_oid, new_oid, status = meta[:5]
        path1 = os.fsdecode(tokens[i])
        i += 1
        entry = {
            "status": status,
            "path": path1,
            "old_mode": old_mode,
            "new_mode": new_mode,
            "mode_changed": old_mode != new_mode and not status.startswith(("A", "D")),
        }
        if status.startswith(("R", "C")):
            path2 = os.fsdecode(tokens[i])
            i += 1
            entry["old_path"] = path1
            entry["path"] = path2
        items.append(entry)
    # Detect binary files using --numstat -z (reports "-\t-\t<path>")
    num_raw = git_bytes(
        repo,
        "diff-tree", "-r", "-M", "-z",
        "--no-ext-diff", "--no-textconv", "--numstat",
        old_tree, new_tree,
    )
    bin_paths = set()
    nt = num_raw.split(b"\x00")
    j = 0
    while j < len(nt):
        rec = nt[j]
        j += 1
        if not rec:
            continue
        fields = rec.split(b"\t", 2)
        if len(fields) == 3:
            added, deleted, p_rest = fields
            if p_rest == b"":
                _old_p = os.fsdecode(nt[j])
                new_p = os.fsdecode(nt[j + 1])
                j += 2
                target = new_p
            else:
                target = os.fsdecode(p_rest)
            if added == b"-" and deleted == b"-":
                bin_paths.add(target)
    for item in items:
        item["binary"] = item["path"] in bin_paths
    return {
        "baseline_present": True,
        "requires_full_review": False,
        "empty_diff": len(items) == 0,
        "changed_paths": len(items),
        "paths": items,
    }


def diff_patch(repo: Path, old_tree: str, new_tree: str, object_format: str) -> dict:
    validate_oid(old_tree, object_format, "old tree")
    validate_oid(new_tree, object_format, "new tree")
    raw = git_bytes(
        repo,
        "diff-tree", "-p", "-M",
        "--no-ext-diff", "--no-textconv", "--no-color",
        old_tree, new_tree,
    )
    truncated = len(raw) > MAX_DIFF_BYTES
    text = raw[:MAX_DIFF_BYTES].decode("utf-8", errors="replace")
    return {"truncated": truncated, "bytes": len(raw), "patch": text}


# ---------------------------------------------------------------------------
# Evidence verification (reuses trusted scripts/evidence.py)
# ---------------------------------------------------------------------------


@contextmanager
def _temp_cwd(path: Path):
    prev = os.getcwd()
    os.chdir(str(path))
    try:
        yield
    finally:
        os.chdir(prev)


def verify_regression_report(repo: Path, report_bytes: bytes, expected_head: str, expected_digest: str, exit_code: int, *, frozen_tree=None) -> dict:
    scripts_dir = Path(__file__).resolve().parent
    if str(scripts_dir) not in sys.path:
        sys.path.insert(0, str(scripts_dir))
    import evidence  # trusted sibling module; never loaded from target repo

    with _temp_cwd(repo):
        def _git(*args):
            return git_bytes(repo, *args)

        try:
            frozen = None
            if frozen_tree is not None:
                # Read only data from the earlier immutable tree, never its Python.
                fmt = git_line(repo, "rev-parse", "--show-object-format")
                validate_oid(frozen_tree, fmt, "receipt tree")
                validate_oid(expected_head, fmt, "receipt base")
                require(git_line(repo, "cat-file", "-t", frozen_tree) == "tree", "missing receipt tree")
                names = _git("ls-tree", "-r", "--name-only", "-z", frozen_tree, "--", "scripts", "packaging")
                scripts = [p for p in names.decode().split("\0") if re.fullmatch(r"(?:scripts|packaging)/[^/]*\.sh", p)]
                frozen = scripts, _git("show", frozen_tree + ":docs/tests.md").decode()
                floor = evidence.baseline(_git, tree=frozen_tree, history_head=expected_head)
            else:
                floor = evidence.baseline(_git)
            source = dict(sha=expected_head, head=expected_head, digest=expected_digest, seed=SEED)
            verified = evidence.verify(report_bytes, source, floor, exit_code, frozen=frozen)
        except (ValueError, KeyError, TypeError, OSError, sp.SubprocessError) as exc:
            raise ReviewError(f"evidence verification failed: {exc}") from None
    v = verified["verdict"]
    o = verified["observed"]
    reg = v["regression"]
    rel = v["release"]
    reason = v["reason"]
    coverage_only_block = reg == "PASS" and rel == "BLOCKED" and reason == "coverage"
    return {
        "valid_report": True,
        "regression_verdict": reg,
        "release_readiness": rel,
        "reason": reason,
        "exit_code": exit_code,
        "regression_passed": reg == "PASS",
        "coverage_only_block": coverage_only_block,
        "commands_count": len(o["commands"]),
        "passed_count": len(o["passed"]),
        "failed_count": len(o["failed"]),
        "ignored_count": len(o["ignored"]),
        "cases_count": len(v["cases"]),
        "problems": v["problems"],
        "regressions": v["regressions"],
    }


# ---------------------------------------------------------------------------
# State schema validation
# ---------------------------------------------------------------------------


def validate_state_schema(doc: object) -> None:
    require(isinstance(doc, dict), "state must be a JSON object")
    require(set(doc) == TOP_KEYS, "state schema keys mismatch")
    require(type(doc["schema_version"]) is int and doc["schema_version"] == SCHEMA_VERSION, "incompatible schema_version")
    task_id = validate_task_id(doc["task_id"])
    validate_nonempty_str(doc["scope_description"], "scope_description", 1024)
    require(isinstance(doc["repository"], str) and bool(REPO_RE.fullmatch(doc["repository"])), "invalid repository")
    for k in ("checkout_path", "git_dir", "git_common_dir"):
        p = Path(validate_nonempty_str(doc[k], k, 4096))
        require(p.is_absolute(), f"{k} must be absolute")
    fmt = doc["object_format"]
    oid_length(fmt)
    validate_nonempty_str(doc["branch"], "branch", 256)
    validate_oid(doc["base_commit"], fmt, "base_commit")
    validate_oid(doc["base_tree"], fmt, "base_tree")
    validate_id(doc["policy_id"], "policy_id")
    require(doc["highest_risk"] in RISK_ORDER, "invalid highest_risk")
    validate_nonempty_str(doc["risk_reason"], "risk_reason", 1024)
    for actor_key in ("coordinator", "writer"):
        actor = doc[actor_key]
        require(isinstance(actor, dict), f"invalid {actor_key}")
        require(actor.get("client") in CLIENTS, f"invalid {actor_key}.client")
        validate_id(actor.get("id"), f"{actor_key}.id")
        if actor_key == "writer":
            validate_bool(actor.get("active"), "writer.active")
    wh = doc["writer_history"]
    require(isinstance(wh, list) and len(wh) >= 1, "invalid writer_history")
    for w_entry in wh:
        require(isinstance(w_entry, dict) and set(w_entry) == {"client", "id"}, "invalid writer_history entry")
        require(w_entry["client"] in CLIENTS, "invalid writer_history client")
        validate_id(w_entry["id"], "writer_history.id")
    validate_int(doc["generation"], "generation", minimum=1)
    validate_utc(doc["updated_at"], "updated_at")
    validate_bool(doc["closed"], "closed")
    if doc["closed_at"] is not None:
        validate_utc(doc["closed_at"], "closed_at")
    if doc["pending_handoff"] is not None:
        ph = doc["pending_handoff"]
        require(isinstance(ph, dict) and set(ph) == {"from_client", "from_id", "to_client", "expected_generation", "released_at"},
                "invalid pending_handoff")
        require(ph["from_client"] in CLIENTS, "invalid pending_handoff.from_client")
        validate_id(ph["from_id"], "pending_handoff.from_id")
        require(ph["to_client"] in CLIENTS, "invalid pending_handoff.to_client")
        validate_int(ph["expected_generation"], "pending_handoff.expected_generation", minimum=1)
        validate_utc(ph["released_at"], "pending_handoff.released_at")
    if doc["published"] is not None:
        pub = doc["published"]
        require(isinstance(pub, dict), "invalid published record")
        validate_oid(pub.get("commit"), fmt, "published.commit")
        validate_oid(pub.get("parent"), fmt, "published.parent")
        validate_oid(pub.get("tree"), fmt, "published.tree")
        validate_nonempty_str(pub.get("branch"), "published.branch", 256)
        validate_utc(pub.get("recorded_at"), "published.recorded_at")
    if doc["candidate"] is not None:
        cand = doc["candidate"]
        require(isinstance(cand, dict), "invalid candidate")
        validate_oid(cand.get("tree"), fmt, "candidate.tree")
        validate_oid(cand.get("head"), fmt, "candidate.head")
        validate_oid(cand.get("digest"), "sha256", "candidate.digest")
        validate_id(cand.get("policy_id"), "candidate.policy_id")
        require(cand.get("risk") in RISK_ORDER, "invalid candidate.risk")
        validate_utc(cand.get("captured_at"), "candidate.captured_at")
        if cand.get("evidence") is not None:
            ev = cand["evidence"]
            require(isinstance(ev, dict), "invalid candidate.evidence")
            validate_rel_evidence_path(ev.get("report_rel"))
            validate_oid(ev.get("report_sha256"), "sha256", "candidate.evidence.report_sha256")
            if "cycle_receipt_sha256" in ev:
                validate_oid(ev["cycle_receipt_sha256"], "sha256", "candidate cycle receipt")
            validate_int(ev.get("exit_code"), "candidate.evidence.exit_code", minimum=0)
            validate_bool(ev.get("verified"), "candidate.evidence.verified")
            require(ev.get("regression_verdict") in ("PASS", "FAIL", "BLOCKED"), "invalid regression_verdict")
            require(ev.get("release_readiness") in ("PASS", "FAIL", "BLOCKED"), "invalid release_readiness")
    roles = doc["roles"]
    require(isinstance(roles, dict) and set(roles) == ALL_ROLES, "invalid roles mapping")
    for role, r in roles.items():
        require(isinstance(r, dict) and set(r) == ROLE_KEYS, f"invalid role state: {role}")
        for f in ("last_full_tree", "last_reviewed_tree", "last_candidate_tree"):
            if r[f] is not None:
                validate_oid(r[f], fmt, f"{role}.{f}")
        for pf in ("last_full_policy_id", "last_reviewed_policy_id"):
            if r[pf] is not None:
                validate_id(r[pf], f"{role}.{pf}")
        for rf in ("last_full_risk", "last_reviewed_risk"):
            if r[rf] is not None:
                require(r[rf] in RISK_ORDER, f"invalid {role}.{rf}")
        validate_int(r["incremental_count"], f"{role}.incremental_count", minimum=0)
        if r["last_verdict"] is not None:
            require(r["last_verdict"] in VERDICTS, f"invalid {role}.last_verdict")
        if r["last_scope"] is not None:
            require(r["last_scope"] in SCOPES, f"invalid {role}.last_scope")
        if r["last_session_mode"] is not None:
            require(r["last_session_mode"] in SESSION_MODES, f"invalid {role}.last_session_mode")
        if r["last_receipt_id"] is not None:
            validate_receipt_id(r["last_receipt_id"])
        if r["prior_provider"] is not None:
            require(r["prior_provider"] in CLIENTS, f"invalid {role}.prior_provider")
        if r["session_ref"] is not None:
            validate_nonempty_str(r["session_ref"], f"{role}.session_ref", 128)
    validate_int(doc["task_incremental_streak"], "task_incremental_streak", minimum=0)
    ar = doc["active_round"]
    if ar is not None:
        require(isinstance(ar, dict) and set(ar) == {"candidate_tree", "scope", "required_roles", "completed_roles", "blocked_roles", "counted"},
                "invalid active_round")
        validate_oid(ar["candidate_tree"], fmt, "active_round.candidate_tree")
        require(ar["scope"] in SCOPES or ar["scope"] is None, "invalid active_round.scope")
        require(isinstance(ar["required_roles"], list) and all(rr in ALL_ROLES for rr in ar["required_roles"]), "invalid active_round.required_roles")
        require(isinstance(ar["completed_roles"], dict), "invalid active_round.completed_roles")
        for rr, info in ar["completed_roles"].items():
            validate_role(rr)
            require(isinstance(info, dict) and set(info) == {"receipt_id", "verdict", "scope", "session_mode"}, "invalid completed_roles entry")
            validate_receipt_id(info["receipt_id"])
            require(info["verdict"] in VERDICTS and info["scope"] in SCOPES and info["session_mode"] in SESSION_MODES, "invalid completed_roles values")
        require(isinstance(ar["blocked_roles"], dict), "invalid active_round.blocked_roles")
        for rr, rid in ar["blocked_roles"].items():
            validate_role(rr)
            validate_receipt_id(rid)
        validate_bool(ar["counted"], "active_round.counted")
    require(isinstance(doc["rounds"], list), "invalid rounds")
    for rnd in doc["rounds"]:
        require(isinstance(rnd, dict) and set(rnd) == {"candidate_tree", "scope", "completed_roles", "at"}, "invalid round entry")
        validate_oid(rnd["candidate_tree"], fmt, "round.candidate_tree")
        require(rnd["scope"] in SCOPES, "invalid round.scope")
        require(isinstance(rnd["completed_roles"], dict), "invalid round.completed_roles")
        validate_utc(rnd["at"], "round.at")
    require(isinstance(doc["receipts"], list), "invalid receipts")
    seen_receipts = set()
    req_rc_keys = {
        "receipt_id", "role", "purpose", "scope", "session_mode", "client", "reviewer_id",
        "session_ref", "candidate_tree", "candidate_digest", "policy_id", "risk", "verdict",
        "verdict_eligible", "findings_counts", "open_findings", "evidence_rel", "evidence_sha256",
        "recorded_at", "generation", "receipt_rel", "receipt_sha256",
    }
    for rc in doc["receipts"]:
        require(isinstance(rc, dict) and set(rc) in (req_rc_keys, req_rc_keys | {"cycle_receipt_sha256"}),
                "invalid receipt schema")
        if "cycle_receipt_sha256" in rc:
            validate_oid(rc["cycle_receipt_sha256"], "sha256", "reviewed cycle receipt")
        rid = validate_receipt_id(rc["receipt_id"])
        require(rid not in seen_receipts, f"duplicate receipt_id in state: {rid}")
        seen_receipts.add(rid)
        validate_role(rc["role"])
        require(rc["purpose"] in PURPOSES and rc["scope"] in SCOPES and rc["session_mode"] in SESSION_MODES, "invalid receipt metadata")
        require(rc["client"] in CLIENTS, "invalid receipt client")
        validate_id(rc["reviewer_id"], "receipt.reviewer_id")
        if rc["session_ref"] is not None:
            validate_nonempty_str(rc["session_ref"], "receipt.session_ref", 128)
        validate_oid(rc["candidate_tree"], fmt, "receipt.candidate_tree")
        validate_oid(rc["candidate_digest"], "sha256", "receipt.candidate_digest")
        validate_id(rc["policy_id"], "receipt.policy_id")
        require(rc["risk"] in RISK_ORDER and rc["verdict"] in VERDICTS, "invalid receipt risk/verdict")
        validate_bool(rc["verdict_eligible"], "receipt.verdict_eligible")
        validate_utc(rc["recorded_at"], "receipt.recorded_at")
        validate_int(rc["generation"], "receipt.generation", minimum=1)
        validate_rel_evidence_path(rc["receipt_rel"])
        validate_oid(rc["receipt_sha256"], "sha256", "receipt.receipt_sha256")
        if rc["evidence_rel"] is not None:
            validate_rel_evidence_path(rc["evidence_rel"])
            validate_oid(rc["evidence_sha256"], "sha256", "receipt.evidence_sha256")
        else:
            require(rc["evidence_sha256"] is None, "receipt.evidence_sha256 must be null when evidence_rel is null")
        require(isinstance(rc["findings_counts"], dict) and set(rc["findings_counts"]) == set(FINDING_STATUSES),
                "invalid receipt.findings_counts")
        for fk, fv in rc["findings_counts"].items():
            validate_int(fv, f"receipt.findings_counts.{fk}", minimum=0)
        require(isinstance(rc["open_findings"], list) and all(isinstance(x, str) for x in rc["open_findings"]),
                "invalid receipt.open_findings")
    require(isinstance(doc["findings"], dict), "invalid findings")
    for fid, f in doc["findings"].items():
        validate_id(fid, "finding id")
        require(isinstance(f, dict) and f.get("id") == fid, f"invalid finding entry: {fid}")
        validate_role(f.get("role"))
        require(f.get("status") in FINDING_STATUSES, f"invalid finding status: {fid}")
        validate_oid(f.get("last_checked_tree"), fmt, f"finding {fid} last_checked_tree")
        validate_oid(f.get("opened_tree"), fmt, f"finding {fid} opened_tree")
        hist = f.get("history")
        require(isinstance(hist, list) and len(hist) >= 1, f"invalid finding history: {fid}")
        for h in hist:
            require(isinstance(h, dict) and {"tree", "status", "role", "location", "consequence", "evidence", "at"} <= set(h),
                    f"invalid finding history entry: {fid}")
            validate_oid(h["tree"], fmt, f"finding {fid} history.tree")
            require(h["status"] in FINDING_STATUSES, f"invalid finding history status: {fid}")
            validate_role(h["role"])
            validate_utc(h["at"], f"finding {fid} history.at")
    counters = doc["counters"]
    require(isinstance(counters, dict), "invalid counters")
    for ck in ("local_runs_started", "local_runs_limit", "attempt_limit", "time_limit_minutes", "elapsed_minutes"):
        validate_int(counters.get(ck), f"counters.{ck}", minimum=0)
    require(isinstance(counters.get("attempt_streaks"), dict), "invalid counters.attempt_streaks")
    for k, v in counters["attempt_streaks"].items():
        validate_id(k, "attempt issue id")
        validate_int(v, f"attempt_streaks.{k}", minimum=0)
    validate_utc(counters.get("task_started_at"), "counters.task_started_at")
    require(counters.get("progress_log_rel") == PROGRESS_FILE, "invalid counters.progress_log_rel")
    if counters.get("progress_log_sha256") is not None:
        validate_oid(counters["progress_log_sha256"], "sha256", "counters.progress_log_sha256")
    refs = doc["refs"]
    require(isinstance(refs, dict), "invalid refs")
    allowed = {ref_name(task_id, role, slot) for role in REVIEW_ROLES for slot in ("full", "latest")}
    for name, oid in refs.items():
        require(name in allowed, f"disallowed ref in state: {name}")
        validate_oid(oid, fmt, f"refs[{name}]")


def empty_role() -> dict:
    return {
        "last_full_tree": None,
        "last_full_policy_id": None,
        "last_full_risk": None,
        "last_reviewed_tree": None,
        "last_reviewed_policy_id": None,
        "last_reviewed_risk": None,
        "incremental_count": 0,
        "last_verdict": None,
        "last_scope": None,
        "last_session_mode": None,
        "last_candidate_tree": None,
        "last_receipt_id": None,
        "prior_provider": None,
        "session_ref": None,
    }


def open_finding_ids(state: dict) -> list[str]:
    return sorted(fid for fid, f in state["findings"].items() if f["status"] in UNRESOLVED_STATUSES)


def required_roles_for_risk(risk: str) -> list[str]:
    if risk == "HIGH":
        return ["security", "contract_review"]
    if risk == "MEDIUM":
        return ["contract_review"]
    return []


def compute_next_review(state: dict) -> dict:
    risk = state["highest_risk"]
    if state["closed"]:
        return {"required": False, "reason": "task_closed", "scope": None, "roles": []}
    if state["pending_handoff"] is not None or not state["writer"]["active"]:
        return {"required": True, "reason": "pending_handoff", "scope": None, "roles": []}
    if state["candidate"] is None:
        return {"required": True, "reason": "no_candidate", "scope": None, "roles": required_roles_for_risk(risk)}
    if risk == "LOW":
        return {"required": False, "reason": "low_self_check_only", "scope": None, "roles": []}
    cand_tree = state["candidate"]["tree"]
    cand_policy = state["candidate"]["policy_id"]
    cand_risk = state["candidate"]["risk"]
    policy_id = state["policy_id"]
    req_roles = required_roles_for_risk(risk)
    # Check policy/risk mismatch on active candidate
    if cand_policy != policy_id or cand_risk != risk:
        return {"required": True, "reason": "policy_or_risk_changed", "scope": "FULL", "session_mode": "FRESH", "roles": req_roles}
    # Check missing or stale full baselines (policy or risk changed since last FULL)
    missing_full = [
        r for r in req_roles
        if state["roles"][r]["last_full_tree"] is None
        or state["roles"][r]["last_full_policy_id"] != policy_id
        or state["roles"][r]["last_full_risk"] != risk
    ]
    if missing_full:
        return {"required": True, "reason": "missing_or_stale_full_baseline", "scope": "FULL", "session_mode": "FRESH", "roles": missing_full}
    # Check if already accepted for this exact candidate
    ev = state["candidate"]["evidence"]
    ev_ok = bool(ev and ev["verified"] and ev["regression_verdict"] == "PASS")
    unresolved = open_finding_ids(state)
    if risk == "HIGH":
        full_approved = []
        approving_rcs = []
        for role in req_roles:
            r = state["roles"][role]
            rc = _get_matching_receipt(state, r["last_receipt_id"], role, cand_tree, risk, policy_id)
            if (
                r["last_candidate_tree"] == cand_tree
                and r["last_scope"] == "FULL"
                and r["last_session_mode"] == "FRESH"
                and r["last_verdict"] == "APPROVE"
                and rc is not None
            ):
                full_approved.append(role)
                approving_rcs.append(rc)
        independent_pair = (
            len(approving_rcs) == 2
            and approving_rcs[0]["reviewer_id"] != approving_rcs[1]["reviewer_id"]
            and (
                approving_rcs[0]["session_ref"] is None
                or approving_rcs[1]["session_ref"] is None
                or approving_rcs[0]["session_ref"] != approving_rcs[1]["session_ref"]
            )
        )
        if set(full_approved) == set(req_roles) and independent_pair and not unresolved and ev_ok:
            return {"required": False, "reason": "accepted_high_fresh_full", "scope": None, "roles": []}
        # Determine whether incremental is still allowed on this candidate
        ar = state["active_round"]
        active_incr_same = bool(ar and ar.get("candidate_tree") == cand_tree and ar.get("scope") == "INCREMENTAL")
        limit = INCR_LIMITS["HIGH"]
        if state["task_incremental_streak"] >= limit and not active_incr_same:
            return {"required": True, "reason": "incremental_limit_exhausted", "scope": "FULL", "session_mode": "FRESH", "roles": req_roles}
        if any(state["roles"][r]["incremental_count"] >= limit for r in req_roles) and not active_incr_same:
            return {"required": True, "reason": "role_incremental_limit_exhausted", "scope": "FULL", "session_mode": "FRESH", "roles": req_roles}
        missing = [r for r in req_roles if r not in full_approved] or list(req_roles)
        return {"required": True, "reason": "high_requires_fresh_full_pair", "scope": "FULL", "session_mode": "FRESH", "roles": missing}
    # MEDIUM
    cr = state["roles"]["contract_review"]
    if (
        cr["last_candidate_tree"] == cand_tree
        and cr["last_verdict"] == "APPROVE"
        and _get_matching_receipt(state, cr["last_receipt_id"], "contract_review", cand_tree, risk, policy_id) is not None
        and not unresolved
        and ev_ok
    ):
        return {"required": False, "reason": "accepted_medium", "scope": None, "roles": []}
    limit = INCR_LIMITS["MEDIUM"]
    if state["task_incremental_streak"] >= limit or cr["incremental_count"] >= limit:
        return {"required": True, "reason": "incremental_limit_exhausted", "scope": "FULL", "session_mode": "FRESH", "roles": ["contract_review"]}
    return {"required": True, "reason": "review_required", "scope": "INCREMENTAL_OR_FULL", "roles": ["contract_review"]}


def _get_matching_receipt(state: dict, receipt_id: str | None, role: str, cand_tree: str, risk: str, policy_id: str) -> dict | None:
    if receipt_id is None:
        return None
    ev = state["candidate"]["evidence"]
    if ev is None:
        return None
    for rc in state["receipts"]:
        if rc["receipt_id"] == receipt_id:
            if (
                rc["role"] == role
                and rc["candidate_tree"] == cand_tree
                and rc["candidate_digest"] == state["candidate"]["digest"]
                and rc["risk"] == risk
                and rc["policy_id"] == policy_id
                and rc["purpose"] == "review"
                and rc["verdict"] == "APPROVE"
                and rc["verdict_eligible"] is True
                and rc["evidence_rel"] == ev["report_rel"]
                and rc["evidence_sha256"] == ev["report_sha256"]
                and rc.get("cycle_receipt_sha256") == ev.get("cycle_receipt_sha256")
                and (risk != "HIGH" or (rc["scope"] == "FULL" and rc["session_mode"] == "FRESH"))
            ):
                return rc
            return None
    return None


def _verify_receipt_files(task_fd: int, state: dict) -> list[str]:
    """Cross-check immutable evidence/receipt-<id>.json contents against inline state and role summaries."""
    errors: list[str] = []
    by_id: dict[str, dict] = {}
    for rc in state["receipts"]:
        rid = rc["receipt_id"]
        by_id[rid] = rc
        try:
            raw_rc = verify_evidence_file(task_fd, rc["receipt_rel"], rc["receipt_sha256"], max_bytes=MAX_JSON_BYTES)
            parsed_rc = strict_json_loads(raw_rc, max_bytes=MAX_JSON_BYTES)
        except ReviewError as exc:
            errors.append(f"receipt file integrity error ({rid}): {exc}")
            continue
        expected_rc = {k: v for k, v in rc.items() if k not in ("receipt_rel", "receipt_sha256")}
        if parsed_rc != expected_rc:
            errors.append(f"receipt content mismatch against state JSON ({rid})")
    unresolved = set(open_finding_ids(state))
    for role in REVIEW_ROLES:
        r = state["roles"][role]
        rid = r["last_receipt_id"]
        if rid is None:
            continue
        rc = by_id.get(rid)
        if rc is None:
            errors.append(f"role {role} references missing receipt {rid}")
            continue
        if (
            rc["role"] != role
            or rc["verdict"] != r["last_verdict"]
            or rc["scope"] != r["last_scope"]
            or rc["session_mode"] != r["last_session_mode"]
            or rc["candidate_tree"] != r["last_candidate_tree"]
            or rc["client"] != r["prior_provider"]
            or rc["session_ref"] != r["session_ref"]
        ):
            errors.append(f"role {role} summary disagrees with receipt {rid}")
        # Findings owned by this role that were open at its latest receipt must still be unresolved.
        for fid in rc["open_findings"]:
            fentry = state["findings"].get(fid)
            if fentry is None:
                errors.append(f"finding {fid} referenced by receipt {rid} missing from state")
            elif fentry["role"] == role and fid not in unresolved:
                errors.append(f"finding {fid} open in latest {role} receipt {rid} is not unresolved")
    return errors


def _evaluate_acceptance(task_fd: int, repo: Path, state: dict, live_repo: dict | None = None,
                         *, published_commit=None) -> dict:
    drift = verify_refs_match_state(repo, state)
    temp_files = detect_temp_artifacts(task_fd)
    unresolved = open_finding_ids(state)
    integrity_issues: list[str] = list(drift)
    review_issues: list[str] = []
    if temp_files:
        integrity_issues.append("interrupted save temp files present: " + ", ".join(temp_files))
    # Cross-check stored receipt files (digest, full parsed JSON contents, and role summaries).
    integrity_issues.extend(_verify_receipt_files(task_fd, state))
    if state["closed"]:
        review_issues.append("task is closed")
    if state["pending_handoff"] is not None or not state["writer"]["active"]:
        review_issues.append("pending handoff / no active writer")
    cand = state["candidate"]
    ev_info = {"regression_verdict": "MISSING", "release_readiness": "MISSING", "verified": False, "coverage_only_block": False}
    if cand is None:
        review_issues.append("no candidate recorded")
    else:
        if live_repo is not None:
            if live_repo["checkout_path"] != state["checkout_path"]:
                integrity_issues.append("checkout path mismatch")
            if live_repo["git_common_dir"] != state["git_common_dir"]:
                integrity_issues.append("git common dir mismatch")
            if live_repo["branch"] != state["branch"]:
                integrity_issues.append("branch changed")
            if live_repo["head"] != state["base_commit"] or live_repo["head_tree"] != state["base_tree"]:
                integrity_issues.append("base HEAD or tree changed")
            try:
                live_digest = verify_index_matches_worktree(repo, Path(live_repo["git_dir"]), state["object_format"])
                if live_digest != cand["digest"]:
                    integrity_issues.append("live input digest differs from candidate")
                if not current_index_tree_matches(repo, cand["tree"], state["object_format"]):
                    integrity_issues.append("live index tree differs from candidate")
            except ReviewError as exc:
                integrity_issues.append(str(exc))
        ev = cand["evidence"]
        if ev is None:
            review_issues.append("missing regression evidence")
        else:
            try:
                raw_report = verify_evidence_file(task_fd, ev["report_rel"], ev["report_sha256"])
                res = verify_regression_report(repo, raw_report, cand["head"], cand["digest"], ev["exit_code"],
                                               frozen_tree=cand["tree"] if published_commit else None)
                if ev["verified"] and res["regression_passed"]:
                    _require_settled(task_fd, state, cand, res, published_commit=published_commit)
                ev_info = {
                    "regression_verdict": res["regression_verdict"],
                    "release_readiness": res["release_readiness"],
                    "reason": res["reason"],
                    "verified": res["regression_passed"],
                    "coverage_only_block": res["coverage_only_block"],
                    "report_rel": ev["report_rel"],
                    "report_sha256": ev["report_sha256"],
                }
                if not ev["verified"] or not res["regression_passed"]:
                    review_issues.append(f"regression not PASS ({res['regression_verdict']}/{res['release_readiness']})")
            except ReviewError as exc:
                ev_info = {"regression_verdict": "INVALID", "release_readiness": "INVALID", "verified": False, "coverage_only_block": False, "error": str(exc)}
                integrity_issues.append(str(exc))
    if unresolved:
        review_issues.append("open findings: " + ", ".join(unresolved))
    issues = integrity_issues + review_issues
    integrity_error = bool(integrity_issues)
    nxt = compute_next_review(state)
    risk = state["highest_risk"]
    if risk == "LOW":
        review_ok = not issues
    else:
        review_ok = not nxt["required"] and not issues
    if review_ok:
        status = "accepted"
    elif drift:
        status = "drift_blocked"
    elif integrity_error:
        status = "integrity_error"
    elif nxt["required"] or unresolved or state["pending_handoff"] is not None:
        status = "awaiting_review"
    else:
        status = "blocked"
    return {
        "accepted": review_ok,
        "integrity_error": integrity_error,
        "review_status": status,
        "highest_risk": risk,
        "regression_verdict": ev_info["regression_verdict"],
        "release_readiness": ev_info["release_readiness"],
        "coverage_only_block": ev_info.get("coverage_only_block", False),
        "publication_authority": False,
        "open_findings": unresolved,
        "drift_issues": drift,
        "interrupted_saves": temp_files,
        "issues": issues,
        "integrity_issues": integrity_issues,
        "review_issues": review_issues,
        "next_review": nxt,
        "evidence": ev_info,
        "attestation_notice": ATTESTATION_NOTICE,
    }


def _check_writer(state: dict, actor_id: str, client: str, expected_generation: int) -> None:
    require(not state["closed"], "task is closed")
    require(state["pending_handoff"] is None and state["writer"]["active"], "no active writer (pending handoff)")
    require(state["generation"] == expected_generation, f"stale generation (expected {state['generation']}, got {expected_generation})")
    require(state["writer"]["id"] == actor_id and state["writer"]["client"] == client, "caller is not the active writer")


# ---------------------------------------------------------------------------
# Commands
# ---------------------------------------------------------------------------


def cmd_init(args) -> dict:
    task_id = validate_task_id(args.task)
    repo_info = inspect_repo(args.repo)
    state_root = resolve_state_root(args.state_root)
    task_path_candidate = state_root / "revolution-drive-dev" / "tasks" / task_id
    _ensure_not_overlapping(
        task_path_candidate,
        [Path(repo_info["checkout_path"]), Path(repo_info["git_dir"]), Path(repo_info["git_common_dir"])],
    )
    require(args.repository and REPO_RE.fullmatch(args.repository), "invalid --repository")
    require(args.risk in RISK_ORDER, "invalid --risk")
    require(args.client in CLIENTS, "invalid --client")
    writer_id = validate_id(args.writer, "writer")
    policy_id = validate_id(args.policy_id, "policy_id")
    risk_reason = validate_nonempty_str(args.risk_reason, "risk_reason", 1024)
    scope_desc = validate_nonempty_str(args.scope, "scope", 1024)
    # Opening private state must permit a checkpoint of partial staging. Frozen
    # candidates still require a complete, matching index at every evidence gate.
    check_no_unfinished_ops(Path(repo_info["git_dir"]))
    require(not git_bytes(Path(repo_info["checkout_path"]), "ls-files", "-u", "-z"), "unmerged paths in index")
    now = utc_now()
    with open_task_context(state_root, task_id, write=True, create_task=True) as (task_fd, task_path):
        try:
            os.stat(STATE_FILE, dir_fd=task_fd, follow_symlinks=False)
        except FileNotFoundError:
            pass
        else:
            raise ReviewError(f"task already initialized: {task_id}")
        require(PAIR_FILE not in os.listdir(task_fd), "paired review record missing")
        _check_budget_continuity(task_fd)
        # Preserve existing POSTEP-PL.md if present (never overwrite).
        prog_sha = check_existing_progress_log(task_fd)
        existing_refs = list_task_refs(Path(repo_info["checkout_path"]), task_id, repo_info["object_format"])
        require(not existing_refs, f"existing review refs found for task {task_id}; refuse overwrite")
        _open_sub_dir_nofollow(task_fd, EVIDENCE_DIR, create=True)
        state = {
            "schema_version": SCHEMA_VERSION,
            "task_id": task_id,
            "scope_description": scope_desc,
            "repository": args.repository,
            "checkout_path": repo_info["checkout_path"],
            "git_dir": repo_info["git_dir"],
            "git_common_dir": repo_info["git_common_dir"],
            "object_format": repo_info["object_format"],
            "branch": repo_info["branch"],
            "base_commit": repo_info["head"],
            "base_tree": repo_info["head_tree"],
            "policy_id": policy_id,
            "highest_risk": args.risk,
            "risk_reason": risk_reason,
            "coordinator": {"client": args.client, "id": writer_id},
            "writer": {"client": args.client, "id": writer_id, "active": True},
            "writer_history": [{"client": args.client, "id": writer_id}],
            "generation": 1,
            "updated_at": now,
            "closed": False,
            "closed_at": None,
            "pending_handoff": None,
            "candidate": None,
            "published": None,
            "roles": {r: empty_role() for r in REVIEW_ROLES},
            "task_incremental_streak": 0,
            "active_round": None,
            "rounds": [],
            "receipts": [],
            "findings": {},
            "counters": {
                "local_runs_started": 0,
                "local_runs_limit": DEFAULT_LOCAL_RUN_LIMIT,
                "attempt_streaks": {},
                "attempt_limit": DEFAULT_ATTEMPT_LIMIT,
                "time_limit_minutes": DEFAULT_TIME_LIMIT_MINUTES,
                "elapsed_minutes": 0,
                "task_started_at": now,
                "progress_log_rel": PROGRESS_FILE,
                "progress_log_sha256": prog_sha,
            },
            "refs": {},
        }
        write_state_file(task_fd, state)
    return {
        "ok": True,
        "command": "init",
        "task_id": task_id,
        "state_dir": str(task_path),
        "generation": 1,
        "base_commit": repo_info["head"],
        "base_tree": repo_info["head_tree"],
        "highest_risk": args.risk,
        "progress_log_preserved": prog_sha is not None,
        "publication_authority": False,
    }


def cmd_status(args) -> dict:
    task_id = validate_task_id(args.task)
    state_root = resolve_state_root(args.state_root)
    with open_task_context(state_root, task_id, write=False) as (task_fd, task_path):
        state = read_state_file(task_fd)
        repo = Path(state["checkout_path"])
        check_local_git_config(repo)
        drift = verify_refs_match_state(repo, state)
        temp_files = detect_temp_artifacts(task_fd)
        cand = state["candidate"]
        ev_summary = None
        if cand and cand["evidence"]:
            ev = cand["evidence"]
            try:
                verify_evidence_file(task_fd, ev["report_rel"], ev["report_sha256"])
                ev_ok = True
            except ReviewError:
                ev_ok = False
            ev_summary = {
                "present": ev_ok,
                "verified": ev["verified"] and ev_ok,
                "regression_verdict": ev["regression_verdict"],
                "release_readiness": ev["release_readiness"],
                "report_rel": ev["report_rel"],
            }
    return {
        "ok": True,
        "command": "status",
        "task_id": task_id,
        "state_dir": str(task_path),
        "generation": state["generation"],
        "closed": state["closed"],
        "highest_risk": state["highest_risk"],
        "policy_id": state["policy_id"],
        "base_commit": state["base_commit"],
        "base_tree": state["base_tree"],
        "candidate_tree": cand["tree"] if cand else None,
        "candidate_digest": cand["digest"] if cand else None,
        "writer": state["writer"],
        "pending_handoff": state["pending_handoff"],
        "task_incremental_streak": state["task_incremental_streak"],
        "roles": {
            role: {
                "last_full_tree": r["last_full_tree"],
                "last_reviewed_tree": r["last_reviewed_tree"],
                "incremental_count": r["incremental_count"],
                "last_verdict": r["last_verdict"],
                "last_scope": r["last_scope"],
                "prior_provider": r["prior_provider"],
            }
            for role, r in state["roles"].items()
        },
        "open_findings": open_finding_ids(state),
        "drift_issues": drift,
        "interrupted_saves": temp_files,
        "counters": state["counters"],
        "evidence": ev_summary,
        "next_review": compute_next_review(state),
        "publication_authority": False,
        "attestation_notice": ATTESTATION_NOTICE,
    }


def _checkpoint_candidate(task_fd: int, state: dict, repo_info: dict, payload: dict) -> dict:
    repo = Path(repo_info["checkout_path"])
    require(repo_info["checkout_path"] == state["checkout_path"], "checkout path mismatch")
    require(repo_info["git_common_dir"] == state["git_common_dir"], "git common dir mismatch")
    require(repo_info["branch"] == state["branch"], "branch mismatch")
    require(repo_info["head"] == state["base_commit"], "base commit changed")
    require(repo_info["head_tree"] == state["base_tree"], "base tree changed")
    drift = verify_refs_match_state(repo, state)
    require(not drift, "ref drift detected: " + "; ".join(drift))
    digest = verify_index_matches_worktree(repo, Path(repo_info["git_dir"]), state["object_format"])
    tree = capture_index_tree(repo, state["object_format"])
    new_risk = payload.get("risk", state["highest_risk"])
    require(new_risk in RISK_ORDER, "invalid risk")
    require(RISK_ORDER[new_risk] >= RISK_ORDER[state["highest_risk"]], "risk downgrade forbidden")
    new_policy = validate_id(payload.get("policy_id", state["policy_id"]), "policy_id")
    risk_escalated = RISK_ORDER[new_risk] > RISK_ORDER[state["highest_risk"]]
    policy_changed = new_policy != state["policy_id"]
    prev_cand = state["candidate"]
    correction = prev_cand is not None and (prev_cand["tree"] != tree or prev_cand["digest"] != digest)
    # Optional regression evidence binding
    ev_record = None
    ev_name = None
    if "report_path" in payload and payload["report_path"] is not None:
        report_bytes = read_external_report(payload["report_path"])
        report_sha = sha256_bytes(report_bytes)
        exit_code = validate_int(payload.get("exit_code"), "exit_code", minimum=0)
        allow_blocked = validate_bool(payload.get("record_blocked_evidence", False), "record_blocked_evidence")
        try:
            ver = verify_regression_report(repo, report_bytes, repo_info["head"], digest, exit_code)
            worker = None
            if ver["regression_passed"]:
                pending = dict(head=repo_info["head"], tree=tree, digest=digest, policy_id=new_policy,
                               evidence=dict(report_sha256=report_sha, exit_code=exit_code))
                worker = _require_settled(task_fd, state, pending, ver, capturing=True)
            ev_name = f"report-g{state['generation'] + 1}-{report_sha[:12]}.json"
            ev_record = {
                "report_rel": f"{EVIDENCE_DIR}/{ev_name}",
                "report_sha256": report_sha,
                "exit_code": exit_code,
                "verified": ver["regression_passed"],
                "regression_verdict": ver["regression_verdict"],
                "release_readiness": ver["release_readiness"],
                "reason": ver["reason"],
            }
            if worker:
                ev_record["cycle_receipt_sha256"] = worker["receipt"]
        except ReviewError:
            if not allow_blocked:
                raise
            ev_name = f"blocked-report-g{state['generation'] + 1}-{report_sha[:12]}.json"
            ev_record = {
                "report_rel": f"{EVIDENCE_DIR}/{ev_name}",
                "report_sha256": report_sha,
                "exit_code": exit_code,
                "verified": False,
                "regression_verdict": "BLOCKED",
                "release_readiness": "BLOCKED",
                "reason": "invalid_or_stale_evidence",
            }
    elif prev_cand is not None and not correction and not policy_changed and not risk_escalated:
        ev_record = prev_cand["evidence"]
        if ev_record and ev_record["verified"]:
            raw = verify_evidence_file(task_fd, ev_record["report_rel"], ev_record["report_sha256"])
            _require_settled(task_fd, state, prev_cand, verify_regression_report(
                repo, raw, repo_info["head"], digest, ev_record["exit_code"]))
    now = utc_now()
    if risk_escalated:
        state["highest_risk"] = new_risk
        if "risk_reason" in payload:
            state["risk_reason"] = validate_nonempty_str(payload["risk_reason"], "risk_reason", 1024)
    if policy_changed:
        state["policy_id"] = new_policy
    if correction or risk_escalated or policy_changed or (prev_cand and ev_record != prev_cand["evidence"]):
        state["active_round"] = None
        state["published"] = None
    state["candidate"] = {
        "tree": tree,
        "head": repo_info["head"],
        "digest": digest,
        "policy_id": state["policy_id"],
        "risk": state["highest_risk"],
        "captured_at": now,
        "evidence": ev_record,
    }
    state["generation"] += 1
    state["updated_at"] = now
    if ev_name is not None:
        # A size refusal must not strand immutable evidence and block a retry.
        bounded_state_bytes(state)
        store_evidence_file(task_fd, ev_name, report_bytes)
    write_state_file(task_fd, state)
    return {
        "ok": True,
        "command": "checkpoint",
        "mode": "candidate",
        "task_id": state["task_id"],
        "generation": state["generation"],
        "candidate_tree": tree,
        "candidate_digest": digest,
        "correction": correction,
        "risk_escalated": risk_escalated,
        "policy_changed": policy_changed,
        "highest_risk": state["highest_risk"],
        "evidence": ev_record,
        "next_review": compute_next_review(state),
    }


def _apply_findings(state: dict, role: str, cand_tree: str, incoming: list, now: str) -> dict:
    require(isinstance(incoming, list), "findings must be a list")
    seen_in_receipt = set()
    updated_counts = {"NEW": 0, "OPEN": 0, "RESOLVED": 0, "REOPENED": 0}
    for item in incoming:
        require(isinstance(item, dict), "finding entry must be an object")
        fid = validate_id(item.get("id"), "finding.id")
        require(fid not in seen_in_receipt, f"duplicate finding id in receipt: {fid}")
        seen_in_receipt.add(fid)
        status = item.get("status")
        require(status in FINDING_STATUSES, f"invalid finding status: {status}")
        location = validate_nonempty_str(item.get("location"), f"finding {fid} location", 256)
        consequence = validate_nonempty_str(item.get("consequence"), f"finding {fid} consequence", 512)
        ev_text = validate_nonempty_str(item.get("evidence"), f"finding {fid} evidence", 512)
        existing = state["findings"].get(fid)
        if existing is None:
            require(status in ("NEW", "OPEN"), f"new finding {fid} must have status NEW or OPEN")
            state["findings"][fid] = {
                "id": fid,
                "role": role,
                "location": location,
                "consequence": consequence,
                "evidence": ev_text,
                "status": status,
                "opened_tree": cand_tree,
                "last_checked_tree": cand_tree,
                "updated_at": now,
                "history": [{
                    "tree": cand_tree,
                    "status": status,
                    "role": role,
                    "location": location,
                    "consequence": consequence,
                    "evidence": ev_text,
                    "at": now,
                }],
            }
            updated_counts[status] += 1
        else:
            require(existing["role"] == role, f"finding {fid} belongs to {existing['role']}, not {role}")
            new_status = status
            if existing["status"] == "RESOLVED" and status in ("NEW", "OPEN"):
                new_status = "REOPENED"
            existing["location"] = location
            existing["consequence"] = consequence
            existing["evidence"] = ev_text
            existing["status"] = new_status
            existing["last_checked_tree"] = cand_tree
            existing["updated_at"] = now
            existing["history"].append({
                "tree": cand_tree,
                "status": new_status,
                "role": role,
                "location": location,
                "consequence": consequence,
                "evidence": ev_text,
                "at": now,
            })
            updated_counts[new_status] += 1
    # Omitted earlier open IDs stay OPEN (never silently removed).
    return updated_counts


def _checkpoint_review(task_fd: int, state: dict, repo_info: dict, payload: dict) -> dict:
    repo = Path(repo_info["checkout_path"])
    require(repo_info["checkout_path"] == state["checkout_path"], "checkout path mismatch")
    require(repo_info["git_common_dir"] == state["git_common_dir"], "git common dir mismatch")
    require(repo_info["branch"] == state["branch"], "branch mismatch")
    require(repo_info["head"] == state["base_commit"], "base commit changed")
    require(repo_info["head_tree"] == state["base_tree"], "base tree changed")
    drift = verify_refs_match_state(repo, state)
    require(not drift, "ref drift detected: " + "; ".join(drift))
    cand = state["candidate"]
    require(cand is not None, "no candidate captured")
    live_digest = verify_index_matches_worktree(repo, Path(repo_info["git_dir"]), state["object_format"])
    require(live_digest == cand["digest"], "live input digest differs from captured candidate")
    require(current_index_tree_matches(repo, cand["tree"], state["object_format"]), "live index tree differs from candidate")

    receipt_id = validate_receipt_id(payload.get("receipt_id"))
    require(all(rc["receipt_id"] != receipt_id for rc in state["receipts"]), f"duplicate receipt_id: {receipt_id}")
    purpose = payload.get("purpose", "review")
    require(purpose in PURPOSES, "invalid purpose")
    require(purpose == "review", "pre_edit_consultation cannot be recorded as a review outcome")

    role = validate_role(payload.get("role"))
    scope = payload.get("scope")
    require(scope in SCOPES, "invalid scope")
    session_mode = payload.get("session_mode")
    require(session_mode in SESSION_MODES, "invalid session_mode")
    verdict = payload.get("verdict")
    require(verdict in VERDICTS, "invalid verdict")
    reviewer_client = payload.get("client")
    require(reviewer_client in CLIENTS, "invalid reviewer client")
    reviewer_id = validate_id(payload.get("reviewer_id"), "reviewer_id")
    session_ref = payload.get("session_ref")
    if session_ref is not None:
        session_ref = validate_nonempty_str(session_ref, "session_ref", 128)
    cand_tree = validate_oid(payload.get("candidate_tree"), state["object_format"], "candidate_tree")
    require(cand_tree == cand["tree"], "receipt candidate_tree does not match current candidate")
    # Never substitute current evidence for a late reviewer response.
    evidence = cand["evidence"] or {}
    identity = dict(base_commit=state["base_commit"], candidate_digest=cand["digest"],
                    report_sha256=evidence.get("report_sha256"),
                    cycle_receipt_sha256=evidence.get("cycle_receipt_sha256"))
    positive = verdict in ("APPROVE", "VERIFIED")
    require((not positive or evidence) and all(payload.get(k) == v for k, v in identity.items()
            if positive or k in payload), "reviewer must confirm this exact base, candidate and report")
    historical_writers = {w["id"] for w in state["writer_history"]}
    require(
        reviewer_id != state["writer"]["id"]
        and reviewer_id != state["coordinator"]["id"]
        and reviewer_id not in historical_writers,
        "self-review forbidden: writer or coordinator cannot review own work",
    )
    require(payload.get("reviewer_role") != "writer", "writer role cannot issue a review")
    if session_ref is not None and scope == "FULL" and session_mode == "FRESH":
        prior_refs = {rc["session_ref"] for rc in state["receipts"] if rc["session_ref"] is not None}
        require(session_ref not in prior_refs, "FRESH FULL review cannot reuse a prior session_ref")

    risk = state["highest_risk"]
    require(risk in ("MEDIUM", "HIGH"), "LOW tasks use coordinator self-check, not review approvals")
    if risk == "MEDIUM":
        require(role == "contract_review", "MEDIUM review requires contract_review role")
    if risk == "HIGH":
        for rc in state["receipts"]:
            if rc["candidate_tree"] == cand_tree and rc["role"] != role and rc["verdict"] != "BLOCKED":
                require(rc["reviewer_id"] != reviewer_id, "HIGH reviewers must be independent of one another")
                if session_ref is not None and rc["session_ref"] is not None:
                    require(rc["session_ref"] != session_ref, "HIGH reviewers cannot share session_ref")
    if scope == "FULL":
        require(session_mode == "FRESH", "FULL review requires FRESH session_mode")
        require(verdict != "VERIFIED", "VERIFIED is only valid for HIGH INCREMENTAL reviews")
    else:
        require(session_mode in ("RESUME", "RESTORE"), "INCREMENTAL review requires RESUME or RESTORE")
        rstate = state["roles"][role]
        require(
            rstate["last_full_tree"] is not None
            and rstate["last_full_policy_id"] == state["policy_id"]
            and rstate["last_full_risk"] == risk
            and rstate["last_reviewed_tree"] is not None
            and rstate["last_reviewed_policy_id"] == state["policy_id"]
            and rstate["last_reviewed_risk"] == risk,
            f"incremental review requires current full baseline for {role} under active policy and risk",
        )
        ar = state["active_round"]
        if ar is not None and ar.get("candidate_tree") == cand_tree and ar.get("scope") == "FULL":
            raise ReviewError("cannot run INCREMENTAL inside an active FULL round")
        same_incr_round = bool(ar and ar.get("candidate_tree") == cand_tree and ar.get("scope") == "INCREMENTAL")
        limit = INCR_LIMITS[risk]
        if not same_incr_round:
            require(state["task_incremental_streak"] < limit, f"incremental round limit reached ({limit}) for {risk}")
            require(rstate["incremental_count"] < limit, f"role incremental limit reached ({limit}) for {role}")
        elif role in ar["completed_roles"]:
            require(rstate["incremental_count"] < limit, f"role incremental limit reached ({limit}) for {role}")
        if risk == "HIGH" and verdict == "APPROVE":
            raise ReviewError("HIGH incremental review cannot APPROVE; use VERIFIED, CHANGES_REQUIRED, or BLOCKED")
        if risk == "MEDIUM" and verdict == "VERIFIED":
            raise ReviewError("VERIFIED is only valid for HIGH incremental reviews")

    now = utc_now()
    findings_input = payload.get("findings", [])
    if verdict != "BLOCKED":
        findings_counts = _apply_findings(state, role, cand_tree, findings_input, now)
    else:
        findings_counts = {"NEW": 0, "OPEN": 0, "RESOLVED": 0, "REOPENED": 0}
        require(not findings_input, "BLOCKED receipt must not modify finding statuses")

    ev = cand["evidence"]
    ev_verified = False
    if ev is not None:
        raw_report = verify_evidence_file(task_fd, ev["report_rel"], ev["report_sha256"])
        try:
            ver = verify_regression_report(repo, raw_report, cand["head"], cand["digest"], ev["exit_code"])
            ev_verified = ver["regression_passed"] and ev["verified"]
        except ReviewError:
            ev_verified = False
    if verdict in ("APPROVE", "VERIFIED"):
        require(ev_verified, f"{verdict} requires verified PASS regression evidence on exact candidate")
        _require_settled(task_fd, state, cand, ver)
    unresolved = open_finding_ids(state)
    if verdict == "VERIFIED":
        require(findings_counts["NEW"] == 0 and findings_counts["OPEN"] == 0 and findings_counts["REOPENED"] == 0,
                "VERIFIED cannot open or reopen blockers; use CHANGES_REQUIRED")
    if verdict == "APPROVE":
        # A fresh HIGH reviewer resolves its own blockers. Acceptance still checks both roles.
        blockers = ([fid for fid in unresolved if state["findings"][fid]["role"] == role]
                    if risk == "HIGH" and scope == "FULL" and session_mode == "FRESH" else unresolved)
        require(not blockers, "cannot APPROVE with unresolved findings: " + ", ".join(blockers))
    if verdict == "CHANGES_REQUIRED":
        require(bool(unresolved), "CHANGES_REQUIRED must leave at least one open finding")

    ref_updates: list[tuple[str, str, str]] = []
    z = zero_oid(state["object_format"])
    role_state = state["roles"][role]
    req_roles = required_roles_for_risk(risk)
    ar = state["active_round"]
    if ar is None or ar.get("candidate_tree") != cand_tree:
        ar = {
            "candidate_tree": cand_tree,
            "scope": None if verdict == "BLOCKED" else scope,
            "required_roles": req_roles,
            "completed_roles": {},
            "blocked_roles": {},
            "counted": False,
        }
        state["active_round"] = ar
    elif verdict != "BLOCKED":
        if ar["scope"] is None:
            ar["scope"] = scope
        elif ar["scope"] == "INCREMENTAL" and scope == "FULL":
            ar = {
                "candidate_tree": cand_tree,
                "scope": "FULL",
                "required_roles": req_roles,
                "completed_roles": {},
                "blocked_roles": {},
                "counted": False,
            }
            state["active_round"] = ar

    verdict_eligible = False
    if verdict == "BLOCKED":
        ar["blocked_roles"][role] = receipt_id
    else:
        ar["completed_roles"][role] = {"receipt_id": receipt_id, "verdict": verdict, "scope": scope, "session_mode": session_mode}
        ar["blocked_roles"].pop(role, None)
        if scope == "FULL":
            full_ref = ref_name(state["task_id"], role, "full")
            latest_ref = ref_name(state["task_id"], role, "latest")
            old_full = state["refs"].get(full_ref, z)
            old_latest = state["refs"].get(latest_ref, z)
            if old_full != cand_tree:
                ref_updates.append((full_ref, cand_tree, old_full))
            if old_latest != cand_tree:
                ref_updates.append((latest_ref, cand_tree, old_latest))
            role_state["last_full_tree"] = cand_tree
            role_state["last_full_policy_id"] = state["policy_id"]
            role_state["last_full_risk"] = risk
            role_state["last_reviewed_tree"] = cand_tree
            role_state["last_reviewed_policy_id"] = state["policy_id"]
            role_state["last_reviewed_risk"] = risk
            state["refs"][full_ref] = cand_tree
            state["refs"][latest_ref] = cand_tree
            verdict_eligible = verdict == "APPROVE"
            if all(
                rr in ar["completed_roles"] and ar["completed_roles"][rr]["scope"] == "FULL"
                for rr in req_roles
            ) and not ar["counted"]:
                state["task_incremental_streak"] = 0
                for rr in req_roles:
                    state["roles"][rr]["incremental_count"] = 0
                ar["counted"] = True
                state["rounds"].append({
                    "candidate_tree": cand_tree,
                    "scope": "FULL",
                    "completed_roles": dict(ar["completed_roles"]),
                    "at": now,
                })
        else:
            latest_ref = ref_name(state["task_id"], role, "latest")
            old_latest = state["refs"].get(latest_ref, z)
            if old_latest != cand_tree:
                ref_updates.append((latest_ref, cand_tree, old_latest))
            role_state["last_reviewed_tree"] = cand_tree
            role_state["last_reviewed_policy_id"] = state["policy_id"]
            role_state["last_reviewed_risk"] = risk
            state["refs"][latest_ref] = cand_tree
            role_state["incremental_count"] += 1
            if not ar["counted"]:
                state["task_incremental_streak"] += 1
                ar["counted"] = True
                state["rounds"].append({
                    "candidate_tree": cand_tree,
                    "scope": "INCREMENTAL",
                    "completed_roles": dict(ar["completed_roles"]),
                    "at": now,
                })
            else:
                if state["rounds"] and state["rounds"][-1]["candidate_tree"] == cand_tree and state["rounds"][-1]["scope"] == "INCREMENTAL":
                    state["rounds"][-1]["completed_roles"] = dict(ar["completed_roles"])
            verdict_eligible = risk == "MEDIUM" and verdict == "APPROVE"

        role_state["last_verdict"] = verdict
        role_state["last_scope"] = scope
        role_state["last_session_mode"] = session_mode
        role_state["last_candidate_tree"] = cand_tree
        role_state["last_receipt_id"] = receipt_id
        role_state["prior_provider"] = reviewer_client
        role_state["session_ref"] = session_ref

    receipt_record = {
        "receipt_id": receipt_id,
        "role": role,
        "purpose": purpose,
        "scope": scope,
        "session_mode": session_mode,
        "client": reviewer_client,
        "reviewer_id": reviewer_id,
        "session_ref": session_ref,
        "candidate_tree": cand_tree,
        "candidate_digest": cand["digest"],
        "policy_id": state["policy_id"],
        "risk": risk,
        "verdict": verdict,
        "verdict_eligible": verdict_eligible,
        "findings_counts": findings_counts,
        "open_findings": unresolved,
        "evidence_rel": ev["report_rel"] if ev else None,
        "evidence_sha256": ev["report_sha256"] if ev else None,
        "recorded_at": now,
        "generation": state["generation"] + 1,
    }
    if ev and "cycle_receipt_sha256" in ev:
        receipt_record["cycle_receipt_sha256"] = ev["cycle_receipt_sha256"]
    rc_bytes = canonical_json_bytes(receipt_record)
    require(len(rc_bytes) <= MAX_JSON_BYTES, "receipt exceeds size limit")
    rc_name = f"receipt-{receipt_id}.json"
    receipt_record["receipt_rel"] = f"{EVIDENCE_DIR}/{rc_name}"
    receipt_record["receipt_sha256"] = sha256_bytes(rc_bytes)
    state["receipts"].append(receipt_record)
    state["generation"] += 1
    state["updated_at"] = now

    bounded_state_bytes(state)
    store_evidence_file(task_fd, rc_name, rc_bytes)
    # 1. Update Git refs atomically BEFORE replacing review-state.json (fail-closed ordering)
    update_refs_transaction(repo, ref_updates, [], state["object_format"])
    # 2. Atomically replace review-state.json
    write_state_file(task_fd, state)
    return {
        "ok": True,
        "command": "checkpoint",
        "mode": "review",
        "task_id": state["task_id"],
        "generation": state["generation"],
        "receipt_id": receipt_id,
        "receipt_rel": receipt_record["receipt_rel"],
        "role": role,
        "scope": scope,
        "session_mode": session_mode,
        "verdict": verdict,
        "verdict_eligible": verdict_eligible,
        "task_incremental_streak": state["task_incremental_streak"],
        "role_incremental_count": role_state["incremental_count"],
        "open_findings": unresolved,
        "next_review": compute_next_review(state),
        "publication_authority": False,
        "attestation_notice": ATTESTATION_NOTICE,
    }


def cmd_checkpoint(args) -> dict:
    task_id = validate_task_id(args.task)
    state_root = resolve_state_root(args.state_root)
    payload = strict_json_loads(read_private_input(args.input))
    require(isinstance(payload, dict), "checkpoint input must be a JSON object")
    actor_id = validate_id(args.writer, "writer")
    require(args.client in CLIENTS, "invalid --client")
    expected_gen = validate_int(args.expected_generation, "expected_generation", minimum=1)
    with open_task_context(state_root, task_id, write=True) as (task_fd, _task_path):
        require(HANDOFF_TX not in os.listdir(task_fd), "finish interrupted handoff")
        state = read_state_file(task_fd)
        _linked(task_fd, state)
        _check_writer(state, actor_id, args.client, expected_gen)
        repo_info = inspect_repo(args.repo or state["checkout_path"])
        if args.mode == "candidate":
            return _checkpoint_candidate(task_fd, state, repo_info, payload)
        if args.mode == "review":
            return _checkpoint_review(task_fd, state, repo_info, payload)
        raise ReviewError(f"unsupported checkpoint mode: {args.mode}")


def cmd_diff(args) -> dict:
    task_id = validate_task_id(args.task)
    state_root = resolve_state_root(args.state_root)
    with open_task_context(state_root, task_id, write=False) as (task_fd, _task_path):
        state = read_state_file(task_fd)
        repo = Path(state["checkout_path"])
        check_local_git_config(repo)
        drift = verify_refs_match_state(repo, state)
        require(not drift, "ref drift detected: " + "; ".join(drift))
        cand = state["candidate"]
        require(cand is not None, "no candidate captured")
        fmt = state["object_format"]
        result = {
            "ok": True,
            "command": "diff",
            "task_id": task_id,
            "candidate_tree": cand["tree"],
            "base_to_candidate": diff_summary(repo, state["base_tree"], cand["tree"], fmt),
        }
        if args.role is not None:
            role = validate_role(args.role)
            r = state["roles"][role]
            result["role"] = role
            result["role_full_to_candidate"] = diff_summary(repo, r["last_full_tree"], cand["tree"], fmt)
            result["role_latest_to_candidate"] = diff_summary(repo, r["last_reviewed_tree"], cand["tree"], fmt)
            if args.detail:
                if r["last_reviewed_tree"] is not None:
                    result["latest_to_candidate_patch"] = diff_patch(repo, r["last_reviewed_tree"], cand["tree"], fmt)
                else:
                    result["latest_to_candidate_patch"] = {"truncated": False, "bytes": 0, "patch": None, "baseline_present": False}
        elif args.detail:
            result["base_to_candidate_patch"] = diff_patch(repo, state["base_tree"], cand["tree"], fmt)
        return result


def _require_settled(task_fd, state, cand, verified, *, published_commit=None, capturing=False):
    if _ops().LEDGER_FILE not in os.listdir(task_fd):
        return
    try:
        return _source_process(task_fd, dict(state, candidate=cand, policy_id=cand["policy_id"]), None,
                               verified=verified, published_commit=published_commit, capturing=capturing)
    except (ValueError, KeyError, TypeError, OSError) as exc:
        raise ReviewError(f"unverified test cycle: {exc}") from None


def check_cycle_plan(ledger, run, launch, plan):
    """Match the selected FULL to the pre-spawn debit, including a replacement's original edit."""
    entry = ledger["reservations"][run]
    execution = launch.get("execution") or {}
    edit = entry.get("for_edit", run)
    require(all("pilot" not in item for item in (entry, execution, plan or {})),
            "archived measurements cannot verify an active cycle")
    frozen = ledger["candidates"].get(edit)
    require(frozen and edit in ledger["write_intents"] and launch["reservation_id"] == launch["launch_id"] == run
            and frozen["reservation_id"] == edit and frozen["candidate_digest"] == launch["candidate_digest"]
            and plan and execution.get("report"), "missing frozen cycle or report")
    core = {k: v for k, v in plan.items() if k != "plan_id"}
    flags = plan.get("flags", {})
    require(plan.get("task_id") == ledger["task_id"] and plan.get("base_commit") == ledger["base_commit"]
            and plan.get("chosen_level") == entry["level"] == launch["level"] == "FULL"
            and plan.get("blocked") is False and plan.get("policy_id")
            and flags.get("purpose") == entry["purpose"] and flags.get("reservation") == run
            and execution.get("plan_id") == plan.get("plan_id")
            == sha256_bytes(json.dumps(core, sort_keys=True, separators=(",", ":")).encode()),
            "FULL plan differs from launch")


def _cycle_summary(task_fd, cycle):
    """Use the exact ledger ID, including ':' on retries, never a caller path."""
    run = validate_id(cycle["launch"], "cycle launch")
    folder = _open_sub_dir_nofollow(task_fd, EVIDENCE_DIR)
    try:
        raw = _read_private_file_dirfd(folder, run + "-verified.json", max_bytes=MAX_REPORT_BYTES)
    finally:
        os.close(folder)
    require(sha256_bytes(raw) == cycle["summary_sha256"], "cycle summary digest mismatch")
    return strict_json_loads(raw)


def _source_process(task_fd, state, tools, *, verified=None, published_commit=None, closing_ledger=None, capturing=False):
    """Legacy review-only records can model a comparison but never prove an actual worker."""
    ops = _ops()
    if ops.LEDGER_FILE not in os.listdir(task_fd):
        return {"source": "review-only", "process_verified": False}
    ledger = closing_ledger if closing_ledger is not None else _linked(task_fd, state, published_commit=published_commit)
    require(published_commit is not None or not ops.owner_stopped(ledger), "owner STOP precludes acceptance")
    cand = state["candidate"]
    ev = cand["evidence"]
    require(not ops.outstanding(ledger) and not ops.terminal_full_pending(ledger), "unsettled test obligations")
    cycle = next((e["detail"] for e in reversed(ledger["events"]) if e["op"] == "verified_cycle"), None)
    require(cycle is not None and cycle["regression"] == "PASS"
            and cycle["report_sha256"] == ev["report_sha256"], "missing current verified FULL")
    # A -> B -> A can reproduce the report bytes. Only capture can bind a new process.
    require(capturing or ev.get("cycle_receipt_sha256") == cycle["receipt_sha256"],
            "candidate belongs to another FULL cycle")
    run = cycle["launch"]
    launch = ledger["launches"][run]
    original = ledger["reservations"][launch["reservation_id"]].get("for_edit") or run
    frozen = ledger["candidates"][original]
    require(frozen["tree_oid"] == cand["tree"] and frozen["candidate_digest"] == cand["digest"]
            and cand["head"] == ledger["base_commit"], "wrong frozen input")
    summary = _cycle_summary(task_fd, cycle)
    evidence_fd = _open_sub_dir_nofollow(task_fd, EVIDENCE_DIR)
    try:
        plan = strict_json_loads(_read_private_file_dirfd(evidence_fd, run + "-plan.json"))
    finally:
        os.close(evidence_fd)
    check_cycle_plan(ledger, run, launch, plan)
    plan_id = plan.pop("plan_id")
    require(plan_id == summary["plan_id"] == cycle["plan_id"]
            == sha256_bytes(json.dumps(plan, sort_keys=True, separators=(",", ":")).encode())
            and plan["chosen_level"] == "FULL" and not plan["blocked"]
            and plan["base_commit"] == ledger["base_commit"] and plan["policy_id"] == state["policy_id"]
            and summary["task"] == plan["task_id"] == state["task_id"] and summary["launch"] == run
            and summary["tree"] == cand["tree"] and summary["digest"] == cand["digest"]
            and summary["level"] == "FULL" and summary["report_sha256"] == ev["report_sha256"]
            and summary["receipt_sha256"] == cycle["receipt_sha256"] and not summary["lost_checks"]
            and summary["verified"] == verified and verified["regression_passed"], "invalid verified FULL evidence")
    fd = _open_sub_dir_nofollow(task_fd, ops.RUNS_DIR)
    try:
        raw = _read_private_file_dirfd(fd, run + ".receipt.json")
        receipt = strict_json_loads(raw)
        require(sha256_bytes(raw) == cycle["receipt_sha256"] and launch["status"] == "completed"
                and launch["level"] == "FULL" and receipt["outcome"] == launch["outcome"]
                and receipt["outcome"] in ("PASS", "COVERAGE_GAP") and receipt["timed_out"] is False
                and receipt["report_sha256"] == launch["report_sha256"] == ev["report_sha256"]
                and receipt["returncode"] == ev["exit_code"] and receipt["candidate_digest"] == cand["digest"]
                and receipt.get("worker_clock") == launch.get("worker_clock")
                and receipt["execution"]["head"] == state["base_commit"]
                and receipt["execution"]["argv"] == ["bash", "scripts/test-regression.sh"]
                and all(receipt[k] == launch[k] for k in ("execution", "launch_id", "pid", "boot_id", "starttime",
                                                          "candidate_digest", "reservation_id")), "wrong worker")
        for suffix, key in (("err", "stderr"), ("out", "stdout")):
            stream, truncated = ops._read_bounded_dirfd(fd, run + "." + suffix)
            require(not truncated and not receipt[key + "_truncated"]
                    and receipt[key + "_sha256"] == sha256_bytes(stream), "unverified worker log")
        rows = [strict_json_loads(line[18:]) for line in stream.splitlines() if line.startswith(b"RD_RESOURCES_JSON ")]
        require(len(rows) == 1 and rows[0]["engine"] == "classic" and rows[0]["workload_kind"] == "FULL"
                and rows[0]["profile"] == "local" and rows[0]["policy_id"] == state["policy_id"]
                and (tools is None or tools["rustc"].split()[1] == rows[0]["toolchain"]), "wrong original toolchain or policy")
        require(receipt["execution"].get("environment_digest") == validation_environment(Path(state["checkout_path"])),
                "validation environment changed")
        if tools is not None:
            require(not ledger["paused"] and not ledger["closed"] and not ledger["pending_handoff"]
                    and ledger["writer"]["active"] and not any(l["status"] == "running" for l in ledger["launches"].values()),
                    "paused or busy task")
        return dict(source=run, process_verified=True, receipt=cycle["receipt_sha256"], environment=rows[0])
    finally:
        os.close(fd)


def validation_environment(repo):
    """Sample material local inputs independently at launch and at each reuse gate."""
    import platform
    import shutil
    binaries = {}
    system = "/usr/bin:/bin"
    rust = ("rustc", "rustdoc", "cargo", "rustfmt", "clippy-driver", "cargo-fmt", "cargo-clippy")
    isolated = ("git", "python3", "bash", "sh", "gdbus", "dbus-run-session", "dbus-daemon", "xvfb-run", "Xvfb",
                "xauth", "desktop-file-validate", "appstreamcli", "glib-compile-resources",
                "pkg-config", "cc", "gcc", "ld", "ar", "as", "awk", "xargs", "chmod", "mkdir",
                "getopt", "mktemp", "mcookie", "sed", "grep", "head", "tr", "cat", "cp", "rm",
                "env", "touch", "stty", "sleep", "which", "dirname", "readlink", "true")
    search = system
    settings = {k: os.environ[k] for k in ("RD_TARGET", "RD_LOCAL_INCREMENTAL", "CARGO_HOME",
                                            "RD_LOCAL_NESTED_WORKERS") if k in os.environ}
    child = _ops()._scrub_child_env(dict(settings, GIT_OPTIONAL_LOCKS="0"))
    if shutil.which("rustup") and shutil.which("rustc") and not str(Path(shutil.which("rustc")).resolve()).startswith("/usr/"):
        root = sp.check_output(["rustc", "--print", "sysroot"], cwd=repo, env=child,
                               timeout=10, text=True).strip()
        search = str(Path(root) / "bin") + ":" + system
    sampled = {}
    for scope, tools, paths in (("host", ("git", "python3", "bwrap", "bash", "rustup", *rust), child["PATH"]),
                                ("sandbox", (*rust, *isolated), search)):
        for tool in tools:
            path = shutil.which(tool, path=paths)
            key = scope + "/" + tool
            if not path:
                binaries[key] = None
                continue
            resolved = Path(path).resolve()
            if resolved not in sampled:
                sampled[resolved] = [str(resolved), stat.S_IMODE(resolved.stat().st_mode),
                                     sha256_bytes(resolved.read_bytes())]
            binaries[key] = sampled[resolved]
    options = {k: os.environ.get(k) for k in ("RD_TARGET", "RD_LOCAL_INCREMENTAL", "CARGO_HOME",
                                               "RD_LOCAL_NESTED_WORKERS", "RUSTUP_TOOLCHAIN")}
    modes = {os.fsdecode(p): stat.S_IMODE((repo / os.fsdecode(p)).lstat().st_mode)
             for p in git_bytes(repo, "ls-files", "-z").split(b"\0") if p}
    return sha256_bytes(canonical_json_bytes([binaries, options, modes, platform.release(), platform.machine()]))


def _publication_context(task_fd, repo, state, *, published_commit=None):
    """Compare both checkouts with immutable local FULL and review evidence."""
    import platform
    cand = state["candidate"]
    ev = cand["evidence"]
    raw = verify_evidence_file(task_fd, ev["report_rel"], ev["report_sha256"])
    verified = verify_regression_report(repo, raw, state["base_commit"], cand["digest"], ev["exit_code"],
                                        frozen_tree=cand["tree"] if published_commit else None)
    require(verified["regression_passed"], "invalid original regression")
    doc = strict_json_loads(raw, max_bytes=MAX_REPORT_BYTES)
    tools = {}
    for tool in ("rustc", "cargo", "git"):
        # No script, build or dependency resolution in the checkout.
        tools[tool] = sp.check_output([tool, "--version"], cwd="/", timeout=10, text=True).strip()
    identity = {key: state[key] for key in ("task_id", "generation", "repository", "branch", "object_format",
                                            "base_commit", "base_tree", "scope_description", "policy_id", "highest_risk")}
    build_inputs = {}
    for name in git_bytes(repo, "ls-files", "-z").decode().split("\0"):
        if name and (name.endswith(("build.rs", "Cargo.toml")) or name in
                     {"Cargo.lock", "scripts/regression.py", "scripts/suite.py", "scripts/inputs.py",
                      "scripts/evidence.py", "scripts/rust-baseline.txt", "scripts/cases.json", "AGENTS.md"}):
            build_inputs[name] = sha256_bytes((repo / name).read_bytes())
    return dict(schema=1, **identity, digest=cand["digest"], tree=cand["tree"], report_sha256=ev["report_sha256"],
                receipts_sha256=sha256_bytes(canonical_json_bytes(state["receipts"])), tools=tools,
                system=list(platform.uname()[:1]) + [platform.release(), platform.machine(), platform.python_version()],
                build_inputs=build_inputs, original=verified, profile="classic", level="FULL",
                worker=_source_process(task_fd, state, tools, verified=verified, published_commit=published_commit),
                observed_sha256=sha256_bytes(canonical_json_bytes(doc["observed"])),
                coverage_sha256=sha256_bytes(canonical_json_bytes(doc["verdict"])))


def _publication_comparison(task_fd, repo, state, args, commit):
    """The readback is a coordinator observation, never independent publication permission."""
    cand = state["candidate"]
    info = inspect_repo(str(repo))
    require(info["branch"] == state["branch"] and info["head"] == commit and info["head_tree"] == cand["tree"],
            "local published identity differs")
    require(info["git_dir"] == state["git_dir"] and info["object_format"] == state["object_format"],
            "different checkout or object format")
    require(verify_index_matches_worktree(repo, Path(info["git_dir"]), info["object_format"]) == cand["digest"]
            and current_index_tree_matches(repo, cand["tree"], info["object_format"]), "different publication inputs")
    branch = state["branch"]
    repo_id = state["repository"]
    origin = "https://github.com/" + repo_id + ".git"
    require(git_line(repo, "remote", "get-url", "--all", "origin") == origin
            and git_line(repo, "remote", "get-url", "--push", "--all", "origin") == origin,
            "remote repository differs")
    tracking = "refs/remotes/origin/" + branch
    require(git_line(repo, "rev-parse", "--verify", tracking) == commit, "tracking reference differs")
    require(args.publication_proof is not None, "missing coordinator readback and original comparison")
    proof = strict_json_loads(read_private_input(args.publication_proof))
    require(isinstance(proof, dict) and set(proof) == {"before", "readback"}, "invalid comparison schema")
    rd = proof["readback"]
    require(isinstance(rd, dict) and type(rd.get("pr")) is int and rd["pr"] > 0, "missing PR identity")
    now = _publication_context(task_fd, repo, state, published_commit=commit)
    require(canonical_json_bytes(proof["before"]) == canonical_json_bytes(now),
            "policy, scope, toolchain, environment, receipts or coverage changed")
    expected = dict(source="github-plugin", repository=repo_id, branch=branch, head=commit, tree=cand["tree"],
                    parent=state["base_commit"], tracking=tracking, pr=args.expected_pr, target="dev",
                    pr_head=commit, task=state["task_id"], generation=state["generation"],
                    comparison_sha256=sha256_bytes(canonical_json_bytes(now)), metadata_effect="none")
    require(canonical_json_bytes(rd) == canonical_json_bytes(expected), "plugin or metadata proof differs")
    for path in now["build_inputs"]:
        if path.endswith("build.rs") and re.search(rb"(?i)\bgit\b|GITHUB_SHA|VERGEN|SOURCE_DATE_EPOCH|git_version",
                                                  (repo / path).read_bytes()):
            raise ReviewError("commit-dependent build input")
    import evidence
    with _temp_cwd(repo):
        _, losses = evidence.baseline(lambda *a: git_bytes(repo, *a))
    require(not losses, "history floor changed")
    return dict(before=now, readback=expected, observed_at=utc_now(), proof_sha256=sha256_bytes(canonical_json_bytes(proof)))


def _check_publication_equivalence(task_fd: int, repo: Path, state: dict, args) -> dict:
    pub_commit = validate_oid(args.published_commit, state["object_format"], "published commit")
    base_eval = _evaluate_acceptance(task_fd, repo, state, live_repo=None, published_commit=pub_commit)
    reasons = list(base_eval["issues"])
    # Preserve the accepted pre-publication record separately. The command
    # itself fails closed until all independent comparisons have succeeded.
    result = {
        **base_eval,
        "command": "verify",
        "publication_check": True,
        "published_commit": pub_commit,
        "candidate_accepted": base_eval["accepted"],
        "accepted": False,
        "review_status": "blocked" if base_eval["accepted"] else base_eval["review_status"],
        "structural_equivalent": False,
        "publication_equivalent": False,
        "review_equivalence_eligible": False,
        "review_receipts_retained": False,
        "test_reuse_eligible": False,
        "worker_verified": False,
        "comparison": None,
        "rollout_observation_only": True,
        "reconciliation_required": True,
        "publication_authorized": False,
        "new_head_local_regression_required": True,
        "new_head_ci_required": True,
        "report_relabeled": False,
        "reasons": reasons,
        "issues": reasons,
        "reuse_reasons": reasons,
    }
    if not base_eval["accepted"]:
        reasons.append("candidate state is not accepted for review reuse")
    if state["candidate"] is None:
        reasons.append("missing candidate")
        return result
    ctype = git_run(repo, ["cat-file", "-t", pub_commit], check=False)
    if ctype.returncode != 0 or ctype.stdout.decode().strip() != "commit":
        reasons.append("published object is not a local commit")
        return result
    headers = git_bytes(repo, "cat-file", "-p", pub_commit).split(b"\n\n", 1)[0].decode("utf-8", errors="replace").splitlines()
    trees = [h.split(" ", 1)[1] for h in headers if h.startswith("tree ")]
    parents = [h.split(" ", 1)[1] for h in headers if h.startswith("parent ")]
    if len(trees) != 1 or trees[0] != state["candidate"]["tree"]:
        reasons.append("published commit tree does not exactly match reviewed candidate tree")
    if len(parents) != 1:
        reasons.append(f"published commit must have exactly one parent (got {len(parents)})")
    elif parents[0] != state["base_commit"]:
        reasons.append("published commit parent does not match approved base_commit")
    result.update(published_tree=trees[0] if len(trees) == 1 else None,
                  published_parents=parents, structural_equivalent=not reasons)
    if not args.plugin_readback_verified:
        reasons.append("missing coordinator plugin_readback_verified attestation")
    if not args.metadata_impact_none:
        reasons.append("metadata impact not confirmed inert")
    if not args.scope_unchanged:
        reasons.append("scope change not excluded")
    if not args.branch_verified:
        reasons.append("branch identity not confirmed")
    if not all((args.allow_test_reuse, args.clean_worktree_verified, args.history_floor_verified,
                args.environment_unchanged)):
        reasons.append("missing explicit simulation request or comparison attestations")
    if reasons:
        return result
    try:
        comparison = _publication_comparison(task_fd, repo, state, args, pub_commit)
    except (ReviewError, KeyError, TypeError, ValueError, OSError, sp.SubprocessError) as exc:
        reasons.append(str(exc))
        return result
    # A legacy, review-only simulation can predict the test comparison.
    # It cannot transfer approvals to a new revision.
    result.update(comparison=comparison, test_reuse_eligible=True, reuse_reasons=[])
    if not comparison["before"]["worker"]["process_verified"]:
        reasons.append("missing supervised pre-publication FULL")
        return result
    result.update(accepted=True, review_status=base_eval["review_status"], worker_verified=True,
                  publication_equivalent=True, review_equivalence_eligible=True,
                  review_receipts_retained=True, reconciliation_required=False)
    return result


def publication_control(task_dir, repo, ledger, run, published_commit, publication_proof, expected_pr):
    """Bind the required control to the reviewed inputs and separate coordinator readback."""
    require(type(expected_pr) is int and expected_pr > 0 and publication_proof
            and Path(publication_proof).is_absolute(), "missing private publication proof")
    with open_task_context(task_dir.parents[2], task_dir.name) as (fd, location):
        state = read_state_file(fd)
        commit = validate_oid(published_commit, state["object_format"], "published commit")
        require(location == task_dir and str(repo) == state["checkout_path"]
                and state["writer"]["client"] == "codex" and state["writer"]["active"]
                and _linked(fd, state, published_commit=commit) == ledger, "wrong control checkout or owner")
        res = ledger["reservations"][run]
        require(res["purpose"] == "post_publication" and res["level"] == "FULL"
                and res["status"] in ("reserved", "launched", "completed")
                and ledger["protected_reserve"]["full_starts"] >= 1 and not ledger["paused"]
                and all(other == run or item["status"] not in ("reserved", "launched")
                        for other, item in ledger["reservations"].items()), "control reservation unavailable")
        require(_evaluate_acceptance(fd, repo, state, published_commit=commit)["accepted"], "missing original approvals")
        headers = git_bytes(repo, "cat-file", "-p", commit).split(b"\n\n", 1)[0].splitlines()
        require([h for h in headers if h.startswith(b"parent ")] == [b"parent " + state["base_commit"].encode()]
                and [h for h in headers if h.startswith(b"tree ")] == [b"tree " + state["candidate"]["tree"].encode()],
                "wrong control parent or tree")
        comparison = _publication_comparison(fd, repo, state, argparse.Namespace(
            expected_pr=expected_pr, publication_proof=publication_proof), commit)
        before = comparison["before"]
        require(before["worker"]["process_verified"], "missing supervised pre-publication FULL")
        binding = dict(head=commit, parent=state["base_commit"], tree=before["tree"], digest=before["digest"],
                    task=state["task_id"], generation=state["generation"], policy_id=state["policy_id"],
                    proof_sha256=comparison["proof_sha256"], report_sha256=before["report_sha256"],
                    original=before["original"], coverage_sha256=before["coverage_sha256"],
                    observed_sha256=before["observed_sha256"], original_run=before["worker"]["source"],
                    pr=expected_pr, ci_required=True, publication_authorized=False)
        if "for_control" in res:
            previous = ledger["launches"][res["for_control"]]
            require(binding == previous["execution"]["publication"], "different publication for control retry")
        return binding


def cmd_verify(args) -> dict:
    task_id = validate_task_id(args.task)
    state_root = resolve_state_root(args.state_root)
    with open_task_context(state_root, task_id, write=False) as (task_fd, _task_path):
        state = read_state_file(task_fd)
        repo = Path(state["checkout_path"])
        check_local_git_config(repo)
        if args.published_commit is not None:
            result = _check_publication_equivalence(task_fd, repo, state, args)
            if result["integrity_error"]:
                raise IntegrityVerifyError(result)
            if not result["publication_equivalent"]:
                raise NotAcceptedError(result)
            return result
        live_repo = inspect_repo(args.repo or state["checkout_path"])
        result = {"command": "verify", "task_id": task_id, **_evaluate_acceptance(task_fd, repo, state, live_repo=live_repo)}
        if result["integrity_error"]:
            raise IntegrityVerifyError(result)
        if not result["accepted"]:
            raise NotAcceptedError(result)
        if args.publication_context:
            result["before"] = _publication_context(task_fd, repo, state)
        return result


HANDOFF_TX = "handoff-pending.json"


def _ops():
    scripts = str(Path(__file__).resolve().parent)
    if scripts not in sys.path:
        sys.path.insert(0, scripts)
    import task_ops
    return task_ops


def _closing_head(fd, state, ledger):
    """Derive the only alternate close identity from a settled, verified control."""
    control = next((e["detail"] for e in reversed(ledger["events"]) if e["op"] == "publication_control"), None)
    if control is None:
        return None
    require(control["regression"] == "PASS", "unsuccessful control")
    run = control["launch"]
    commit, original = _control_revision(fd, state, ledger, run)
    _check_control_evidence(fd, ledger, control, commit, original)
    return commit


def _control_revision(fd, state, ledger, run):
    """Check a recorded publication identity independently of its control outcome."""
    child = ledger["launches"][run]
    binding = child["execution"]["publication"]
    commit = validate_oid(binding["head"], state["object_format"], "controlled HEAD")
    cand = state["candidate"]
    require(cand and binding["generation"] == state["generation"] - int(state["closed"])
            and child["level"] == "FULL" and child["reservation_id"] == run
            and ledger["reservations"][run]["purpose"] == "post_publication"
            and child["candidate_digest"] == cand["digest"] and child["execution"]["head"] == commit
            and binding["parent"] == state["base_commit"] and binding["task"] == state["task_id"]
            and binding["ci_required"] is True and binding["publication_authorized"] is False
            and binding["tree"] == cand["tree"] and binding["digest"] == cand["digest"]
            and binding["policy_id"] == state["policy_id"] and binding["report_sha256"] == cand["evidence"]["report_sha256"]
            and child["execution"]["cwd"] == state["checkout_path"], "wrong published candidate")
    repo = Path(state["checkout_path"])
    check_local_git_config(repo)
    origin = "https://github.com/" + state["repository"] + ".git"
    require(git_line(repo, "remote", "get-url", "--all", "origin") == origin
            and git_line(repo, "remote", "get-url", "--push", "--all", "origin") == origin
            and git_line(repo, "rev-parse", "--verify", "refs/remotes/origin/" + state["branch"]) == commit,
            "publication tracking drift")
    headers = git_bytes(repo, "cat-file", "-p", commit).split(b"\n\n", 1)[0].splitlines()
    require([h for h in headers if h.startswith(b"parent ")] == [b"parent " + state["base_commit"].encode()]
            and [h for h in headers if h.startswith(b"tree ")] == [b"tree " + cand["tree"].encode()]
            and current_index_tree_matches(repo, cand["tree"], state["object_format"]), "different publication history")
    ev = cand["evidence"]
    raw = verify_evidence_file(fd, ev["report_rel"], ev["report_sha256"])
    original = verify_regression_report(repo, raw, state["base_commit"], cand["digest"], ev["exit_code"],
                                        frozen_tree=cand["tree"])
    source = _source_process(fd, state, None, verified=original, closing_ledger=ledger)
    require(source["source"] == binding["original_run"] and binding["original"] == original, "source FULL drift")
    return commit, original


def _check_control_evidence(fd, ledger, control, commit, original):
    ops = _ops()
    run = control["launch"]
    child = ledger["launches"][run]
    binding = child["execution"]["publication"]
    summary = _cycle_summary(fd, control)
    require(summary["publication"] == binding and summary["comparison_matched"] and not summary["lost_checks"]
            and summary["verified"] == original and summary["launch"] == run
            and summary["report_sha256"] == control["report_sha256"]
            and summary["receipt_sha256"] == control["receipt_sha256"], "control comparison drift")
    evidence_fd = _open_sub_dir_nofollow(fd, EVIDENCE_DIR)
    try:
        plan = strict_json_loads(_read_private_file_dirfd(evidence_fd, run + "-plan.json"))
        plan_id = plan.pop("plan_id")
        require(plan_id == child["execution"]["plan_id"] == summary["plan_id"] == control["plan_id"]
                == sha256_bytes(json.dumps(plan, sort_keys=True, separators=(",", ":")).encode())
                and plan["publication"] == binding and plan["reservation"] == run and plan["base_commit"] == commit
                and plan["chosen_level"] == "FULL" and not plan["blocked"], "control plan drift")
    finally:
        os.close(evidence_fd)
    runs_fd = _open_sub_dir_nofollow(fd, ops.RUNS_DIR)
    try:
        raw = _read_private_file_dirfd(runs_fd, run + ".receipt.json")
        receipt = strict_json_loads(raw)
        require(sha256_bytes(raw) == control["receipt_sha256"]
                and receipt["report_sha256"] == child["report_sha256"]
                and ops._verified_process_outcome(child, receipt, runs_fd) == receipt["outcome"]
                == child["outcome"] in ("PASS", "COVERAGE_GAP"), "control process evidence drift")
    finally:
        os.close(runs_fd)


def _linked(fd, state, *, published_commit=None, closing=False):
    if LEDGER_FILE not in os.listdir(fd):
        return None
    ops = _ops()
    ledger = read_ledger_file(fd)
    ops._validate_ledger(ledger)
    ops._matching_review(fd, ledger)
    _check_checkout(state, ledger, _closing_head(fd, state, ledger) if closing else published_commit)
    return ledger


def _check_checkout(state, ledger, published_commit=None):
    """Check immutable identity even while the two durable writers differ."""
    require(all(state[k] == ledger[k] for k in ("task_id", "base_commit", "base_tree")), "task base drift")
    info = inspect_repo(state["checkout_path"])
    for k in ("checkout_path", "git_dir", "git_common_dir", "branch", "object_format"):
        require(state[k] == info[k], "checkout drift during ownership transition")
    at_base = info["head"] == ledger["base_commit"] and info["head_tree"] == ledger["base_tree"]
    if published_commit is None:
        require(at_base, "base drift")
    else:
        require(info["head"] == published_commit and info["head_tree"] == state["candidate"]["tree"],
                "published HEAD drift")


def _handoff_key(args):
    return [args.task, args.phase, args.client, args.writer, args.to_client,
            args.expected_generation, args.ledger_generation]


def _finish_handoff(fd, args):
    ops = _ops()
    raw = _read_private_file_dirfd(fd, HANDOFF_TX, max_bytes=MAX_HANDOFF_BYTES)
    tx = strict_json_loads(raw, max_bytes=MAX_HANDOFF_BYTES)
    require(tx["request"] == _handoff_key(args), "retry the original interrupted handoff")
    state, ledger = tx["review"], tx["ledger"]
    validate_state_schema(state)
    ops._validate_ledger(ledger)
    require(state["task_id"] == ledger["task_id"] == args.task and state["generation"] == args.expected_generation+1
            and ledger["generation"] > args.ledger_generation, "handoff generation conflict")
    require(all(ledger["writer"][k] == v for k, v in state["writer"].items()), "handoff coordinator conflict")
    repo = Path(state["checkout_path"])
    check_local_git_config(repo)
    closing = args.phase == "close"
    prior = read_state_file(fd)
    for field in ("task_id", "repository", "checkout_path", "git_dir", "git_common_dir",
                  "branch", "object_format", "base_commit", "base_tree", "candidate", "roles", "policy_id"):
        require(prior[field] == state[field], "checkout or review changed during transition")
    _check_checkout(state, ledger, _closing_head(fd, state, ledger) if closing else None)
    require(not _verify_receipt_files(fd, state), "receipt drift")
    cand = state["candidate"]
    if cand and cand["evidence"]:
        ev = cand["evidence"]
        raw = verify_evidence_file(fd, ev["report_rel"], ev["report_sha256"])
        if ev["verified"]:
            verify_regression_report(repo, raw, cand["head"], cand["digest"], ev["exit_code"],
                                     frozen_tree=cand["tree"])
    if closing:
        current = list_task_refs(repo, args.task, state["object_format"])
        expected = {ref_name(args.task, role, slot): record[key]
                    for role, record in state["roles"].items()
                    for slot, key in (("full", "last_full_tree"), ("latest", "last_reviewed_tree"))
                    if record[key] is not None}
        require(state["closed"] and ledger["closed"] and tx["refs"] == expected
                and (not current or current == expected), "close drift")
    else:
        require(not verify_refs_match_state(repo, state), "drift during handoff")
    require(verify_index_matches_worktree(repo, Path(state["git_dir"]), state["object_format"]) == tx["digest"],
            "checkout changed during handoff")
    # Validate both sides before changing either. Each file may already be durable.
    changes = []
    for name, value in ((ops.LEDGER_FILE, ledger), (STATE_FILE, state)):
        before = read_review_state_bytes(fd) if name == STATE_FILE else read_ledger_bytes(fd)
        after = bounded_state_bytes(value, ledger=name == ops.LEDGER_FILE)
        if before != after:
            require(sha256_bytes(before) == tx["original"][name], "third state during handoff")
            changes.append((name, after))
    if closing and current:
        update_refs_transaction(repo, [], sorted(current.items()), state["object_format"])
    for name, data in changes:
        _atomic_write_dirfd(fd, name, data)
    _atomic_write_dirfd(fd, PROGRESS_FILE, ops.render_progress_md(ledger).encode())
    require(_linked(fd, read_state_file(fd), closing=closing) == ledger, "handoff readback failed")
    os.unlink(HANDOFF_TX, dir_fd=fd)
    os.fsync(fd)
    if closing:
        return dict(ok=True, command="close", task_id=args.task, already_closed=False,
                    removed_refs=sorted(tx["refs"]), evidence_preserved=True,
                    generation=state["generation"], ledger_generation=ledger["generation"])
    return dict(ok=True, command="handoff", phase=args.phase, task_id=args.task, generation=state["generation"],
                ledger_generation=ledger["generation"], writer=state["writer"], publication_authority=False)


def _commit_handoff(fd, args, state, ledger):
    if ledger is None:
        write_state_file(fd, state)
        return
    ops = _ops()
    require(ledger["generation"] == args.ledger_generation, "expected current --ledger-generation")
    common = dict(event_id=ops._auto_event(ledger, "handoff-" + str(state["generation"])), expected_generation=args.ledger_generation)
    if args.phase == "close":
        ops.close_task(ledger, **common)
    elif args.phase == "release":
        require(not any(l["status"] == "running" for l in ledger["launches"].values()), "worker still active")
        ops.release_writer(ledger, to_client=args.to_client, **common)
    else:
        ops.claim_writer(ledger, client=args.client, writer_id=args.writer, **common)
    ops._account_time(ledger)
    digest = verify_index_matches_worktree(Path(state["checkout_path"]), Path(state["git_dir"]), state["object_format"])
    original = {STATE_FILE: sha256_bytes(read_review_state_bytes(fd)),
                ops.LEDGER_FILE: sha256_bytes(read_ledger_bytes(fd))}
    tx = dict(request=_handoff_key(args), original=original, ledger=ledger, review=state, digest=digest,
              refs=read_state_file(fd)["refs"])
    bounded_state_bytes(ledger, ledger=True)
    bounded_state_bytes(state)
    payload = canonical_json_bytes(tx)
    if len(payload) > MAX_HANDOFF_BYTES:
        payload = _compact_bytes(tx)
    require(len(payload) <= MAX_HANDOFF_BYTES, "handoff journal too large")
    _atomic_write_dirfd(fd, HANDOFF_TX, payload, allow_replace=False)
    return _finish_handoff(fd, args)


def cmd_handoff(args) -> dict:
    task_id = validate_task_id(args.task)
    state_root = resolve_state_root(args.state_root)
    expected_gen = validate_int(args.expected_generation, "expected_generation", minimum=1)
    require(args.client in CLIENTS, "invalid --client")
    actor_id = validate_id(args.writer, "writer")
    now = utc_now()
    with open_task_context(state_root, task_id, write=True) as (task_fd, _task_path):
        if HANDOFF_TX in os.listdir(task_fd):
            return _finish_handoff(task_fd, args)
        state = read_state_file(task_fd)
        ledger = _linked(task_fd, state)
        require(not state["closed"], "task is closed")
        repo = Path(state["checkout_path"])
        check_local_git_config(repo)
        drift = verify_refs_match_state(repo, state)
        require(not drift, "ref drift detected before handoff: " + "; ".join(drift))
        rc_errors = _verify_receipt_files(task_fd, state)
        require(not rc_errors, "receipt integrity error before handoff: " + "; ".join(rc_errors))
        if args.phase == "release":
            _check_writer(state, actor_id, args.client, expected_gen)
            require(args.to_client in CLIENTS, "invalid --to-client")
            cand = state["candidate"]
            if cand and cand["evidence"]:
                ev = cand["evidence"]
                raw = verify_evidence_file(task_fd, ev["report_rel"], ev["report_sha256"])
                if ev["verified"]:
                    verify_regression_report(repo, raw, cand["head"], cand["digest"], ev["exit_code"])
            state["writer"]["active"] = False
            state["pending_handoff"] = {
                "from_client": args.client,
                "from_id": actor_id,
                "to_client": args.to_client,
                "expected_generation": state["generation"] + 1,
                "released_at": now,
            }
            state["generation"] += 1
            state["updated_at"] = now
            _commit_handoff(task_fd, args, state, ledger)
            return {
                "ok": True,
                "command": "handoff",
                "phase": "release",
                "task_id": task_id,
                "generation": state["generation"], "ledger_generation": ledger and ledger["generation"],
                "to_client": args.to_client,
                "publication_authority": False,
            }
        # claim
        ph = state["pending_handoff"]
        require(ph is not None and not state["writer"]["active"], "no released handoff to claim")
        require(state["generation"] == expected_gen and ph["expected_generation"] == expected_gen,
                f"stale handoff generation (expected {state['generation']}, got {expected_gen})")
        require(args.client == ph["to_client"], f"handoff targets {ph['to_client']}, got {args.client}")
        cand = state["candidate"]
        if cand and cand["evidence"]:
            ev = cand["evidence"]
            raw = verify_evidence_file(task_fd, ev["report_rel"], ev["report_sha256"])
            if ev["verified"]:
                verify_regression_report(repo, raw, cand["head"], cand["digest"], ev["exit_code"])
        state["writer"] = {"client": args.client, "id": actor_id, "active": True}
        state["coordinator"] = {"client": args.client, "id": actor_id}
        if not any(w["id"] == actor_id and w["client"] == args.client for w in state["writer_history"]):
            state["writer_history"].append({"client": args.client, "id": actor_id})
        state["pending_handoff"] = None
        state["generation"] += 1
        state["updated_at"] = now
        _commit_handoff(task_fd, args, state, ledger)
        return {
            "ok": True,
            "command": "handoff",
            "phase": "claim",
            "task_id": task_id,
            "generation": state["generation"], "ledger_generation": ledger and ledger["generation"],
            "writer": state["writer"],
            "highest_risk": state["highest_risk"],
            "task_incremental_streak": state["task_incremental_streak"],
            "counters": state["counters"],
            "publication_authority": False,
        }


def cmd_close(args) -> dict:
    task_id = validate_task_id(args.task)
    state_root = resolve_state_root(args.state_root)
    require(args.confirm_completed, "close requires explicit --confirm-completed")
    expected_gen = validate_int(args.expected_generation, "expected_generation", minimum=1)
    actor_id = validate_id(args.writer, "writer")
    require(args.client in CLIENTS, "invalid --client")
    with open_task_context(state_root, task_id, write=True) as (task_fd, _task_path):
        if HANDOFF_TX in os.listdir(task_fd):
            return _finish_handoff(task_fd, args)
        state = read_state_file(task_fd)
        ledger = _linked(task_fd, state, closing=True)
        repo = Path(state["checkout_path"])
        check_local_git_config(repo)
        if state["closed"]:
            # Safe idempotent retry only if no refs reappeared.
            actual = list_task_refs(repo, task_id, state["object_format"])
            require(not actual, "unexpected review refs present for already-closed task")
            return {
                "ok": True,
                "command": "close",
                "task_id": task_id,
                "already_closed": True,
                "removed_refs": [],
                "evidence_preserved": True,
            }
        _check_writer(state, actor_id, args.client, expected_gen)
        drift = verify_refs_match_state(repo, state)
        require(not drift, "ref drift detected before close: " + "; ".join(drift))
        unresolved = open_finding_ids(state)
        require(not unresolved, "cannot close task with open findings: " + ", ".join(unresolved))
        deletes = sorted(state["refs"].items())
        if ledger is not None:
            require(not _verify_receipt_files(task_fd, state), "cannot close with corrupt receipts")
            state["writer"]["active"] = False
        state["refs"] = {}
        state["closed"] = True
        state["closed_at"] = utc_now()
        state["generation"] += 1
        state["updated_at"] = state["closed_at"]
        if ledger is not None:
            import checkpoint
            with checkpoint.exclusive(repo, _task_path) as (directory, _):
                require(checkpoint.OWNER not in os.listdir(directory), "resume to reconcile checkout before close")
                return _commit_handoff(task_fd, args, state, ledger)
        bounded_state_bytes(state)
        update_refs_transaction(repo, [], deletes, state["object_format"])
        write_state_file(task_fd, state)
        return {
            "ok": True,
            "command": "close",
            "task_id": task_id,
            "already_closed": False,
            "removed_refs": [k for k, _ in deletes],
            "evidence_preserved": True,
            "generation": state["generation"],
        }


def build_parser() -> argparse.ArgumentParser:
    p = argparse.ArgumentParser(
        prog="review_state.py",
        description=(
            "Manage portable local code-review checkpoints for Revolution Drive.\n"
            "Example:\n"
            "  python3 -B scripts/review_state.py status --task my-task\n"
            "Exit codes: 0=OK/accepted, 1=error/integrity/drift, 2=valid but awaiting review/not accepted."
        ),
        formatter_class=argparse.RawDescriptionHelpFormatter,
    )
    sub = p.add_subparsers(dest="command", required=True)

    def common(sp_):
        sp_.add_argument("--task", required=True, help="Explicit restricted task ID (lowercase hyphenated).")
        sp_.add_argument("--state-root", default=None, help="Optional absolute private state root (default XDG_STATE_HOME).")

    s_init = sub.add_parser("init", help="Initialize a new task review state bound to a verified checkout.")
    common(s_init)
    s_init.add_argument("--repo", required=True)
    s_init.add_argument("--repository", required=True)
    s_init.add_argument("--scope", required=True)
    s_init.add_argument("--policy-id", required=True)
    s_init.add_argument("--risk", required=True, choices=tuple(RISK_ORDER))
    s_init.add_argument("--risk-reason", required=True)
    s_init.add_argument("--client", required=True, choices=CLIENTS)
    s_init.add_argument("--writer", required=True)

    s_status = sub.add_parser("status", help="Show concise summary, open findings, drift, and next required review.")
    common(s_status)

    s_cp = sub.add_parser("checkpoint", help="Record a frozen candidate or verified reviewer outcome.")
    common(s_cp)
    s_cp.add_argument("--mode", required=True, choices=("candidate", "review"))
    s_cp.add_argument("--input", required=True, help="Absolute private JSON file or '-' for stdin.")
    s_cp.add_argument("--repo", default=None)
    s_cp.add_argument("--client", required=True, choices=CLIENTS)
    s_cp.add_argument("--writer", required=True)
    s_cp.add_argument("--expected-generation", required=True, type=int)

    s_diff = sub.add_parser("diff", help="Summarize base-to-candidate and role-specific diffs.")
    common(s_diff)
    s_diff.add_argument("--role", default=None, choices=REVIEW_ROLES)
    s_diff.add_argument("--detail", action="store_true")

    s_ver = sub.add_parser("verify", help="Recompute eligibility, integrity, evidence, and publication equivalence.")
    common(s_ver)
    s_ver.add_argument("--repo", default=None)
    s_ver.add_argument("--published-commit", default=None)
    s_ver.add_argument("--plugin-readback-verified", action="store_true")
    s_ver.add_argument("--metadata-impact-none", action="store_true")
    s_ver.add_argument("--scope-unchanged", action="store_true")
    s_ver.add_argument("--branch-verified", action="store_true")
    s_ver.add_argument("--clean-worktree-verified", action="store_true")
    s_ver.add_argument("--history-floor-verified", action="store_true")
    s_ver.add_argument("--environment-unchanged", action="store_true")
    s_ver.add_argument("--allow-test-reuse", action="store_true", help="Predict only. Never waive a rollout FULL.")
    s_ver.add_argument("--publication-proof")
    s_ver.add_argument("--expected-pr", type=int)
    s_ver.add_argument("--publication-context", action="store_true")

    s_ho = sub.add_parser("handoff", help="Release or claim exclusive writer ownership across clients.")
    common(s_ho)
    s_ho.add_argument("--phase", required=True, choices=("release", "claim"))
    s_ho.add_argument("--client", required=True, choices=CLIENTS)
    s_ho.add_argument("--writer", required=True)
    s_ho.add_argument("--expected-generation", required=True, type=int)
    s_ho.add_argument("--ledger-generation", type=int)
    s_ho.add_argument("--to-client", default=None, choices=CLIENTS)

    s_cl = sub.add_parser("close", help="Remove only verified task-owned review refs on explicit task completion.")
    common(s_cl)
    s_cl.add_argument("--confirm-completed", action="store_true")
    s_cl.add_argument("--client", required=True, choices=CLIENTS)
    s_cl.add_argument("--writer", required=True)
    s_cl.add_argument("--expected-generation", required=True, type=int)
    s_cl.add_argument("--ledger-generation", type=int)
    s_cl.set_defaults(phase="close", to_client=None)

    return p


HANDLERS = {
    "init": cmd_init,
    "status": cmd_status,
    "checkpoint": cmd_checkpoint,
    "diff": cmd_diff,
    "verify": cmd_verify,
    "handoff": cmd_handoff,
    "close": cmd_close,
}


def main(argv: list[str] | None = None) -> int:
    os.umask(0o077)
    parser = build_parser()
    args = parser.parse_args(argv)
    try:
        check_env_clean()
        out = HANDLERS[args.command](args)
        print(json.dumps(out, sort_keys=True))
        return EXIT_OK
    except IntegrityVerifyError as exc:
        print(json.dumps(exc.payload, sort_keys=True))
        return EXIT_ERROR
    except NotAcceptedError as exc:
        print(json.dumps(exc.payload, sort_keys=True))
        return EXIT_NOT_ACCEPTED
    except (ReviewError, ValueError, OSError, KeyError) as exc:
        print(json.dumps({"ok": False, "error": str(exc)}, sort_keys=True))
        return EXIT_ERROR


if __name__ == "__main__":
    sys.exit(main())
