"""Environment admission, safe private storage, interval timings, and slowdown history."""
from __future__ import annotations

from contextlib import contextmanager
import errno
import fcntl
import hashlib
import json
import math
import os
from pathlib import Path
import re
import shutil
import stat
import statistics
import subprocess as sp
import tempfile
import threading
import time
import tomllib

CACHE_MARKER = "revolution-drive-tests-v1"
CACHE_META_FILE = ".rd-cache-meta.json"
MAX_HISTORY_SAMPLES = 10
MIN_FORECAST_SAMPLES = 3
SLOWDOWN_RATIO = 1.25
SLOWDOWN_DELTA_SECONDS = 5.0
RESERVE_MEMORY_BYTES = 512 * 1024 * 1024
RESERVE_DISK_BYTES = 1024 * 1024 * 1024
MAX_JSON_BYTES = 2 * 1024 * 1024
MAX_CONCURRENCY = 32


def _read_text_or_none(path: Path) -> str | None:
    try:
        return path.read_text(encoding="utf-8")
    except OSError:
        return None


def _parse_int(value: str | None) -> int | None:
    if value is None:
        return None
    text = value.strip()
    if not text or text == "max":
        return None
    try:
        parsed = int(text)
    except ValueError:
        return None
    return parsed if parsed >= 0 else None


def parse_cpuset(spec: str | None) -> int | None:
    """Count CPUs in Linux cpuset syntax such as '0-2,4,7-9,11'."""
    if spec is None:
        return None
    text = spec.strip()
    if not text:
        return None
    cpus: set[int] = set()
    for part in text.split(","):
        token = part.strip()
        if not token:
            return None
        if "-" in token:
            bounds = token.split("-", 1)
            if len(bounds) != 2:
                return None
            lo = _parse_int(bounds[0])
            hi = _parse_int(bounds[1])
            if lo is None or hi is None or hi < lo or (hi - lo) > 4096:
                return None
            cpus.update(range(lo, hi + 1))
        else:
            cpu = _parse_int(token)
            if cpu is None:
                return None
            cpus.add(cpu)
    return len(cpus) if cpus else None


def parse_cpu_max(spec: str | None) -> int | None:
    """Parse cgroup v2 cpu.max ('quota period' or 'max period') into effective CPU floor."""
    if spec is None:
        return None
    parts = spec.strip().split()
    if len(parts) != 2 or parts[0] == "max":
        return None
    quota = _parse_int(parts[0])
    period = _parse_int(parts[1])
    if quota is None or period is None or quota <= 0 or period <= 0:
        return None
    return max(1, quota // period)


def quota_source(raw):
    if parse_cpu_max(raw) is not None:
        return "measured"
    if raw and re.fullmatch(r"max\s+[1-9][0-9]*", raw.strip()):
        return "unbounded"
    return "missing"


def complete_events(events):
    return isinstance(events, dict) and all(type(events.get(k)) is int and events[k] >= 0
                                            for k in ("oom", "oom_kill"))


def parse_memory_events(text: str | None) -> dict[str, int]:
    """Parse cgroup v2 memory.events key-value pairs."""
    events: dict[str, int] = {}
    if not text:
        return events
    for line in text.splitlines():
        parts = line.split()
        if len(parts) == 2:
            val = _parse_int(parts[1])
            if val is not None:
                events[parts[0]] = val
    return events


def parse_meminfo_bytes(text: str | None) -> dict[str, int]:
    """Parse /proc/meminfo KiB entries into bytes."""
    result: dict[str, int] = {}
    if not text:
        return result
    for line in text.splitlines():
        match = re.match(r"^([A-Za-z0-9_()]+):\s+(\d+)\s+kB$", line.strip())
        if match:
            result[match.group(1)] = int(match.group(2)) * 1024
    return result


def collect_telemetry(target_path: Path | None = None, cgroup_root: Path = Path("/sys/fs/cgroup")) -> dict:
    """Collect host/cgroup/filesystem telemetry without conflating tmpfs size with RAM."""
    sources: dict[str, str] = {}
    affinity = None
    try:
        affinity = len(os.sched_getaffinity(0))
        sources["affinity"] = "measured"
    except (AttributeError, OSError):
        sources["affinity"] = "missing"

    cpuset_raw = _read_text_or_none(cgroup_root / "cpuset.cpus.effective")
    cpuset = parse_cpuset(cpuset_raw)
    sources["cpuset"] = "measured" if cpuset is not None else "missing"

    cpu_max_raw = _read_text_or_none(cgroup_root / "cpu.max")
    cpu_quota = parse_cpu_max(cpu_max_raw)
    sources["cpu_quota"] = quota_source(cpu_max_raw)

    mem_limit = _read_text_or_none(cgroup_root / "memory.max")
    mem_max = _parse_int(mem_limit)
    mem_current = _parse_int(_read_text_or_none(cgroup_root / "memory.current"))
    mem_peak = _parse_int(_read_text_or_none(cgroup_root / "memory.peak"))
    mem_events = parse_memory_events(_read_text_or_none(cgroup_root / "memory.events"))
    meminfo = parse_meminfo_bytes(_read_text_or_none(Path("/proc/meminfo")))
    mem_total = meminfo.get("MemTotal")
    mem_available = meminfo.get("MemAvailable")

    sources["memory_max"] = ("measured" if mem_max is not None else
                             "unbounded" if mem_limit and mem_limit.strip() == "max" else "missing")
    sources["memory_current"] = "measured" if mem_current is not None else "missing"
    sources["memory_peak"] = "measured" if mem_peak is not None else "missing"
    sources["memory_events"] = "measured" if complete_events(mem_events) else "missing"
    sources["meminfo"] = "measured" if mem_total is not None and mem_available is not None else "missing"

    disk_free = None
    disk_total = None
    probe = target_path if target_path is not None and target_path.exists() else Path("/tmp")
    try:
        st = os.statvfs(probe)
        disk_free = st.f_bavail * st.f_frsize
        disk_total = st.f_blocks * st.f_frsize
        sources["disk"] = "measured"
    except OSError:
        sources["disk"] = "missing"

    is_tmpfs = False
    mounts_text = _read_text_or_none(Path("/proc/mounts"))
    if mounts_text and probe is not None:
        best_len = -1
        best_fs = ""
        probe_str = str(probe)
        for line in mounts_text.splitlines():
            parts = line.split()
            if len(parts) >= 3:
                mountpoint, fstype = parts[1], parts[2]
                if (probe_str == mountpoint or probe_str.startswith(mountpoint.rstrip("/") + "/") or mountpoint == "/") and len(mountpoint) > best_len:
                    best_len = len(mountpoint)
                    best_fs = fstype
        is_tmpfs = best_fs == "tmpfs"

    return {
        "affinity_cpus": affinity,
        "cpuset_cpus": cpuset,
        "quota_cpus": cpu_quota,
        "memory_max_bytes": mem_max,
        "memory_current_bytes": mem_current,
        "memory_peak_bytes": mem_peak,
        "memory_total_bytes": mem_total,
        "memory_available_bytes": mem_available,
        "memory_events": mem_events,
        "disk_free_bytes": disk_free,
        "disk_total_bytes": disk_total,
        "target_is_tmpfs": is_tmpfs,
        "sources": sources,
    }


def compute_effective_caps(telemetry: dict) -> dict:
    """Compute effective CPU and memory ceilings without summing tmpfs into RAM."""
    cpu_candidates = [
        val for val in (
            telemetry.get("affinity_cpus"),
            telemetry.get("cpuset_cpus"),
            telemetry.get("quota_cpus"),
        )
        if isinstance(val, int) and val > 0
    ]
    effective_cpus = min(cpu_candidates) if cpu_candidates else None

    limit = telemetry.get("memory_max_bytes")
    total = telemetry.get("memory_total_bytes")
    current = telemetry.get("memory_current_bytes")
    available = telemetry.get("memory_available_bytes")
    ceilings = [n for n in (limit, total) if type(n) is int and n > 0]
    effective_memory_bytes = min(ceilings, default=None)
    # Each usage has its own denominator. Available host RAM and remaining
    # cgroup allowance are simultaneous constraints, even on a large tmpfs.
    headrooms, pressures = [], []
    host_valid = type(total) is int and total > 0 and type(available) is int and 0 <= available <= total
    if type(available) is int and available >= 0:
        headrooms.append(available)
    if host_valid:
        pressures.append((total - available) / total)
    current_valid = type(current) is int and current >= 0
    limited = type(limit) is int and limit > 0
    unlimited = limit is None and telemetry.get("sources", {}).get("memory_max") == "unbounded"
    if limited and current_valid:
        headrooms.append(max(0, limit - current))
        pressures.append(current / limit)
    elif type(limit) is int and limit == 0:
        headrooms.append(0)
        pressures.append(1.0)
    if effective_memory_bytes is not None:
        headrooms.append(effective_memory_bytes)
    used_ratio = max(pressures, default=None)
    headroom_bytes = min(headrooms, default=None)

    disk_free = telemetry.get("disk_free_bytes")
    if isinstance(disk_free, int) and disk_free >= 0:
        # Virtual tmpfs free display can exceed cgroup RAM; never treat it as extra memory.
        if telemetry.get("target_is_tmpfs") and headroom_bytes is not None:
            effective_disk_headroom = min(disk_free, headroom_bytes)
        else:
            effective_disk_headroom = disk_free
    else:
        effective_disk_headroom = None

    return {
        "effective_cpus": effective_cpus,
        "effective_memory_bytes": effective_memory_bytes,
        "memory_used_ratio": used_ratio,
        "memory_complete": host_valid and current_valid and (limited or unlimited),
        "memory_headroom_bytes": headroom_bytes,
        "effective_disk_headroom_bytes": effective_disk_headroom,
        "tmpfs_exceeds_memory": bool(
            telemetry.get("target_is_tmpfs")
            and isinstance(disk_free, int)
            and effective_memory_bytes is not None
            and disk_free > effective_memory_bytes
        ),
    }


def evaluate_admission(
    telemetry: dict,
    *,
    previous_oom_events: dict[str, int] | None = None,
    reserve_memory_bytes: int = RESERVE_MEMORY_BYTES,
    reserve_disk_bytes: int = RESERVE_DISK_BYTES,
) -> dict:
    """Apply 70% / 85% / 90% memory pressure, OOM delta, disk headroom, and missing-telemetry fallback."""
    caps = compute_effective_caps(telemetry)
    eff_cpus = caps["effective_cpus"]
    used_ratio = caps["memory_used_ratio"]
    mem_headroom = caps["memory_headroom_bytes"]
    disk_headroom = caps["effective_disk_headroom_bytes"]
    events = telemetry.get("memory_events") or {}
    prev_events = previous_oom_events or {}
    keys = ("oom", "oom_kill", "oom_group_kill")
    oom_delta = max([0] + [events[k] - prev_events.get(k, 0) for k in keys
                           if type(events.get(k)) is int and type(prev_events.get(k, 0)) is int])

    reasons: list[str] = []
    if oom_delta > 0:
        reasons.append(f"oom_events_increased:{oom_delta}")
    if isinstance(disk_headroom, int) and disk_headroom < reserve_disk_bytes:
        reasons.append("low_disk_headroom")
    if isinstance(mem_headroom, int) and mem_headroom < reserve_memory_bytes:
        reasons.append("low_memory_headroom")

    sources = telemetry.get("sources", {})
    quota = telemetry.get("quota_cpus")
    quota_known = ((type(quota) is int and quota > 0) or
                   (quota is None and sources.get("cpu_quota") == "unbounded"))
    cpu_complete = quota_known and all(type(telemetry.get(k)) is int and telemetry[k] > 0
                                       for k in ("affinity_cpus", "cpuset_cpus"))
    telemetry_complete = (cpu_complete and complete_events(events) and caps["memory_complete"]
                          and isinstance(disk_headroom, int))
    if not telemetry_complete:
        reasons.append("incomplete_telemetry")

    if oom_delta > 0 or (isinstance(disk_headroom, int) and disk_headroom < reserve_disk_bytes):
        tier = "block"
        allow = False
        build_jobs = 1
        test_threads = 1
    elif used_ratio is not None and used_ratio >= 0.90:
        tier = "block"
        allow = False
        reasons.append("memory_pressure_ge_90")
        build_jobs = 1
        test_threads = 1
    elif ((used_ratio is not None and used_ratio >= 0.85)
          or (mem_headroom is not None and mem_headroom < reserve_memory_bytes)):
        tier = "high"
        allow = True
        if used_ratio is not None and used_ratio >= 0.85:
            reasons.append("memory_pressure_ge_85")
        build_jobs = test_threads = min(2, eff_cpus or 2)
    elif used_ratio is not None and used_ratio >= 0.70:
        tier = "elevated"
        allow = True
        reasons.append("memory_pressure_ge_70")
        build_jobs = min(3, eff_cpus or 3)
        test_threads = min(4, eff_cpus or 3)
    elif not telemetry_complete:
        tier = "conservative"
        allow = True
        cpu_cap = eff_cpus or 3
        build_jobs = min(3, cpu_cap)
        test_threads = min(4, cpu_cap)
    else:
        tier = "normal"
        allow = True
        build_jobs = max(1, min(6, eff_cpus)) if eff_cpus >= 6 else max(1, min(3, eff_cpus))
        test_threads = max(1, min(8, eff_cpus))

    return {
        "allow": allow,
        "tier": tier,
        "reasons": reasons,
        "telemetry_complete": telemetry_complete,
        "avoid_warm_targets": tier in ("elevated", "high", "block"),
        "no_parallel_heavy": not telemetry_complete or tier in ("high", "block"),
        "build_jobs": build_jobs,
        "test_threads": test_threads,
        "oom_delta": oom_delta,
        "caps": caps,
    }


def resolve_local_concurrency(env: dict[str, str], admission: dict, *, hosted: bool) -> dict[str, int]:
    """Resolve bounded integer concurrency settings for the sanitized sandbox environment."""
    if hosted or env.get("GITHUB_ACTIONS") or env.get("CI") or env.get("RD_HOSTED_BOOTSTRAP") == "1":
        return {"build_jobs": 3, "test_threads": 0, "nested_workers": 1}

    eff_cpus = admission["caps"].get("effective_cpus") or 3
    max_jobs = max(1, min(MAX_CONCURRENCY, eff_cpus, admission["build_jobs"]))
    max_threads = max(1, min(MAX_CONCURRENCY, eff_cpus, admission["test_threads"]))

    def bounded(key: str, default: int, upper: int) -> int:
        raw = env.get(key)
        if raw is None or raw == "":
            return default
        if not re.fullmatch(r"[1-9][0-9]{0,2}", raw):
            raise ValueError(f"invalid integer concurrency override: {key}")
        value = int(raw)
        if value < 1 or value > MAX_CONCURRENCY:
            raise ValueError(f"concurrency override out of range: {key}")
        return min(value, upper)

    return {
        "build_jobs": bounded("RD_LOCAL_BUILD_JOBS", max_jobs, max_jobs),
        "test_threads": bounded("RD_LOCAL_TEST_THREADS", max_threads, max_threads),
        "nested_workers": bounded("RD_LOCAL_NESTED_WORKERS", 1, 1 if admission["no_parallel_heavy"] else 4),
    }


class ChildInterrupted(RuntimeError):
    """A child killed by a signal produced no test verdict."""


def child_status(code):
    if code is not None and code < 0:
        error = ChildInterrupted(f"child terminated by signal {-code}")
        error.signum = -code
        raise error
    return code


class ResourceBlocked(RuntimeError):
    """Stop admitting work while preserving observations from completed groups."""


def group_limits(telemetry, initial_events, maximum):
    admission = evaluate_admission(telemetry, previous_oom_events=initial_events)
    if not admission["allow"]:
        return (0, 0, 0)
    return (min(maximum["build_jobs"], admission["build_jobs"]),
            min(maximum["test_threads"] or 1, admission["test_threads"]),
            2 if maximum["nested_workers"] == 2 and admission["tier"] == "normal" else 1)


def _group_sample(path=Path("/run/rd-admission/limits")):
    # Wait for an observation made after the last group, even on a warm cache.
    start = time.monotonic_ns()
    while time.monotonic_ns() - start < 5_000_000_000:
        try:
            row = json.loads(path.read_bytes())
            if (not isinstance(row, list) or len(row) != 4 or any(type(v) is not int for v in row)
                    or not 1 <= row[1] <= MAX_CONCURRENCY or not 1 <= row[2] <= MAX_CONCURRENCY
                    or row[3] not in (1, 2) or row[0] > time.monotonic_ns()):
                raise ResourceBlocked()
            if row[0] >= start:
                return row[1:]
        except (OSError, ValueError):
            raise ResourceBlocked() from None
        time.sleep(0.02)
    raise ResourceBlocked()


class GroupAdmission:
    def __init__(self, sample):
        self.sample = sample
        self.condition = threading.Condition()
        self.running = 0

    @contextmanager
    def enter(self, env):
        with self.condition:
            while True:
                jobs, threads, groups = self.sample()
                if not jobs or not threads or not groups:
                    raise ResourceBlocked()
                if self.running < groups:
                    break
                self.condition.wait()
            self.running += 1
        try:
            yield dict(env, CARGO_BUILD_JOBS=str(jobs), RUST_TEST_THREADS=str(threads))
        finally:
            with self.condition:
                self.running -= 1
                self.condition.notify_all()


_GROUPS = GroupAdmission(_group_sample)


@contextmanager
def heavy_group(env):
    if os.environ.get("RD_HOSTED") == "1":
        yield env
    else:
        with _GROUPS.enter(env) as capped:
            yield capped


def _check_no_symlink_ancestors(path: Path) -> None:
    if not path.is_absolute():
        raise ValueError(f"expected absolute path: {path}")
    if ".." in path.parts:
        raise ValueError(f"refusing parent traversal in path: {path}")
    current = Path(path.anchor)
    for part in path.parts[1:]:
        current = current / part
        try:
            st = os.lstat(current)
        except FileNotFoundError:
            break
        if stat.S_ISLNK(st.st_mode):
            raise ValueError(f"symlink rejected in path: {current}")
        if stat.S_ISDIR(st.st_mode):
            mode = stat.S_IMODE(st.st_mode)
            if (mode & 0o022) and not (mode & stat.S_ISVTX):
                raise ValueError(f"unsafe writable ancestor directory: {current}")


def _open_dir_nofollow(path: Path, *, create: bool = False, mode: int = 0o700) -> int:
    _check_no_symlink_ancestors(path)
    flags = os.O_RDONLY | os.O_DIRECTORY | os.O_NOFOLLOW | getattr(os, "O_CLOEXEC", 0)
    if create:
        dir_fd = os.open(path.anchor, flags)
        try:
            for part in path.parts[1:]:
                try:
                    nxt = os.open(part, flags, dir_fd=dir_fd)
                except FileNotFoundError:
                    os.mkdir(part, mode, dir_fd=dir_fd)
                    nxt = os.open(part, flags, dir_fd=dir_fd)
                    os.fchmod(nxt, mode)
                    os.fsync(dir_fd)
                except OSError as exc:
                    if exc.errno == errno.ELOOP:
                        raise ValueError(f"symlink rejected in path: {part}") from None
                    raise
                os.close(dir_fd)
                dir_fd = nxt
                st = os.fstat(dir_fd)
                if not stat.S_ISDIR(st.st_mode):
                    raise ValueError(f"non-directory in path: {part}")
                amode = stat.S_IMODE(st.st_mode)
                if (amode & 0o022) and not (amode & stat.S_ISVTX):
                    raise ValueError(f"unsafe writable ancestor directory: {part}")
            return dir_fd
        except Exception:
            os.close(dir_fd)
            raise
    return os.open(path, flags)


def _fsync_dir(dir_fd: int) -> None:
    os.fsync(dir_fd)


def atomic_write_private(path: Path, data: bytes, *, allow_replace: bool = True, mode: int = 0o600) -> None:
    """Write a private regular file atomically via dirfd + O_NOFOLLOW + fsync + dir fsync."""
    _check_no_symlink_ancestors(path)
    if not path.parent.exists():
        raise ValueError(f"parent directory missing: {path.parent}")
    dir_fd = _open_dir_nofollow(path.parent)
    tmp_name = f".{path.name}.{os.urandom(8).hex()}.tmp"
    created_tmp = False
    try:
        if not allow_replace:
            try:
                os.lstat(path.name, dir_fd=dir_fd)
            except FileNotFoundError:
                pass
            else:
                raise FileExistsError(f"refusing to overwrite existing file: {path}")
        flags = os.O_WRONLY | os.O_CREAT | os.O_EXCL | os.O_NOFOLLOW | getattr(os, "O_CLOEXEC", 0)
        fd = os.open(tmp_name, flags, mode, dir_fd=dir_fd)
        created_tmp = True
        try:
            os.fchmod(fd, mode)
            view = memoryview(data)
            written = 0
            while written < len(view):
                n = os.write(fd, view[written:])
                if n <= 0:
                    raise OSError(errno.EIO, "short write")
                written += n
            os.fsync(fd)
        finally:
            os.close(fd)
        if allow_replace:
            os.replace(tmp_name, path.name, src_dir_fd=dir_fd, dst_dir_fd=dir_fd)
            created_tmp = False
        else:
            os.link(tmp_name, path.name, src_dir_fd=dir_fd, dst_dir_fd=dir_fd)
            os.unlink(tmp_name, dir_fd=dir_fd)
            created_tmp = False
        _fsync_dir(dir_fd)
    except Exception:
        if created_tmp:
            try:
                os.unlink(tmp_name, dir_fd=dir_fd)
            except OSError:
                pass
        raise
    finally:
        os.close(dir_fd)


def validate_cargo_home(cargo_home: Path) -> Path:
    """Validate CARGO_HOME and its registry/index without resolving symlinks first."""
    _check_no_symlink_ancestors(cargo_home)
    registry = cargo_home / "registry"
    index = registry / "index"
    for entry in (cargo_home, registry, index):
        try:
            st = os.lstat(entry)
        except FileNotFoundError:
            raise ValueError("prepare cargo fetch --locked first") from None
        if stat.S_ISLNK(st.st_mode) or not stat.S_ISDIR(st.st_mode):
            raise ValueError("untrusted cargo registry directory")
        if st.st_uid != os.getuid() or (st.st_mode & 0o022):
            raise ValueError("untrusted cargo registry ownership or permissions")
    return registry


@contextmanager
def _quarantine(target):
    parent = _open_dir_nofollow(target.parent)
    saved = None
    try:
        name = ".rd-incompatible-" + os.urandom(12).hex()
        os.mkdir(name, 0o700, dir_fd=parent)
        saved = os.open(name, os.O_RDONLY | os.O_DIRECTORY | os.O_NOFOLLOW, dir_fd=parent)
        _fsync_dir(parent)
        yield saved
    finally:
        if saved is not None:
            os.close(saved)
        os.close(parent)


@contextmanager
def locked_target(target, repo):
    """Keep the same directory inode locked from admission through teardown."""
    _check_no_symlink_ancestors(target)
    if (not target.is_absolute() or Path("/tmp") not in target.parents or target == repo or repo in target.parents
            or target in repo.parents or target == Path.home().absolute()):
        raise ValueError("untrusted build path")
    fd = _open_dir_nofollow(target, create=True, mode=0o700)
    try:
        st = os.fstat(fd)
        if st.st_uid != os.getuid() or st.st_mode & 0o077:
            raise ValueError("target must be private")
        fcntl.flock(fd, fcntl.LOCK_EX | fcntl.LOCK_NB)
        yield
        if not os.path.samestat(st, os.stat(target, follow_symlinks=False)):
            raise ValueError("build directory changed during run")
    finally:
        os.close(fd)


def ensure_test_target(
    target: Path,
    *,
    repo_root: Path,
    require_under_tmp: bool = True,
    cache_meta: dict | None = None,
) -> tuple[bool, str]:
    """Validate or safely initialize a private non-symlink RD_TARGET.

    Returns (reused, cache_class) where cache_class is 'warm', 'cold', or 'rebuilt_incompatible'.
    """
    _check_no_symlink_ancestors(target)
    if require_under_tmp and Path("/tmp") not in target.parents:
        raise ValueError("use a private non-symlink cache under /tmp")
    home = Path.home().absolute()
    if target == repo_root or repo_root in target.parents or target in repo_root.parents or target == home:
        raise ValueError("use a dedicated external build directory")

    existed_before = target.exists()
    dir_fd = _open_dir_nofollow(target, create=True, mode=0o700)
    try:
        st = os.fstat(dir_fd)
        if st.st_uid != os.getuid() or (st.st_mode & 0o022):
            raise ValueError("untrusted build directory")

        marker_name = ".rd-test-cache"
        entries = set(os.listdir(dir_fd))
        if not entries:
            fd = os.open(
                marker_name,
                os.O_WRONLY | os.O_CREAT | os.O_EXCL | os.O_NOFOLLOW | getattr(os, "O_CLOEXEC", 0),
                0o600,
                dir_fd=dir_fd,
            )
            try:
                os.fchmod(fd, 0o600)
                os.write(fd, CACHE_MARKER.encode("utf-8"))
                os.fsync(fd)
            finally:
                os.close(fd)
            _fsync_dir(dir_fd)
            cache_class = "cold"
            reused = False
        else:
            if marker_name not in entries:
                raise ValueError("refusing non-test build directory")
            fd = os.open(
                marker_name,
                os.O_RDONLY | os.O_NOFOLLOW | getattr(os, "O_CLOEXEC", 0),
                dir_fd=dir_fd,
            )
            try:
                mst = os.fstat(fd)
                if not stat.S_ISREG(mst.st_mode) or mst.st_uid != os.getuid() or mst.st_nlink != 1:
                    raise ValueError("refusing non-test build directory")
                content = os.read(fd, 128).decode("utf-8", errors="replace")
            finally:
                os.close(fd)
            if content != CACHE_MARKER:
                raise ValueError("refusing non-test build directory")
            cache_class = "warm" if existed_before else "cold"
            reused = existed_before

        if cache_meta is not None:
            meta_bytes = json.dumps(cache_meta, sort_keys=True, separators=(",", ":")).encode("utf-8")
            existing_meta = None
            if CACHE_META_FILE in os.listdir(dir_fd):
                try:
                    mfd = os.open(
                        CACHE_META_FILE,
                        os.O_RDONLY | os.O_NONBLOCK | os.O_NOFOLLOW | getattr(os, "O_CLOEXEC", 0),
                        dir_fd=dir_fd,
                    )
                    try:
                        mst = os.fstat(mfd)
                        if (stat.S_ISREG(mst.st_mode) and mst.st_uid == os.getuid() and mst.st_nlink == 1
                                and not mst.st_mode & 0o077 and mst.st_size == len(meta_bytes)):
                            existing_meta = os.read(mfd, 16384)
                    finally:
                        os.close(mfd)
                except OSError:
                    existing_meta = None
            if reused and existing_meta != meta_bytes:
                cache_class = "rebuilt_incompatible"
                reused = False
                # No compatibility proof means no reuse. Preserve unknown bytes
                # outside the mounted target, including malformed metadata.
                with _quarantine(target) as saved_fd:
                    for name in sorted(os.listdir(dir_fd)):
                        if name != marker_name:
                            os.rename(name, name, src_dir_fd=dir_fd, dst_dir_fd=saved_fd)
                    _fsync_dir(saved_fd)
                    _fsync_dir(dir_fd)
            if existing_meta != meta_bytes:
                tmp_name = f".{CACHE_META_FILE}.{os.urandom(8).hex()}.tmp"
                mfd = os.open(
                    tmp_name,
                    os.O_WRONLY | os.O_CREAT | os.O_EXCL | os.O_NOFOLLOW | getattr(os, "O_CLOEXEC", 0),
                    0o600,
                    dir_fd=dir_fd,
                )
                try:
                    os.fchmod(mfd, 0o600)
                    os.write(mfd, meta_bytes)
                    os.fsync(mfd)
                finally:
                    os.close(mfd)
                os.replace(tmp_name, CACHE_META_FILE, src_dir_fd=dir_fd, dst_dir_fd=dir_fd)
                _fsync_dir(dir_fd)
        return reused, cache_class
    finally:
        os.close(dir_fd)


def reject_escaping_symlinks(root: Path) -> None:
    """Reject any symlink whose resolved target escapes root."""
    resolved_root = root.resolve(strict=True)
    for dirpath, dirnames, filenames in os.walk(root, followlinks=False):
        base = Path(dirpath)
        for name in dirnames + filenames:
            entry = base / name
            try:
                st = os.lstat(entry)
            except FileNotFoundError:
                continue
            if stat.S_ISLNK(st.st_mode):
                target = entry.resolve(strict=False)
                if not target.is_relative_to(resolved_root):
                    raise ValueError(f"escaping symlink rejected: {entry}")


def read_regular_nofollow(path: Path, max_bytes: int = 128 * 1024 * 1024) -> tuple[bytes, os.stat_result]:
    """Read a regular file without following symlinks and verify identity consistency."""
    fd = os.open(path, os.O_RDONLY | os.O_NOFOLLOW | getattr(os, "O_CLOEXEC", 0))
    try:
        st = os.fstat(fd)
        if not stat.S_ISREG(st.st_mode):
            raise ValueError(f"non-regular input: {path}")
        if st.st_size > max_bytes:
            raise ValueError(f"oversized input: {path}")
        chunks: list[bytes] = []
        total = 0
        while True:
            chunk = os.read(fd, 65536)
            if not chunk:
                break
            total += len(chunk)
            if total > max_bytes:
                raise ValueError(f"oversized input: {path}")
            chunks.append(chunk)
        return b"".join(chunks), st
    finally:
        os.close(fd)


class IntervalTracker:
    """Low-overhead monotonic interval tracker with union-based critical elapsed time."""

    def __init__(self, clock=time.monotonic) -> None:
        self._clock = clock
        self._t0 = clock()
        self.intervals: list[dict] = []

    def now(self) -> float:
        return self._clock() - self._t0

    def record(
        self,
        name: str,
        start_rel: float,
        end_rel: float,
        *,
        kind: str = "step",
        parent: str | None = None,
        measured: bool = True,
        meta: dict | None = None,
    ) -> dict:
        if end_rel < start_rel:
            end_rel = start_rel
        entry = {
            "name": name,
            "kind": kind,
            "start_s": round(start_rel, 6),
            "end_s": round(end_rel, 6),
            "duration_s": round(end_rel - start_rel, 6),
            "parent": parent,
            "measured": bool(measured),
        }
        if meta:
            entry["meta"] = meta
        self.intervals.append(entry)
        return entry

    def critical_elapsed_seconds(self) -> float:
        """Compute union of all measured intervals (never double-counting nested/overlapping work)."""
        spans = sorted(
            (item["start_s"], item["end_s"])
            for item in self.intervals
            if item.get("measured", True) and item["end_s"] >= item["start_s"]
        )
        if not spans:
            return 0.0
        merged_start, merged_end = spans[0]
        total = 0.0
        for s, e in spans[1:]:
            if s <= merged_end:
                if e > merged_end:
                    merged_end = e
            else:
                total += merged_end - merged_start
                merged_start, merged_end = s, e
        total += merged_end - merged_start
        return round(total, 6)

    def to_summary(self) -> dict:
        return {
            "schema": 1,
            "critical_elapsed_s": self.critical_elapsed_seconds(),
            "interval_count": len(self.intervals),
            "intervals": self.intervals,
        }


def run_metadata(root, target, workload, admission, concurrency, *, incremental, hosted, cache):
    profile = "hosted" if hosted else "local"
    policy = root / "AGENTS.md"
    statv = collect_telemetry(target)
    cap = statv["memory_max_bytes"] or 0
    return dict(env_class=profile, profile=profile, engine="classic", workload_kind=workload,
                runner_version="t3.2", toolchain=cargo_toolchain_version(root), cache_class=cache,
                policy_id=hashlib.sha256(policy.read_bytes()).hexdigest() if policy.is_file() else "unknown",
                resource_class=f"{admission['caps']['effective_cpus'] or 0}cpu-{cap}bytes",
                features="gui-ordinary+isolated" if workload == "TARGETED" else "workspace-ordinary+isolated",
                incremental=incremental, **concurrency)


def forecast_metadata(root, env):
    """Read compatibility evidence without creating, relabeling or clearing a target."""
    if not env.get("RD_TARGET") or env.get("CI") or env.get("GITHUB_ACTIONS"):
        return None
    target = Path(env["RD_TARGET"]).absolute()
    _check_no_symlink_ancestors(target)
    if not target.is_dir() or target.stat().st_mode & 0o077 or target.stat().st_uid != os.getuid():
        return None
    marker, _ = read_regular_nofollow(target / ".rd-test-cache", 128)
    actual, st = read_regular_nofollow(target / CACHE_META_FILE, 16384)
    incremental = env.get("RD_LOCAL_INCREMENTAL") == "1"
    expected = dict(schema=1, rust_version=cargo_toolchain_version(root), incremental=incremental, profile="local")
    if marker != CACHE_MARKER.encode() or st.st_mode & 0o077 or st.st_uid != os.getuid() or _strict_json_load(actual) != expected:
        return None
    admission = evaluate_admission(collect_telemetry(target))
    if not admission["allow"]:
        return None
    concurrency = resolve_local_concurrency(env, admission, hosted=False)
    return {kind: run_metadata(root, target, kind, admission, concurrency, incremental=incremental,
                               hosted=False, cache="warm") for kind in ("TARGETED", "FULL")}


def timing_signature(meta: dict) -> str:
    """Stable hash key separating CI/local, historical producers, cache class, profiles, toolchains, and resources."""
    required = (
        "env_class",
        "engine",
        "cache_class",
        "profile",
        "toolchain",
        "workload_kind",
        "runner_version",
        "policy_id",
        "resource_class",
        "features",
        "build_jobs",
        "test_threads", "nested_workers", "incremental",
    )
    payload = {key: meta.get(key) for key in required}
    if isinstance(payload.get("policy_id"), str):
        payload["policy_id"] = payload["policy_id"].lower()
    raw = json.dumps(payload, sort_keys=True, separators=(",", ":")).encode("utf-8")
    return hashlib.sha256(raw).hexdigest()[:24]


def _strict_json_load(raw: bytes) -> dict:
    if len(raw) > MAX_JSON_BYTES:
        raise ValueError("timing history oversized")

    def unique(pairs):
        out = dict(pairs)
        if len(out) != len(pairs):
            raise ValueError("duplicate key in timing history")
        return out

    data = json.loads(raw.decode("utf-8"), object_pairs_hook=unique, parse_constant=lambda c: (_ for _ in ()).throw(ValueError(f"invalid JSON constant: {c}")))
    if not isinstance(data, dict):
        raise ValueError("timing history must be an object")
    return data


def _validate_sample(sample: dict) -> bool:
    if not isinstance(sample, dict):
        return False
    elapsed = sample.get("elapsed_s")
    if not isinstance(elapsed, (int, float)) or isinstance(elapsed, bool) or not math.isfinite(elapsed) or elapsed < 0:
        return False
    if sample.get("warmup") or sample.get("interrupted") or sample.get("unsafe") or sample.get("unexplained_failure"):
        return False
    if sample.get("regression") != "PASS":
        return False
    if not isinstance(sample.get("timestamp_utc"), str) or not sample["timestamp_utc"]:
        return False
    return True


def detect_slowdown(samples: list[dict]) -> dict | None:
    """Warn when 3 consecutive comparable runs exceed the fixed preceding median by >=25% and >=5s."""
    valid = [s["elapsed_s"] for s in samples if _validate_sample(s)]
    if len(valid) < MIN_FORECAST_SAMPLES + 1:
        return None
    streak = valid[-3:]
    baseline_pool = valid[:-3]
    if not baseline_pool:
        return None
    baseline = float(statistics.median(baseline_pool))
    threshold = max(baseline * SLOWDOWN_RATIO, baseline + SLOWDOWN_DELTA_SECONDS)
    if all(value >= threshold for value in streak):
        return {
            "warning": "slowdown_detected",
            "baseline_median_s": round(baseline, 3),
            "threshold_s": round(threshold, 3),
            "streak_s": [round(v, 3) for v in streak],
            "baseline_samples": len(baseline_pool),
        }
    return None


def update_timing_history(
    history_path: Path,
    signature_meta: dict,
    sample: dict,
    *,
    repo_root: Path | None = None,
    _allow_tmp_for_test: bool = False,
) -> dict:
    """Persist up to 10 verified comparable samples per signature and evaluate slowdown warnings."""
    if repo_root is not None and history_path.absolute().is_relative_to(repo_root.absolute()):
        raise ValueError("keep timing history outside the repository")
    if not _allow_tmp_for_test and Path("/tmp") in history_path.absolute().parents:
        raise ValueError("keep persistent timing history outside /tmp")
    _check_no_symlink_ancestors(history_path)

    sig = timing_signature(signature_meta)
    data: dict = {"schema": 1, "signatures": {}}
    if history_path.exists():
        raw, st = read_regular_nofollow(history_path, MAX_JSON_BYTES)
        if st.st_uid != os.getuid() or (st.st_mode & 0o077):
            raise ValueError("untrusted timing history permissions")
        loaded = _strict_json_load(raw)
        if loaded.get("schema") == 1 and isinstance(loaded.get("signatures"), dict):
            data = loaded

    bucket = data["signatures"].get(sig)
    if not isinstance(bucket, dict):
        bucket = {"meta": signature_meta, "samples": []}
    samples = list(bucket.get("samples", []))

    accepted = _validate_sample(sample)
    if accepted:
        samples.append(sample)
        samples = samples[-MAX_HISTORY_SAMPLES:]
    bucket["meta"] = signature_meta
    bucket["samples"] = samples
    data["signatures"][sig] = bucket

    parent_fd = _open_dir_nofollow(history_path.parent, create=True, mode=0o700)
    try:
        os.fchmod(parent_fd, 0o700)
    finally:
        os.close(parent_fd)
    encoded = json.dumps(data, sort_keys=True, indent=2).encode("utf-8")
    atomic_write_private(history_path, encoded, allow_replace=True, mode=0o600)
    warning = detect_slowdown(samples)
    return {
        "signature": sig,
        "accepted": accepted,
        "sample_count": len(samples),
        "warning": warning,
    }


def load_median_duration(history_path: Path, signature_meta: dict) -> tuple[float | None, int]:
    """Return (median_seconds, sample_count) for a signature; median is None with <3 valid samples."""
    _check_no_symlink_ancestors(history_path)
    if not history_path.exists():
        return None, 0
    raw, st = read_regular_nofollow(history_path, MAX_JSON_BYTES)
    if st.st_uid != os.getuid() or (st.st_mode & 0o077):
        raise ValueError("untrusted timing history permissions")
    data = _strict_json_load(raw)
    sig = timing_signature(signature_meta)
    bucket = data.get("signatures", {}).get(sig, {})
    valid = [s["elapsed_s"] for s in bucket.get("samples", []) if _validate_sample(s)]
    if len(valid) < MIN_FORECAST_SAMPLES:
        return None, len(valid)
    return float(statistics.median(valid)), len(valid)


def load_previous_oom_events(state_path: Path) -> dict[str, int]:
    """Load persisted cgroup OOM event counters safely to compute real deltas."""
    _check_no_symlink_ancestors(state_path)
    if not state_path.exists():
        return {}
    raw, st = read_regular_nofollow(state_path, MAX_JSON_BYTES)
    if st.st_uid != os.getuid() or (st.st_mode & 0o077):
        return {}
    data = _strict_json_load(raw)
    return {k: v for k, v in data.items() if isinstance(k, str) and isinstance(v, int) and not isinstance(v, bool) and v >= 0}


def save_oom_events(state_path: Path, events: dict[str, int], *, repo_root: Path | None = None) -> None:
    if repo_root is not None and state_path.absolute().is_relative_to(repo_root.absolute()):
        raise ValueError("keep OOM counter state outside the repository")
    _check_no_symlink_ancestors(state_path)
    parent_fd = _open_dir_nofollow(state_path.parent, create=True, mode=0o700)
    os.close(parent_fd)
    clean = {k: v for k, v in events.items() if isinstance(k, str) and isinstance(v, int) and not isinstance(v, bool) and v >= 0}
    atomic_write_private(state_path, json.dumps(clean, sort_keys=True).encode("utf-8"), allow_replace=True, mode=0o600)


def cargo_toolchain_version(repo_root: Path | None = None) -> str:
    """Return actual running rustc version; fall back to Cargo.toml MSRV only if unavailable."""
    try:
        out = sp.check_output(["rustc", "--version"], stderr=sp.DEVNULL, text=True, timeout=5)
        match = re.search(r"\brustc\s+(\d+\.\d+\.\d+)", out)
        if match:
            return match.group(1)
    except (OSError, sp.SubprocessError):
        pass
    path = (repo_root or Path.cwd()) / "Cargo.toml"
    if not path.is_file():
        return "unknown"
    try:
        return str(tomllib.loads(path.read_text(encoding="utf-8"))["workspace"]["package"]["rust-version"])
    except (KeyError, OSError, tomllib.TOMLDecodeError):
        return "unknown"


def self_test() -> None:
    """Deterministic unit checks covering T3.1 acceptance criteria E01-E08."""
    # E02: effective resource ceilings (8 CPUs, 32 GiB cgroup, 46 GiB tmpfs display, cpuset/quota, missing)
    tel_norm = {
        "affinity_cpus": 8,
        "cpuset_cpus": parse_cpuset("0-2,4,7-9,11"),
        "quota_cpus": parse_cpu_max("max 100000"),
        "sources": {"cpu_quota": quota_source("max 100000")},
        "memory_max_bytes": 32 * 1024**3,
        "memory_current_bytes": 4 * 1024**3,
        "memory_total_bytes": 32 * 1024**3,
        "memory_available_bytes": 28 * 1024**3,
        "memory_events": {"oom": 0, "oom_kill": 0},
        "disk_free_bytes": 46 * 1024**3,
        "target_is_tmpfs": True,
    }
    caps = compute_effective_caps(tel_norm)
    assert caps["effective_cpus"] == 8
    assert caps["effective_memory_bytes"] == 32 * 1024**3
    assert caps["tmpfs_exceeds_memory"] is True
    assert caps["effective_disk_headroom_bytes"] == 28 * 1024**3

    tel_quota = tel_norm | {"quota_cpus": parse_cpu_max("300000 100000"), "cpuset_cpus": parse_cpuset("0-3")}
    assert compute_effective_caps(tel_quota)["effective_cpus"] == 3

    adm_missing = evaluate_admission({"memory_events": {}})
    assert adm_missing["tier"] == "conservative" and adm_missing["allow"] is True and not adm_missing["telemetry_complete"]

    # E03: pressure boundaries (just below and at 70%, 85%, 90%, low disk, OOM event)
    def at_permille(permille: int, **extra) -> dict:
        max_b = 32 * 1024**3
        # Exact integer ceiling so boundary percentages are never rounded 1 byte low.
        used_b = (max_b * permille + 999) // 1000
        return tel_norm | {"memory_current_bytes": used_b, "disk_free_bytes": 10 * 1024**3} | extra

    low_host = at_permille(125, memory_available_bytes=256 * 1024**2)
    host_caps = compute_effective_caps(low_host)
    assert host_caps["memory_headroom_bytes"] == host_caps["effective_disk_headroom_bytes"] == 256 * 1024**2
    assert not evaluate_admission(low_host)["allow"]
    for field in ("memory_current_bytes", "memory_max_bytes", "memory_available_bytes", "memory_total_bytes"):
        incomplete = evaluate_admission(tel_norm | {field: None})
        assert incomplete["tier"] == "conservative" and not incomplete["telemetry_complete"]
    unbounded = tel_norm | dict(memory_max_bytes=None, sources=dict(tel_norm["sources"], memory_max="unbounded"))
    assert evaluate_admission(unbounded)["telemetry_complete"]
    for n, tier in ((699, "normal"), (700, "elevated"), (849, "elevated"),
                    (850, "high"), (899, "high"), (900, "block")):
        total = 64 * 1024**3
        host = at_permille(125, memory_total_bytes=total, memory_available_bytes=total * (1000-n) // 1000)
        assert evaluate_admission(host)["tier"] == tier
        if n >= 700:
            assert evaluate_admission(host | {"memory_current_bytes": None})["tier"] == tier
            assert evaluate_admission(at_permille(n, memory_available_bytes=None))["tier"] == tier
    assert evaluate_admission(at_permille(699))["tier"] == "normal"
    assert evaluate_admission(at_permille(700))["tier"] == "elevated"
    assert evaluate_admission(at_permille(849))["tier"] == "elevated"
    assert evaluate_admission(at_permille(850))["tier"] == "high"
    assert evaluate_admission(at_permille(899))["tier"] == "high"
    blocked = evaluate_admission(at_permille(900))
    assert blocked["tier"] == "block" and blocked["allow"] is False
    oom_hist = evaluate_admission(at_permille(400, memory_events={"oom": 0, "oom_kill": 5}), previous_oom_events={"oom_kill": 5})
    assert oom_hist["tier"] == "normal" and oom_hist["allow"] is True and oom_hist["oom_delta"] == 0
    oom = evaluate_admission(at_permille(400, memory_events={"oom_kill": 1}), previous_oom_events={"oom_kill": 0})
    assert oom["tier"] == "block" and oom["allow"] is False and oom["oom_delta"] == 1
    # Full 64-hex policy_id case-normalized in timing_signature
    assert timing_signature({"policy_id": "AB" * 32}) == timing_signature({"policy_id": "ab" * 32})
    # World-writable non-sticky ancestor rejected
    with tempfile.TemporaryDirectory() as tmp:
        ww = Path(tmp) / "ww"
        ww.mkdir(mode=0o777)
        ww.chmod(0o777)
        try:
            _check_no_symlink_ancestors(ww / "hist.json")
        except ValueError:
            pass
        else:
            raise AssertionError("accepted world-writable non-sticky ancestor")
        # Symlink ancestor rejected in load_median_duration before exists()
        sym = Path(tmp) / "symdir"
        sym.symlink_to(Path(tmp))
        try:
            load_median_duration(sym / "missing.json", {})
        except ValueError:
            pass
        else:
            raise AssertionError("accepted symlink ancestor in load_median_duration")
    low_disk = evaluate_admission(at_permille(400, disk_free_bytes=128 * 1024**2))
    assert low_disk["tier"] == "block" and low_disk["allow"] is False

    # Concurrency allowlist rejects invalid/non-integer/out-of-range overrides
    maximum = dict(build_jobs=6, test_threads=8, nested_workers=2)
    def limits(n, **fields):
        return group_limits(at_permille(n, **fields), {"oom_kill": 0}, maximum)
    assert group_limits(low_host, {}, maximum) == (0, 0, 0)
    assert quota_source("max 100000") == "unbounded" and quota_source("100000 100000") == "measured"
    for raw in (None, "", "max", "max 0", "max invalid", "100 invalid", "max 10 extra"):
        assert quota_source(raw) == "missing"
    assert evaluate_admission(tel_quota)["telemetry_complete"]
    no_quota = {"sources": {"cpu_quota": "missing"}}
    for missing in (no_quota, {"memory_events": {}}, {"memory_events": {"oom_kill": 0}},
                    dict(no_quota, memory_events={}), {"affinity_cpus": None}, {"cpuset_cpus": None}):
        admission = evaluate_admission(tel_norm | missing)
        assert not admission["telemetry_complete"] and admission["tier"] == "conservative"
        assert admission["no_parallel_heavy"] and limits(200, **missing) == (3, 4, 1)
        assert resolve_local_concurrency({"RD_LOCAL_NESTED_WORKERS": "2"}, admission, hosted=False)["nested_workers"] == 1
        assert limits(900, **missing) == (0, 0, 0)
    assert limits(200, **no_quota, memory_events={"oom_kill": 1}) == (0, 0, 0)
    assert not complete_events(parse_memory_events("oom 0\noom_kill invalid"))
    assert complete_events(parse_memory_events("oom 0\noom_kill 0"))
    assert limits(699)[2] == 2 and limits(700) == (3, 4, 1) and limits(850) == (2, 2, 1)
    for stopped in (limits(900), limits(300, memory_events={"oom_kill": 1}), limits(300, disk_free_bytes=1)):
        trace = iter([limits(699), limits(700), limits(850), stopped])
        gate = GroupAdmission(lambda: next(trace))
        env = {}
        for jobs in ("6", "3", "2"):
            with gate.enter(env) as child:
                assert child["CARGO_BUILD_JOBS"] == jobs and gate.running == 1
        try:
            with gate.enter(env):
                raise AssertionError("admitted heavy work after pressure")
        except ResourceBlocked:
            assert gate.running == 0 and not env
    # If the first group is finishing under pressure, wait and sample again.
    sequence = iter((limits(699), limits(850), limits(900)))
    gate = GroupAdmission(lambda: next(sequence))
    with gate.enter({}):
        waiting = threading.Event()
        stayed_blocked = threading.Event()

        def pressure_sample():
            waiting.set()
            return next(sequence)

        def second_group():
            try:
                with gate.enter({}):
                    return
            except ResourceBlocked:
                stayed_blocked.set()

        gate.sample = pressure_sample
        worker = threading.Thread(target=second_group)
        worker.start()
        assert waiting.wait(5)
    worker.join(5)
    assert not worker.is_alive() and stayed_blocked.is_set() and gate.running == 0
    adm_ok = evaluate_admission(at_permille(200))
    assert resolve_local_concurrency({}, adm_ok, hosted=True) == {"build_jobs": 3, "test_threads": 0, "nested_workers": 1}
    assert resolve_local_concurrency({}, adm_ok, hosted=False)["build_jobs"] == 6
    assert resolve_local_concurrency({"RD_LOCAL_BUILD_JOBS": "4"}, adm_ok, hosted=False)["build_jobs"] == 4
    assert resolve_local_concurrency({"RD_LOCAL_BUILD_JOBS": "16"}, adm_ok, hosted=False)["build_jobs"] == 6
    for bad in ("0", "-1", "abc", "999", "4;id"):
        try:
            resolve_local_concurrency({"RD_LOCAL_BUILD_JOBS": bad}, adm_ok, hosted=False)
        except ValueError:
            pass
        else:
            raise AssertionError(f"accepted invalid override {bad!r}")

    # E04: nested, overlapping, and sub-second intervals counted once in critical elapsed union
    fake_now = [100.0]
    tracker = IntervalTracker(clock=lambda: fake_now[0])
    tracker.record("outer", 0.0, 10.0, kind="command")
    tracker.record("inner_build", 1.0, 4.0, kind="cargo_build", parent="outer")
    tracker.record("overlap", 8.0, 12.0, kind="step")
    tracker.record("subsec", 13.0, 13.25, kind="step")
    assert abs(tracker.critical_elapsed_seconds() - 12.25) < 1e-6

    # E01 & atomic write safety
    with tempfile.TemporaryDirectory() as tmp:
        root = Path(tmp)
        repo = root / "repo"
        repo.mkdir()
        target = root / "target"
        reused, cls = ensure_test_target(target, repo_root=repo, require_under_tmp=False, cache_meta={"tc": "1.93.1"})
        assert not reused and cls == "cold"
        reused, cls = ensure_test_target(target, repo_root=repo, require_under_tmp=False, cache_meta={"tc": "1.93.1"})
        assert reused and cls == "warm"
        reused, cls = ensure_test_target(target, repo_root=repo, require_under_tmp=False, cache_meta={"tc": "1.94.0"})
        assert not reused and cls == "rebuilt_incompatible"
        (target / "prior").write_text("private fixture")
        (target / CACHE_META_FILE).unlink()
        reused, cls = ensure_test_target(target, repo_root=repo, require_under_tmp=False, cache_meta={"tc": "1.94.0"})
        assert not reused and cls == "rebuilt_incompatible" and not (target / "prior").exists()
        assert [p.read_text() for p in target.parent.glob(".rd-incompatible-*/prior")] == ["private fixture"]
        with locked_target(target, repo):
            try:
                with locked_target(target, repo):
                    raise AssertionError("parallel writer admitted")
            except BlockingIOError:
                pass
        # Symlink target rejected
        link = root / "link-target"
        link.symlink_to(target)
        try:
            ensure_test_target(link, repo_root=repo, require_under_tmp=False)
        except ValueError:
            pass
        else:
            raise AssertionError("accepted symlink target")
        # Escaping symlink rejected
        escape_dir = root / "escape"
        escape_dir.mkdir()
        (escape_dir / "bad").symlink_to(repo)
        try:
            reject_escaping_symlinks(escape_dir)
        except ValueError:
            pass
        else:
            raise AssertionError("accepted escaping symlink")
        # Exclusive atomic write refuses overwrite and leaves no temp file
        report_file = root / "report.json"
        atomic_write_private(report_file, b'{"ok":true}', allow_replace=False)
        assert report_file.stat().st_mode & 0o777 == 0o600
        try:
            atomic_write_private(report_file, b'{"bad":true}', allow_replace=False)
        except FileExistsError:
            pass
        else:
            raise AssertionError("overwrote existing report")
        assert report_file.read_bytes() == b'{"ok":true}'

    # E08: timing history separation, bad samples, 10-entry cap, fixed baseline slowdown streaks
    base_meta = {
        "env_class": "local",
        "engine": "classic",
        "cache_class": "warm",
        "profile": "local",
        "toolchain": "1.93.1",
        "workload_kind": "FULL",
        "runner_version": "t3.1",
        "policy_id": "p1",
        "resource_class": "8cpu-32g",
        "features": "default",
        "build_jobs": 6,
        "test_threads": 8,
    }
    cold_meta = base_meta | {"cache_class": "cold"}
    assert timing_signature(base_meta) != timing_signature(cold_meta)

    def mk_sample(elapsed, **kw):
        return {"elapsed_s": elapsed, "regression": "PASS", "timestamp_utc": "2026-12-26T00:00:00Z"} | kw

    assert detect_slowdown([mk_sample(100), mk_sample(100), mk_sample(100)]) is None
    assert detect_slowdown([mk_sample(100), mk_sample(100), mk_sample(126), mk_sample(126), mk_sample(126)]) is not None
    # Below 25% ratio (120/100 = 20%) does not trigger
    assert detect_slowdown([mk_sample(100), mk_sample(100), mk_sample(120), mk_sample(120), mk_sample(120)]) is None
    # Below 5s delta (10 -> 14 = +40%, +4s) does not trigger
    assert detect_slowdown([mk_sample(10), mk_sample(10), mk_sample(14), mk_sample(14), mk_sample(14)]) is None
    # Exact boundary: 20 -> 25 (+25% AND +5s) triggers
    assert detect_slowdown([mk_sample(20), mk_sample(20), mk_sample(25), mk_sample(25), mk_sample(25)]) is not None
    # Bad samples ignored; 10-entry bound enforced and persisted on disk
    with tempfile.TemporaryDirectory() as tmp:
        hist = Path(tmp) / "history.json"
        for i in range(12):
            res = update_timing_history(hist, base_meta, mk_sample(100.0 + i), _allow_tmp_for_test=True)
        assert res["sample_count"] == MAX_HISTORY_SAMPLES
        res_bad = update_timing_history(hist, base_meta, mk_sample(float("nan")), _allow_tmp_for_test=True)
        assert res_bad["accepted"] is False and res_bad["sample_count"] == MAX_HISTORY_SAMPLES
        targeted = dict(base_meta, workload_kind="TARGETED", features="gui-ordinary+isolated")
        assert load_median_duration(hist, targeted) == (None, 0)
        for seconds in (24, 26, 22):
            update_timing_history(hist, targeted, mk_sample(seconds), _allow_tmp_for_test=True)
        assert load_median_duration(hist, targeted) == (24, 3)
        assert load_median_duration(hist, dict(targeted, build_jobs=1)) == (None, 0)
        med, cnt = load_median_duration(hist, base_meta)
        assert cnt == MAX_HISTORY_SAMPLES and med is not None and med >= 102.0
        # /tmp rejection stays enforced by default
        try:
            update_timing_history(Path("/tmp/should-refuse-rd-timing-history.json"), base_meta, mk_sample(100.0))
        except ValueError:
            pass
        else:
            raise AssertionError("accepted /tmp persistent timing history")
