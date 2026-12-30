"""Deterministic local test selector in shadow mode (T3.3).

Plans are observational only during T3 bootstrap and never lower FULL obligations.
Callers cannot request a weaker level than the deterministic minimum.
"""
from __future__ import annotations

import argparse
from collections import deque
import fnmatch
import hashlib
import json
import os
from pathlib import Path
import re
import subprocess as sp
import sys
import tempfile
import time

sys.path.insert(0, str(Path(__file__).resolve().parent))
import evidence

GUI_COMMANDS = (
    "cargo fmt --all -- --check",
    "cargo clippy -p revolution-drive-gui --all-targets --locked --offline -- -D warnings",
    "cargo test -p revolution-drive-gui --locked --offline --no-fail-fast",
    "cargo build -p revolution-drive-cli -p revolution-drive-gui -p revolution-drive-composition --locked --offline",
    "cargo build -p revolution-drive-cli -p revolution-drive-gui -p revolution-drive-composition --locked --offline "
    "--features revolution-drive-composition/isolated-fixtures",
)
LEVEL_ORDER = {"QUICK": 0, "TARGETED": 1, "FULL": 2}
IMPACT_FILE = "scripts/test-impact.json"
MAX_JSON_BYTES = 4 * 1024 * 1024
HIGH_MAX_INTERIM_CORRECTIONS = 2
MIN_FORECAST_SAMPLES = 3
ECONOMIC_RATIO = 0.80
ECONOMIC_MIN_SAVING_S = 20.0
ALLOWED_COMMAND_FAMILIES = frozenset({
    "common_guards",
    "docs",
    "locales",
    "packaging_inputs",
    "gui_smoke",
    "rust_targeted",
    "data_safety",
    "full_suite",
})


def strict_json_loads(raw: bytes | str) -> dict:
    if isinstance(raw, bytes):
        if len(raw) > MAX_JSON_BYTES:
            raise ValueError("oversized JSON input")
        text = raw.decode("utf-8")
    else:
        if len(raw.encode("utf-8")) > MAX_JSON_BYTES:
            raise ValueError("oversized JSON input")
        text = raw

    def unique(pairs):
        out = dict(pairs)
        if len(out) != len(pairs):
            raise ValueError("duplicate JSON key")
        return out

    def reject_const(token):
        raise ValueError(f"invalid JSON constant: {token}")

    data = json.loads(text, object_pairs_hook=unique, parse_constant=reject_const)
    if not isinstance(data, dict):
        raise ValueError("JSON root must be an object")
    return data


def _canonical_bytes(obj: dict) -> bytes:
    return json.dumps(obj, sort_keys=True, separators=(",", ":")).encode("utf-8")


def _validate_rel_path(path: str) -> str:
    if not isinstance(path, str) or not path or "\x00" in path or "\n" in path or "\r" in path:
        raise ValueError("invalid path in selector input")
    if path.startswith("/") or path.startswith("\\"):
        raise ValueError(f"absolute path rejected: {path}")
    parts = path.replace("\\", "/").split("/")
    if ".." in parts:
        raise ValueError(f"parent traversal rejected: {path}")
    return "/".join(p for p in parts if p and p != ".")


def _matches_pattern(rel_path: str, pattern: str) -> bool:
    if pattern.endswith("/**"):
        prefix = pattern[:-3]
        return rel_path == prefix or rel_path.startswith(prefix + "/")
    return fnmatch.fnmatchcase(rel_path, pattern)


def load_impact_rules(root: Path = Path("."), impact_rel: str = IMPACT_FILE) -> dict:
    """Load and validate scripts/test-impact.json against real inventories."""
    path = root / impact_rel
    if path.is_symlink() or not path.is_file():
        raise ValueError("missing or symlinked test-impact.json")
    fd = os.open(path, os.O_RDONLY | os.O_NOFOLLOW | getattr(os, "O_CLOEXEC", 0))
    try:
        chunks: list[bytes] = []
        while chunk := os.read(fd, 65536):
            chunks.append(chunk)
        raw = b"".join(chunks)
    finally:
        os.close(fd)
    data = strict_json_loads(raw)
    if data.get("schema") != 1:
        raise ValueError("unsupported test-impact schema")
    if data.get("default_minimum") != "FULL":
        raise ValueError("default_minimum must remain FULL")
    if data.get("feature_sets") != [list(f) for f in FEATURE_SETS]:
        raise ValueError("unsupported feature matrix")
    rules = data.get("rules")
    if not isinstance(rules, list) or not rules:
        raise ValueError("missing impact rules")
    seen_names: set[str] = set()
    for rule in rules:
        name = rule.get("name")
        if not isinstance(name, str) or not name or name in seen_names:
            raise ValueError(f"invalid or duplicate rule name: {name}")
        seen_names.add(name)
        if rule.get("minimum") not in LEVEL_ORDER:
            raise ValueError(f"invalid minimum in rule {name}")
        groups = rule.get("groups")
        if not isinstance(groups, list) or not groups or not set(groups) <= ALLOWED_COMMAND_FAMILIES:
            raise ValueError(f"unapproved command family in rule {name}")
        if not isinstance(rule.get("patterns"), list) or not rule["patterns"]:
            raise ValueError(f"missing patterns in rule {name}")

    invariants = data.get("data_safety_invariants")
    if (not isinstance(invariants, list) or len(invariants) != 10
            or {i["id"] for i in invariants} != {"trash_only", "conflict_preservation", "recovery_consent",
                "atomic_persistence", "mass_change_hold", "lost_acknowledgement", "profile_isolation",
                "exclusion", "restart", "persistence_failure"}):
        raise ValueError("expected exactly 10 data_safety_invariants")

    rust_path = root / evidence.RUST
    cases_path = root / evidence.CASES
    rust_ids = set(rust_path.read_text(encoding="utf-8").splitlines())
    cases = strict_json_loads(cases_path.read_bytes())
    for inv in invariants:
        if not inv.get("id") or not inv.get("assertion"):
            raise ValueError("incomplete data safety invariant")
        if inv.get("case") not in cases:
            raise ValueError(f"unknown invariant case: {inv.get('case')}")
        tests = inv.get("tests")
        if not isinstance(tests, list) or not tests:
            raise ValueError(f"invariant {inv.get('id')} has no tests")
        for tid in tests:
            if "/" in tid and tid not in rust_ids:
                raise ValueError(f"invariant {inv.get('id')} references missing Rust test: {tid}")
            if "/" not in tid and tid not in {t for r in cases.values() for t in r["tests"]}:
                raise ValueError(f"invariant {inv.get('id')} references missing check: {tid}")
    return data


def inventory_gap_summary(root: Path = Path(".")) -> dict:
    """Measure retained Rust IDs not directly referenced by any product case."""
    cases = strict_json_loads((root / evidence.CASES).read_bytes())
    rust_ids = set((root / evidence.RUST).read_text(encoding="utf-8").splitlines())
    mapped_rust = {t for row in cases.values() for t in row["tests"] if "/" in t}
    unmapped = sorted(rust_ids - mapped_rust)
    return {
        "cases_count": len(cases),
        "rust_total": len(rust_ids),
        "rust_mapped_by_cases": len(mapped_rust),
        "rust_unmapped_by_cases": len(unmapped),
    }


def build_reverse_dep_graph(metadata: dict) -> tuple[dict[str, set[str]], dict[str, set[str]]]:
    """Build reverse dependency graph (including dev/build/feature edges) and package->target map.

    Returns (reverse_deps, pkg_targets) where keys are canonical package IDs.
    """
    ws_ids = set(metadata.get("workspace_members") or [])
    packages = {p["id"]: p for p in (metadata.get("packages") or [])}
    name_to_ids: dict[str, list[str]] = {}
    pkg_targets: dict[str, set[str]] = {}
    reverse: dict[str, set[str]] = {}

    for pid in ws_ids:
        pkg = packages.get(pid)
        if not pkg:
            continue
        name_to_ids.setdefault(pkg["name"], []).append(pid)
        reverse.setdefault(pid, set())
        targets = set()
        for t in pkg.get("targets") or []:
            kinds = set(t.get("kind") or [])
            if kinds & {"lib", "bin", "test", "proc-macro"}:
                targets.add(str(t["name"]).replace("-", "_"))
        pkg_targets[pid] = targets

    # Also support resolve graph (handles renamed packages and feature-only edges cleanly).
    resolve = metadata.get("resolve") or {}
    nodes = resolve.get("nodes") or []
    if nodes:
        for node in nodes:
            src_id = node.get("id")
            if src_id not in ws_ids:
                continue
            for dep in node.get("deps") or []:
                dep_id = dep.get("pkg")
                if dep_id in ws_ids:
                    reverse.setdefault(dep_id, set()).add(src_id)
            for dep_id in node.get("dependencies") or []:
                if dep_id in ws_ids:
                    reverse.setdefault(dep_id, set()).add(src_id)
    else:
        for pid in ws_ids:
            pkg = packages.get(pid)
            if not pkg:
                continue
            for dep in pkg.get("dependencies") or []:
                dep_name = dep.get("name")
                for target_id in name_to_ids.get(dep_name, []):
                    reverse.setdefault(target_id, set()).add(pid)
    return reverse, pkg_targets


def transitive_reverse_dependents(reverse: dict[str, set[str]], seeds: set[str]) -> set[str]:
    """Compute transitive closure over reverse edges with a visited set (cycle-safe)."""
    visited = set(seeds)
    queue = deque(sorted(seeds))
    while queue:
        cur = queue.popleft()
        for nxt in sorted(reverse.get(cur, set())):
            if nxt not in visited:
                visited.add(nxt)
                queue.append(nxt)
    return visited


def _clean_env() -> dict[str, str]:
    env = {"PATH": os.environ.get("PATH", "/usr/bin:/bin"), "LC_ALL": "C.UTF-8", "GIT_CONFIG_NOSYSTEM": "1",
           "GIT_CONFIG_GLOBAL": os.devnull, "GIT_TERMINAL_PROMPT": "0", "PYTHONDONTWRITEBYTECODE": "1"}
    if "CARGO_HOME" in os.environ:
        env["CARGO_HOME"] = os.environ["CARGO_HOME"]
    if "RUSTUP_HOME" in os.environ:
        env["RUSTUP_HOME"] = os.environ["RUSTUP_HOME"]
    return env


def _read_json_nofollow(path: Path) -> dict:
    if path.is_symlink() or not path.is_file():
        raise ValueError(f"missing or symlinked JSON file: {path}")
    fd = os.open(path, os.O_RDONLY | getattr(os, "O_NOFOLLOW", 0) | getattr(os, "O_CLOEXEC", 0))
    try:
        chunks: list[bytes] = []
        total = 0
        while chunk := os.read(fd, 65536):
            total += len(chunk)
            if total > MAX_JSON_BYTES:
                raise ValueError("oversized JSON input")
            chunks.append(chunk)
        return strict_json_loads(b"".join(chunks))
    finally:
        os.close(fd)


def _write_receipt_exclusive(path: Path, data: dict) -> str:
    raw = json.dumps(data, sort_keys=True, indent=2).encode("utf-8")
    parent_fd = os.open(path.parent, os.O_RDONLY | os.O_DIRECTORY | getattr(os, "O_NOFOLLOW", 0) | getattr(os, "O_CLOEXEC", 0))
    try:
        flags = os.O_WRONLY | os.O_CREAT | os.O_EXCL | getattr(os, "O_NOFOLLOW", 0)
        fd = os.open(path.name, flags, mode=0o600, dir_fd=parent_fd)
        try:
            os.fchmod(fd, 0o600)
            mv = memoryview(raw)
            off = 0
            while off < len(mv):
                n = os.write(fd, mv[off:])
                if n <= 0:
                    raise OSError("short write")
                off += n
            os.fsync(fd)
        finally:
            os.close(fd)
        os.fsync(parent_fd)
    finally:
        os.close(parent_fd)
    return hashlib.sha256(raw).hexdigest()


def collect_material_state(repo: Path, paths: list[str]) -> dict[str, dict]:
    """Capture exact index/worktree modes and byte digests for every relevant path."""
    env = _clean_env()
    ls_out = sp.check_output(
        ["git", "-C", str(repo), "-c", "core.quotepath=false", "-c", "core.hooksPath=/dev/null", "-c", "core.fsmonitor=false", "ls-files", "-s", "-z"],
        env=env,
    )
    index_map: dict[str, tuple[str, str]] = {}
    for rec in ls_out.split(b"\0"):
        if not rec:
            continue
        meta, raw_p = rec.split(b"\t", 1)
        mode, oid, _stage = meta.decode("ascii").split()
        index_map[os.fsdecode(raw_p)] = (mode, oid)
    state: dict[str, dict] = {}
    for rel in sorted({_validate_rel_path(p) for p in paths}):
        idx_mode, idx_oid = index_map.get(rel, (None, None))
        fp = repo / rel
        if fp.is_symlink():
            state[rel] = {"index_mode": idx_mode, "index_oid": idx_oid, "exists": True, "worktree_mode": "120000", "worktree_sha256": None, "symlink": True}
        elif fp.is_file():
            st = os.lstat(fp)
            fd = os.open(fp, os.O_RDONLY | getattr(os, "O_NOFOLLOW", 0) | getattr(os, "O_CLOEXEC", 0))
            try:
                h = hashlib.sha256()
                while chunk := os.read(fd, 65536):
                    h.update(chunk)
            finally:
                os.close(fd)
            state[rel] = {
                "index_mode": idx_mode,
                "index_oid": idx_oid,
                "exists": True,
                "worktree_mode": "100755" if (st.st_mode & 0o111) else "100644",
                "worktree_sha256": h.hexdigest(),
            }
        else:
            state[rel] = {"index_mode": idx_mode, "index_oid": idx_oid, "exists": False, "worktree_mode": None, "worktree_sha256": None}
    return state


def normalize_policy_id(policy_id: str) -> str:
    """Normalize policy ID to full 64-hex when given, preserving non-hex test IDs."""
    if not isinstance(policy_id, str) or not policy_id:
        raise ValueError("invalid policy_id")
    return policy_id.lower()


def load_cargo_metadata(root: Path = Path("."), features: list[str] | None = None) -> dict:
    """Invoke locked offline cargo metadata safely with scrubbed environment."""
    cmd = ["cargo", "metadata", "--format-version", "1", "--offline", "--locked"]
    if features:
        cmd += ["--features", ",".join(features)]
    raw = sp.check_output(cmd, cwd=root, env=_clean_env(), stderr=sp.PIPE, timeout=60)
    return strict_json_loads(raw)


_FIXTURES = "revolution-drive-composition/isolated-fixtures"
_LEGACY = "revolution-drive-adapter-sqlite/legacy-fixtures"
FEATURE_SETS = ((), (_FIXTURES,), (_LEGACY,), (_FIXTURES, _LEGACY))


def _projection(meta):
    """Remove checkout-specific paths and keep package, target and edge identities."""
    root = Path(meta["workspace_root"])
    ids = set(meta["workspace_members"])
    nodes = meta["resolve"]["nodes"]
    pkgs = [p for p in meta["packages"] if p["id"] in ids]
    if (not root.is_absolute() or not ids or len(ids) != len(meta["workspace_members"])
            or len(pkgs) != len(ids) or {p["id"] for p in pkgs} != ids
            or {n["id"] for n in nodes if n["id"] in ids} != ids
            or len([n for n in nodes if n["id"] in ids]) != len(ids)):
        raise ValueError("incomplete workspace")
    package_ids = {p["id"] for p in meta["packages"]}
    resolved = {node["id"] for node in nodes}
    if (len(package_ids) != len(meta["packages"]) or len(resolved) != len(nodes)
            or resolved != package_ids):
        raise ValueError("unresolved Cargo packages")
    for node in nodes:
        deps, edges = node["deps"], node["dependencies"]
        if (not isinstance(deps, list) or not isinstance(edges, list)
                or {dep["pkg"] for dep in deps} != set(edges) or not set(edges) <= resolved):
            raise ValueError("incomplete Cargo dependency list")
    for pkg in pkgs:
        if not isinstance(pkg["targets"], list) or any(
                not isinstance(t["kind"], list) or not t["kind"] or not isinstance(t["name"], str)
                or not t["name"] for t in pkg["targets"]):
            raise ValueError("incomplete Cargo targets")
    names = {p["id"]: p["name"] for p in pkgs}
    if len(set(names.values())) != len(names):
        raise ValueError("ambiguous package")
    reverse, targets = build_reverse_dep_graph(meta)
    result = {}
    owners = {}
    for p in pkgs:
        pid = p["id"]
        path = _validate_rel_path(Path(p["manifest_path"]).relative_to(root).as_posix())
        if not path.endswith("/Cargo.toml") or not targets[pid]:
            raise ValueError("no selectable target")
        for t in targets[pid]:
            if owners.setdefault(t, pid) != pid:
                raise ValueError("ambiguous test target")
        result[names[pid]] = dict(directory=path.rsplit("/", 1)[0], targets=sorted(targets[pid]),
                                  dependents=sorted(names[x] for x in reverse[pid]))
    return result


def _snapshot_graph(repo, revision=None):
    """Materialize only manifests and source names. Never run a build script."""
    import review_state as rs
    with tempfile.TemporaryDirectory(prefix="rd-metadata-") as tmp:
        root = Path(tmp)
        if revision is not None:
            rs.validate_oid(revision, rs.inspect_repo(str(repo))["object_format"])
            raw = rs.git_bytes(repo, "ls-tree", "-r", "--name-only", "-z", revision)
        else:
            raw = rs.git_bytes(repo, "ls-files", "-co", "--exclude-standard", "-z")
        for name in sorted(set(x for x in raw.split(b"\0") if x)):
            path = _validate_rel_path(os.fsdecode(name))
            target = root / path
            manifest = target.name in ("Cargo.toml", "Cargo.lock")
            if not manifest and target.suffix != ".rs":
                continue
            current = repo / path
            if revision is None:
                if current.resolve() != current.absolute():
                    raise ValueError("symlinked Cargo input")
                if not current.exists():
                    continue
                if not current.is_file():
                    raise ValueError("unsupported Cargo input")
            target.parent.mkdir(parents=True, exist_ok=True)
            data = b""
            if manifest:
                data = current.read_bytes() if revision is None else rs.git_bytes(repo, "show", revision + ":" + path)
            target.write_bytes(data)
        graphs = {}
        for features in FEATURE_SETS:
            data = load_cargo_metadata(root, list(features))
            if Path(data["workspace_root"]) != root:
                raise ValueError("wrong metadata root")
            graph = _projection(data)
            manifests = {p.parent.relative_to(root).as_posix() for p in root.glob("crates/*/Cargo.toml")}
            if {r["directory"] for r in graph.values()} != manifests or len(graph) != len(manifests):
                raise ValueError("incomplete workspace manifest coverage")
            for name in features:
                pkg, feature = name.split("/")
                if not any(item["name"] == pkg and item["id"] in data["workspace_members"]
                           and any(node["id"] == item["id"] and feature in node["features"]
                                   for node in data["resolve"]["nodes"]) for item in data["packages"]):
                    raise ValueError("missing requested feature")
            graphs[",".join(features) or "default"] = graph
        return graphs


def _combine_graphs(current, base, paths):
    expected = {",".join(f) or "default" for f in FEATURE_SETS}
    reverse, targets, directories = {}, {}, {}
    for collection in (current, base):
        if not isinstance(collection, dict) or set(collection) != expected:
            raise ValueError("missing feature graph")
        for graph in collection.values():
            if not graph or graph.keys() != collection["default"].keys():
                raise ValueError("incomplete feature graph")
            for name, row in graph.items():
                if (not isinstance(row["targets"], list) or not row["targets"]
                        or not isinstance(row["dependents"], list) or not set(row["dependents"]) <= graph.keys()
                        or row["directory"] != collection["default"][name]["directory"]):
                    raise ValueError("unresolved edge")
                reverse.setdefault(name, set()).update(row["dependents"])
                targets.setdefault(name, set()).update(row["targets"])
                directories.setdefault(row["directory"], set()).add(name)
    seeds = set()
    for path in paths:
        matching = [d for d in directories if path.startswith(d + "/")]
        if path.startswith("crates/") and not matching:
            raise ValueError("missing package")
        for d in matching:
            seeds.update(directories[d])
    impacted = transitive_reverse_dependents(reverse, seeds)
    selected = sorted((p, t) for p in impacted for t in targets[p])
    return {"sha256": hashlib.sha256(_canonical_bytes([current, base])).hexdigest(),
            "features": sorted(expected), "targets": [list(x) for x in selected]}


def collect_git_changes(repo: Path) -> list[str]:
    """Collect union of staged, unstaged, untracked, renamed (both sides), deleted, and mode changes via -z."""
    env = _clean_env()

    def git_out(*args: str) -> bytes:
        return sp.check_output(
            ["git", "-C", str(repo), "-c", "core.quotepath=false", "-c", "core.hooksPath=/dev/null", "-c", "core.fsmonitor=false", *args],
            env=env,
        )

    paths: set[str] = set()
    for args in (
        ("diff", "--cached", "--name-status", "-z", "-M"),
        ("diff", "--name-status", "-z", "-M"),
    ):
        tokens = [os.fsdecode(t) for t in git_out(*args).split(b"\0") if t]
        idx = 0
        while idx < len(tokens):
            status = tokens[idx]
            idx += 1
            if status.startswith(("R", "C")) and idx + 1 < len(tokens):
                paths.add(_validate_rel_path(tokens[idx]))
                paths.add(_validate_rel_path(tokens[idx + 1]))
                idx += 2
            elif idx < len(tokens):
                paths.add(_validate_rel_path(tokens[idx]))
                idx += 1

    untracked = [os.fsdecode(t) for t in git_out("ls-files", "--others", "--exclude-standard", "-z").split(b"\0") if t]
    for item in untracked:
        paths.add(_validate_rel_path(item))
    return sorted(paths)


def evaluate_economic_promotion(
    minimum: str,
    *,
    predicted_targeted_s: float | None,
    targeted_samples: int,
    predicted_full_s: float | None,
    full_samples: int,
    spare_full_available: bool,
) -> tuple[str, dict]:
    """Apply exact S10/S11 economic promotion rules.

    Promotes TARGETED -> FULL when predicted_targeted >= 0.80 * predicted_full
    OR (predicted_full - predicted_targeted) < 20s, provided >=3 samples each
    and a spare FULL exists without consuming protected capacity.
    """
    info: dict = {
        "evaluated": False,
        "promoted": False,
        "reason": "not_applicable",
        "targeted_samples": targeted_samples,
        "full_samples": full_samples,
        "predicted_targeted_s": predicted_targeted_s,
        "predicted_full_s": predicted_full_s,
        "spare_full_available": bool(spare_full_available),
    }
    if minimum != "TARGETED":
        return minimum, info
    if targeted_samples < MIN_FORECAST_SAMPLES or full_samples < MIN_FORECAST_SAMPLES:
        info["reason"] = "insufficient_samples"
        return minimum, info
    if predicted_targeted_s is None or predicted_full_s is None or predicted_full_s <= 0 or predicted_targeted_s < 0:
        info["reason"] = "missing_or_invalid_estimate"
        return minimum, info
    info["evaluated"] = True
    ratio = predicted_targeted_s / predicted_full_s
    saving = predicted_full_s - predicted_targeted_s
    info["ratio"] = round(ratio, 6)
    info["saving_s"] = round(saving, 3)
    should_promote = (ratio >= ECONOMIC_RATIO) or (saving < ECONOMIC_MIN_SAVING_S)
    if not should_promote:
        info["reason"] = "targeted_worthwhile"
        return "TARGETED", info
    if not spare_full_available:
        info["reason"] = "declined_protected_full_reserve"
        return "TARGETED", info
    info["promoted"] = True
    info["reason"] = "ratio_ge_80pct" if ratio >= ECONOMIC_RATIO else "saving_lt_20s"
    return "FULL", info


def _margin_only(old, new):
    # Exact syntax in a reviewed file. No action, binding, string or flow changes.
    rows = old.splitlines(keepends=True)
    after = new.splitlines(keepends=True)
    if len(rows) != len(after) or rows == after:
        return False
    pattern = re.compile(rb"([ ]+(?:page|row)\.set_margin_(?:start|end|top|bottom)\()([0-9]{1,2})(\);\n)")
    for a, b in zip(rows, after):
        if a == b:
            continue
        x, y = pattern.fullmatch(a), pattern.fullmatch(b)
        if not x or not y or x[1] != y[1] or max(int(x[2]), int(y[2])) > 32:
            return False
    return True


def _layout(repo, paths, tree):
    import review_state as rs
    rel = "crates/gui/src/notifications.rs"
    if paths != [rel] or not tree:
        return False
    current = collect_material_state(repo, paths)[rel]
    if current["worktree_mode"] != "100644" or current["index_mode"] != "100644":
        return False
    try:
        prior = rs.git_bytes(repo, "show", tree + ":" + rel)
        new = (repo / rel).read_bytes()
        staged = rs.git_bytes(repo, "show", ":" + rel)
        return staged in (prior, new) and _margin_only(prior, new)
    except (OSError, ValueError, sp.SubprocessError):
        return False


def _safety(observed, rules):
    names = {item["id"] for item in rules["data_safety_invariants"]}
    needed = {t for item in rules["data_safety_invariants"] for t in item["tests"]}
    return (len(names) == 10 and needed <= set(observed["passed"])
            and not needed.intersection(observed["failed"] + observed["ignored"]))


def plan_material_digest(plan):
    """Use the original on-disk material format for selection and replay."""
    return hashlib.sha256(_canonical_bytes({
        "base": plan["base_commit"],
        "last_full": plan["last_full_candidate"],
        "policy_id": plan["policy_id"],
        "cargo_graph": plan["cargo_graph"],
        "rules_sha256": plan["rules_sha256"],
        "union_paths": plan["changed_paths"],
        "delta_paths": plan["delta_since_full"],
        "risk": plan["risk"],
        "phase": plan["phase"],
        "material_state": plan["material_state"],
        "toolchain": plan["toolchain"],
        "flags": plan["flags"],
    })).hexdigest()


def evaluate_plan(
    *,
    task_id: str,
    repository: str,
    policy_id: str,
    base_commit: str,
    last_full_candidate: str | None,
    risk: str,
    phase: str,
    changed_paths: list[str],
    delta_since_full: list[str] | None,
    rules_data: dict,
    rust_ids: set[str],
    cases_map: dict,
    metadata: dict | None = None,
    baseline_metadata: dict | None = None,
    material_state: dict[str, dict] | None = None,
    toolchain: str = "unspecified",
    flags: dict | None = None,
    interim_corrections_used: int = 0,
    unexplained_failure: bool = False,
    all_safety_invariants_verified: bool = False,
    verified_layout: bool = False,
    finding_ids: tuple = (),
    policy_modified: bool = False,
    baseline_modified: bool = False,
    has_ambiguous_or_missing_metadata: bool = False,
    predicted_targeted_s: float | None = None,
    targeted_samples: int = 0,
    predicted_full_s: float | None = None,
    full_samples: int = 0,
    spare_full_available: bool = True,
    mandatory_full_capacity_available: bool = True,
    requested_level: str | None = None,
    shadow_mode: bool = True,
) -> dict:
    """Produce a deterministic versioned selection plan (shadow mode in T3)."""
    if risk not in ("LOW", "MEDIUM", "HIGH"):
        raise ValueError("invalid risk level")
    if requested_level is not None and requested_level not in LEVEL_ORDER:
        raise ValueError("invalid requested level")

    union_paths = sorted({_validate_rel_path(p) for p in changed_paths})
    delta_paths = sorted({_validate_rel_path(p) for p in (delta_since_full if delta_since_full is not None else union_paths)})
    reason_codes: list[str] = []
    matched_rules: list[str] = []
    groups: set[str] = {"common_guards"}
    explicit_edges: set[str] = set()
    minimum = "QUICK"

    def raise_min(level: str, code: str) -> None:
        nonlocal minimum
        if LEVEL_ORDER[level] > LEVEL_ORDER[minimum]:
            minimum = level
        if code not in reason_codes:
            reason_codes.append(code)

    if not union_paths:
        raise_min("FULL", "empty_change_set")
    if policy_modified:
        raise_min("FULL", "policy_modified")
    if baseline_modified:
        raise_min("FULL", "baseline_modified")
    try:
        graph = _combine_graphs(metadata, baseline_metadata, union_paths + delta_paths)
    except (ValueError, KeyError, TypeError, AttributeError):
        graph = None
        has_ambiguous_or_missing_metadata = True
    if has_ambiguous_or_missing_metadata:
        raise_min("FULL", "missing_or_ambiguous_metadata")
    if unexplained_failure:
        raise_min("FULL", "unexplained_prior_failure")
    if phase in ("first", "final", "publication", "ci", "packaging"):
        raise_min("FULL", f"mandatory_phase_{phase}")

    def match_path_set(paths: list[str]) -> tuple[str, bool]:
        highest = "QUICK"
        any_protected = False
        for rel in paths:
            hit = False
            for rule in rules_data["rules"]:
                if any(_matches_pattern(rel, pat) for pat in rule["patterns"]):
                    hit = True
                    if rule["name"] not in matched_rules:
                        matched_rules.append(rule["name"])
                    groups.update(rule["groups"])
                    explicit_edges.update(rule.get("explicit_edges", []))
                    rmin = rule["minimum"]
                    if LEVEL_ORDER[rmin] > LEVEL_ORDER[highest]:
                        highest = rmin
                    if rmin == "FULL":
                        any_protected = True
                    break
            if not hit:
                highest = "FULL"
                any_protected = True
                if "unknown_path_fallback" not in reason_codes:
                    reason_codes.append("unknown_path_fallback")
        return highest, any_protected

    cumulative_min, _ = match_path_set(union_paths)
    delta_min, delta_protected = match_path_set(delta_paths)

    domains = {r["domain"] for r in rules_data["rules"] if r["name"] in matched_rules}
    specialists = set()
    # The candidate map cannot assign its own edit a weaker gate or suppress its reviewers.
    # A reversion can appear only in the delta from the last trusted FULL.
    if IMPACT_FILE in union_paths or IMPACT_FILE in delta_paths:
        raise_min("FULL", "impact_map_modified")
        delta_protected = True
        domains.add("governance")
        specialists.update(("impact_analysis", "security", "contract_review"))
    for domain, roles in {
        "database": ("database", "filesystem", "sync_engine"),
        "governance": ("build_release",),
        "contracts": ("build_release",),
        "sync_security": ("filesystem", "sync_engine"),
        "gui_protected": ("gui", "sync_engine"),
        "gui_layout": ("gui",),
        "localization": ("gui",),
        "assets": ("gui", "build_release"),
    }.items():
        if domain in domains:
            specialists.update(roles)
    # Provider responsibility overlaps the existing storage and sync rules.
    provider = {"crates/application/src/" + p for p in (
        "ports/auth.rs", "ports/drive.rs", "tokens.rs", "use_cases/add_account.rs", "use_cases/browse_drive.rs")}
    if any(p.startswith("crates/adapter-google/") or p in provider for p in union_paths + delta_paths):
        specialists.update(("google_drive_api", "sync_engine", "security", "impact_analysis", "contract_review"))
        raise_min("FULL", "google_drive_provider")
    if "unknown_path_fallback" in reason_codes or risk == "HIGH" or cumulative_min == "FULL":
        specialists.update(("impact_analysis", "security", "contract_review"))
    if any(p.startswith("crates/gui/") for p in delta_paths) and not verified_layout:
        raise_min("FULL", "unproved_gui_behavior")
        delta_protected = True
        specialists.update(("impact_analysis", "security", "contract_review"))
    if risk == "HIGH":
        # High starts and ends with FULL; at most 2 eligible interim TARGETED corrections.
        eligible_interim = (
            phase == "interim_correction"
            and last_full_candidate is not None
            and bool(finding_ids) and verified_layout
            and not delta_protected
            and not unexplained_failure
            and all_safety_invariants_verified
            and interim_corrections_used < HIGH_MAX_INTERIM_CORRECTIONS
            and not policy_modified
            and not baseline_modified
            and not has_ambiguous_or_missing_metadata
            and delta_min in ("QUICK", "TARGETED")
        )
        if eligible_interim:
            raise_min("TARGETED", "high_eligible_interim_correction")
            groups.update({"data_safety", "rust_targeted"})
        else:
            if phase == "interim_correction":
                if last_full_candidate is None:
                    raise_min("FULL", "high_missing_full_baseline")
                elif delta_protected:
                    raise_min("FULL", "high_new_protected_delta")
                elif interim_corrections_used >= HIGH_MAX_INTERIM_CORRECTIONS:
                    raise_min("FULL", "high_interim_limit_reached")
                elif not all_safety_invariants_verified:
                    raise_min("FULL", "high_missing_safety_proof")
                else:
                    raise_min("FULL", "high_requires_full")
            else:
                raise_min("FULL", "high_requires_full")
    else:
        raise_min(cumulative_min, f"rule_minimum_{cumulative_min.lower()}")
        if LEVEL_ORDER[delta_min] > LEVEL_ORDER[minimum]:
            raise_min(delta_min, f"delta_minimum_{delta_min.lower()}")

    # Caller cannot request a weaker level than minimum; higher explicit level wins.
    if requested_level is not None:
        if LEVEL_ORDER[requested_level] < LEVEL_ORDER[minimum]:
            raise ValueError(f"cannot lower minimum level {minimum} to {requested_level}")
        if LEVEL_ORDER[requested_level] > LEVEL_ORDER[minimum]:
            raise_min(requested_level, f"caller_requested_{requested_level.lower()}")

    chosen, econ = evaluate_economic_promotion(
        minimum,
        predicted_targeted_s=predicted_targeted_s,
        targeted_samples=targeted_samples,
        predicted_full_s=predicted_full_s,
        full_samples=full_samples,
        spare_full_available=spare_full_available,
    )
    if econ["promoted"]:
        reason_codes.append("economic_promotion_" + econ["reason"])

    # Resolve target/test IDs cleanly without substring collisions.
    expected_ids: set[str] = set()
    if chosen == "FULL":
        expected_ids.update(rust_ids)
        for row in cases_map.values():
            for tid in row["tests"]:
                if "/" not in tid:
                    expected_ids.add(tid)
    else:
        impacted_targets = {t for _, t in graph["targets"]} if graph else set()
        for tid in rust_ids:
            if tid.split("/", 1)[0] in impacted_targets:
                expected_ids.add(tid)
        for edge in explicit_edges:
            if "/" in edge and edge in rust_ids:
                expected_ids.add(edge)
            elif edge in {t.split("/", 1)[0] for t in rust_ids}:
                expected_ids.update(t for t in rust_ids if t.split("/", 1)[0] == edge)
            elif "." in edge:
                expected_ids.add(edge)
        if "data_safety" in groups:
            for inv in rules_data["data_safety_invariants"]:
                expected_ids.update(inv["tests"])

    if chosen != "FULL":
        expected_ids.update(("inputs.package", "inputs.docs"))
        if "gui_smoke" in groups:
            expected_ids.update(("locale_tests.reject_volatile", "locale_tests.startup"))
    blocked = chosen == "FULL" and not mandatory_full_capacity_available
    if blocked:
        reason_codes.append("blocked_no_full_capacity")

    norm_policy = normalize_policy_id(policy_id)
    all_ids = rust_ids | {t for row in cases_map.values() for t in row["tests"] if "/" not in t}
    omitted_count = len(all_ids - expected_ids) if chosen != "FULL" else 0
    deterministic = {
        "schema": 1,
        "mode": "shadow" if shadow_mode else "enforced",
        "authority": "observation_only" if shadow_mode else "selector",
        "task_id": task_id,
        "repository": repository,
        "policy_id": norm_policy,
        "base_commit": base_commit,
        "last_full_candidate": last_full_candidate,
        "risk": risk,
        "phase": phase,
        "changed_paths": union_paths,
        "delta_since_full": delta_paths,
        "material_state": material_state or {},
        "toolchain": toolchain,
        "flags": flags or {},
        "cargo_graph": graph,
        "rules_sha256": hashlib.sha256(_canonical_bytes(rules_data)).hexdigest(),
        "domains": sorted(domains),
        "specialists": sorted(specialists),
        "finding_ids": sorted(finding_ids),
        "layout_verified": verified_layout,
        "safety_verified": all_safety_invariants_verified,
        "matched_rules": sorted(matched_rules),
        "reason_codes": sorted(set(reason_codes)),
        "minimum_level": minimum,
        "chosen_level": chosen,
        "blocked": blocked,
        "economic": econ,
        "command_families": sorted(groups if chosen != "FULL" else (groups | {"full_suite"})),
        "partial_commands": list(GUI_COMMANDS) if chosen == "TARGETED" and "gui_smoke" in groups else [],
        "expected_ids_count": len(expected_ids),
        "expected_ids": sorted(expected_ids),
        "omitted_count": omitted_count,
    }
    deterministic["material_digest"] = plan_material_digest(deterministic)
    plan_id = hashlib.sha256(_canonical_bytes(deterministic)).hexdigest()
    return {
        **deterministic,
        "plan_id": plan_id,
        "volatile": {"generated_at_utc": time.strftime("%Y-%m-%dT%H:%M:%SZ", time.gmtime())},
    }


def repair_scope(failed, *, gui, high):
    """Fixed command templates and exact libtest names. Never interpret plan text as a command."""
    if not failed or type(gui) is not bool or type(high) is not bool:
        raise ValueError("unattributed failure")
    rules = load_impact_rules(Path.cwd())
    inventory = set(Path(evidence.RUST).read_text().splitlines())
    python = {"inputs.docs", "inputs.package", "locale_tests.startup", "locale_tests.reject_volatile"}
    guards = {"inputs.docs", "inputs.package"}
    if not gui and set(failed) & (python - guards):
        raise ValueError("locale probe requires the complete build sequence")
    tests = set(failed) | guards
    if high:
        for invariant in rules["data_safety_invariants"]:
            tests.update(invariant["tests"])
    commands = []
    if gui:
        tests.update(python)
        tests.update(t for t in inventory if t.startswith("revolution_drive_gui/"))
        commands.extend(GUI_COMMANDS)
    by_target = {}
    for test in sorted(tests - python):
        if test not in inventory or test == evidence.BUS or not re.fullmatch(r"\w+/[\w:]+", test):
            raise ValueError("unmapped failure")
        target, case = test.split("/", 1)
        if gui and target == "revolution_drive_gui":
            continue
        if target == "file_operations":
            package, flag = "revolution-drive-composition", "--test file_operations"
        elif target in {"revolution_drive_adapter_google", "revolution_drive_adapter_sqlite",
                        "revolution_drive_application", "revolution_drive_adapter_keyring",
                        "revolution_drive_adapter_localfs", "revolution_drive_gui", "revolution_drive_domain",
                        "revolution_drive_adapter_config", "revolution_drive_adapter_cache",
                        "revolution_drive_composition", "revolution_drive_i18n"}:
            package, flag = target.replace("_", "-"), "--lib"
        else:
            raise ValueError("unsupported target")
        by_target.setdefault((package, flag), []).append(case)
    for (package, flag), cases in sorted(by_target.items()):
        commands.append(f"cargo test -p {package} {flag} --locked --offline --no-fail-fast -- --exact " + " ".join(cases))
    return sorted(tests), commands


def repair_plan(base, failures, *, high, origin):
    """Extend an independently selected, complete affected scope with all remaining failures."""
    if (base["blocked"] or base["chosen_level"] not in ("QUICK", "TARGETED") or not base["cargo_graph"]
            or not failures or not isinstance(origin, dict)):
        raise ValueError("unknown impact")
    gui = base["chosen_level"] == "TARGETED"
    if gui and (not base["layout_verified"] or base["partial_commands"] != list(GUI_COMMANDS)):
        raise ValueError("unsupported GUI scope")
    ids, commands = repair_scope(failures, gui=gui, high=high)
    if not set(base["expected_ids"]) <= set(ids):
        raise ValueError("omitted affected checks")
    info = dict(failed=sorted(set(failures)), high=high, gui=gui)
    families = set(base["command_families"]) | {"rust_targeted"}
    if high:
        families.add("data_safety")
    result = dict(base, repair=info, origin=origin, chosen_level="TARGETED", minimum_level="TARGETED",
                  repair_risk="HIGH" if high else base["risk"],
                  command_families=sorted(families), partial_commands=commands, expected_ids=ids,
                  expected_ids_count=len(ids), omitted_count=base["omitted_count"] + len(base["expected_ids"]) - len(ids),
                  reason_codes=sorted(set(base["reason_codes"]) | {"failed_and_affected"}))
    if origin.get("edit"):
        result.update(mode="enforced", authority="selector")
    result.pop("volatile", None)
    result.pop("plan_id")
    result["plan_id"] = hashlib.sha256(_canonical_bytes(result)).hexdigest()
    return result


def make_partial_receipt(
    plan: dict,
    *,
    passed: list[str],
    failed: list[str],
    skipped: list[str],
    verdict: str,
    elapsed_seconds: float | None = None,
) -> dict:
    """Create a distinct partial receipt rejected by FULL, approval, publication, CI, and packaging."""
    if plan["chosen_level"] == "FULL":
        raise ValueError("use FULL regression report, not partial receipt, for FULL plans")
    if verdict not in ("PASS", "FAIL", "BLOCKED"):
        raise ValueError("invalid partial verdict")
    if not passed and not failed:
        verdict = "BLOCKED"
    out = {
        "schema": 1,
        "receipt_type": "partial_plan",
        "plan_id": plan["plan_id"],
        "material_digest": plan["material_digest"],
        "level": plan["chosen_level"],
        "verdict": verdict,
        "full_regression": "NOT_RUN",
        "readiness": "NOT_EVALUATED",
        "passed": list(passed),
        "failed": list(failed),
        "skipped": list(skipped),
        "omitted_count": plan["omitted_count"],
        "eligible_for_full_approval": False,
        "eligible_for_publication": False,
        "eligible_for_ci_gate": False,
        "eligible_for_packaging": False,
    }
    if elapsed_seconds is not None:
        out["elapsed_seconds"] = round(float(elapsed_seconds), 3)
    return out


def verify_partial_receipt(receipt: dict, plan: dict) -> dict:
    """Verify a partial receipt against its plan and reject duplicates, conflicts, extras, or FULL use."""
    problems: list[str] = []
    if (receipt.get("schema") != 1 or receipt.get("level") != plan.get("chosen_level")
            or receipt.get("omitted_count") != plan.get("omitted_count")):
        problems.append("partial schema or level mismatch")
    if plan.get("repair"):
        try:
            expected, commands = repair_scope(**plan["repair"])
            completed = list(receipt.get("commands", []))
            errors = list(receipt.get("errors", []))
            if (plan["expected_ids"] != expected or plan["partial_commands"] != commands
                    or sorted(completed + errors) != sorted(commands)
                    or receipt.get("skipped") or receipt.get("ignored") or receipt.get("blocked")
                    or sorted(receipt["passed"] + receipt["failed"]) != expected
                    or any(not cmd.startswith("cargo test ") for cmd in errors)):
                problems.append("incomplete repair evidence")
        except (ValueError, KeyError, TypeError, OSError):
            problems.append("invalid repair evidence")
    if "source" not in receipt:
        problems.append("missing execution context")
    if "source" in receipt:
        source = receipt["source"]
        meta = receipt.get("metadata", {})
        if (source.get("sha") != plan["base_commit"] or source.get("head") != plan["base_commit"]
                or not re.fullmatch("[a-f0-9]{64}", source.get("digest", ""))
                or not receipt.get("elapsed_seconds", 0) > 0 or not receipt.get("completed_utc")
                or meta.get("workload_kind") != plan["chosen_level"] or meta.get("toolchain") != plan["toolchain"]
                or meta.get("policy_id") != plan["policy_id"] or meta.get("engine") != "classic"):
            problems.append("partial context mismatch")
        if plan.get("origin", {}).get("edit") and source.get("digest") != plan["origin"]["candidate"]["candidate_digest"]:
            problems.append("correction receipt input mismatch")
        if receipt["verdict"] == "PASS" and (receipt.get("commands") != plan["partial_commands"]
                or any(receipt.get(k) != [] for k in ("errors", "blocked", "ignored"))):
            problems.append("incomplete or inconsistent commands")
    if receipt.get("receipt_type") != "partial_plan":
        problems.append("wrong receipt_type")
    if receipt.get("verdict") not in ("PASS", "FAIL", "BLOCKED"):
        problems.append("invalid verdict")
    if plan.get("chosen_level") == "FULL":
        problems.append("partial receipt cannot satisfy a FULL plan")
    if receipt.get("plan_id") != plan.get("plan_id"):
        problems.append("plan_id mismatch")
    det_keys = {k: v for k, v in plan.items() if k not in ("plan_id", "volatile")}
    if det_keys and hashlib.sha256(_canonical_bytes(det_keys)).hexdigest() != plan.get("plan_id"):
        problems.append("plan_id hash mismatch")
    if receipt.get("material_digest") != plan.get("material_digest"):
        problems.append("material_digest mismatch")
    if receipt.get("full_regression") != "NOT_RUN" or receipt.get("readiness") != "NOT_EVALUATED":
        problems.append("partial receipt must not claim full regression or readiness")
    if any(receipt.get(k) is not False for k in (
        "eligible_for_full_approval", "eligible_for_publication", "eligible_for_ci_gate", "eligible_for_packaging"
    )):
        problems.append("partial receipt attempted to grant full eligibility")

    raw_passed = list(receipt.get("passed") or [])
    raw_failed = list(receipt.get("failed") or [])
    raw_skipped = list(receipt.get("skipped") or [])
    for label, raw_list in (("passed", raw_passed), ("failed", raw_failed), ("skipped", raw_skipped)):
        if len(raw_list) != len(set(raw_list)):
            problems.append(f"duplicate entries in {label}")
    passed = set(raw_passed)
    failed = set(raw_failed)
    skipped = set(raw_skipped)
    if passed & failed:
        problems.append("conflicting passed and failed checks")
    if passed & skipped:
        problems.append("conflicting passed and skipped checks")
    if failed & skipped:
        problems.append("conflicting failed and skipped checks")
    expected = set(plan.get("expected_ids") or [])
    extra = sorted((passed | failed | skipped) - expected)
    if extra:
        problems.append("unexpected extra check IDs: " + ", ".join(extra[:5]))
    if not passed and not failed:
        problems.append("empty partial execution")
    if failed and receipt.get("verdict") == "PASS":
        problems.append("failed checks marked PASS")
    if not failed and not receipt.get("errors") and receipt.get("verdict") == "FAIL":
        problems.append("FAIL verdict without failed checks")
    if skipped and receipt.get("verdict") == "PASS":
        problems.append("skipped expected checks marked PASS")
    missing = sorted(expected - passed - failed)
    if missing and receipt.get("verdict") == "PASS":
        problems.append("missing expected partial checks")
    return {"ok": not problems, "problems": problems}


def _unobserved(names, passed, failed):
    return sorted(set(names) - set(passed) - set(failed))


def execute_plan(
    plan: dict,
    *,
    repo: Path | None = None,
    allow_isolated_fixture: bool = False,
    repair_scope_requested: bool = False,
    receipt_path: Path | None = None,
) -> dict:
    """Execute reviewed partial checks in an isolated snapshot.

    Never execute shell strings from a plan. Only the coordinator cycle may settle a correction.
    """
    if plan.get("chosen_level") == "FULL":
        return {
            "ok": True,
            "mode": plan.get("mode", "shadow"),
            "chosen_level": "FULL",
            "action": "run_canonical_full",
            "command": "bash scripts/test-regression.sh",
            "executed": False,
        }
    if repair_scope_requested:
        if allow_isolated_fixture or not plan.get("origin", {}).get("edit") or not plan.get("repair"):
            raise ValueError("unbound repair execution")
    elif not allow_isolated_fixture:
        return {
            "ok": True,
            "mode": plan.get("mode", "shadow"),
            "chosen_level": plan.get("chosen_level"),
            "action": "run_canonical_full",
            "command": "bash scripts/test-regression.sh",
            "executed": False,
        }
    # Verify plan hash integrity first.
    det_keys = {k: v for k, v in plan.items() if k not in ("plan_id", "volatile")}
    if hashlib.sha256(_canonical_bytes(det_keys)).hexdigest() != plan.get("plan_id"):
        raise ValueError("plan_id hash mismatch before execution")
    # Validate command families are strictly allowlisted.
    families = set(plan.get("command_families") or [])
    if not families <= ALLOWED_COMMAND_FAMILIES:
        raise ValueError("unapproved command family in plan")
    import review_state as rs
    import regression
    if not repo or repo.absolute() != Path.cwd() or not receipt_path or receipt_path.absolute().is_relative_to(Path.cwd()):
        raise ValueError("execute from the isolated fixture with an external receipt")
    repo = Path.cwd()
    level = plan["chosen_level"]
    gui = level == "TARGETED"
    names = {"inputs.docs", "inputs.package"}
    if gui:
        names.update({"locale_tests.startup", "locale_tests.reject_volatile"})
        names.update(t for t in (repo / evidence.RUST).read_text().splitlines() if t.startswith("revolution_drive_gui/"))
    repair = plan.get("repair")
    commands_expected = list(GUI_COMMANDS) if gui else []
    if repair is not None:
        if not gui:
            raise ValueError("repairs require TARGETED")
        names, commands_expected = repair_scope(**repair)
    if (level not in ("QUICK", "TARGETED") or plan["blocked"] or plan["schema"] != 1
            or sorted(names) != plan["expected_ids"] or plan["expected_ids_count"] != len(names)
            or plan["partial_commands"] != commands_expected):
        raise ValueError("ineligible partial execution scope")
    # Recreate an ordinary fixture plan from the trusted entry point, without overrides.
    def validate():
        info = rs.inspect_repo(str(repo))
        rs.require(info["head"] == plan["base_commit"] and plan["risk"] in ("LOW", "MEDIUM")
                   and plan["phase"] == "edit" and plan["policy_id"] == rs.sha256_bytes((repo / "AGENTS.md").read_bytes()),
                   "untrusted fixture base")
        rs.git_bytes(repo, "diff", "--check", "HEAD")
        cmd = [sys.executable, "-IB", str(Path(__file__).resolve()), "plan", "--repo", str(repo),
               "--task", plan["task_id"], "--risk", plan["risk"], "--policy-id", plan["policy_id"]]
        recomputed = strict_json_loads(sp.check_output(cmd, timeout=120))
        if repair is not None:
            if repair_scope_requested:
                frozen = plan["origin"]["candidate"]
                rs.require(frozen["candidate_id"] == plan["origin"]["edit"]
                           and frozen["candidate_digest"] == rs.verify_index_matches_worktree(
                               repo, Path(info["git_dir"]), info["object_format"])
                           and rs.current_index_tree_matches(repo, frozen["tree_oid"], info["object_format"]),
                           "repair candidate drift")
            recomputed = repair_plan(recomputed, repair["failed"], high=repair["high"], origin=plan["origin"])
        rs.require(recomputed["plan_id"] == plan["plan_id"], "stale or artificial plan")
        return rs.verify_index_matches_worktree(repo, Path(info["git_dir"]), info["object_format"])

    digest = validate()
    t0 = time.monotonic()
    with tempfile.TemporaryDirectory(prefix="rd-partial-", dir="/tmp") as work:
        source, actual = regression.run(Path(work), partial=level, repair=repair)
    elapsed_s = time.monotonic() - t0
    rs.require(validate() == digest == source["digest"], "input changed during partial execution")
    passed = actual["passed"]
    failed = actual["failed"]
    skipped = _unobserved(names, passed, failed)
    commands = actual["commands"]
    errors = actual["errors"]
    verdict = "FAIL" if failed or errors else ("BLOCKED" if skipped or actual["blocked"] or actual["ignored"] else "PASS")
    receipt = make_partial_receipt(plan, passed=passed, failed=failed, skipped=skipped, verdict=verdict,
                                   elapsed_seconds=elapsed_s)
    receipt.update(source=source, metadata=dict(regression._LAST_RUN_META), commands=commands,
                   errors=errors, blocked=actual["blocked"], ignored=actual["ignored"],
                   completed_utc=time.strftime("%Y-%m-%dT%H:%M:%SZ", time.gmtime()))
    check = verify_partial_receipt(receipt, plan)
    receipt_sha = None
    if receipt_path is not None:
        receipt_sha = _write_receipt_exclusive(receipt_path, receipt)
        if check["ok"] and verdict == "PASS" and level == "TARGETED" and not repair:
            regression.record_timing(elapsed_s, "NOT_EVALUATED", digest)
    return {
        "ok": verdict == "PASS" and check["ok"],
        "executed": True,
        "level": plan["chosen_level"],
        "verdict": verdict,
        "elapsed_seconds": round(elapsed_s, 3),
        "receipt": receipt,
        "receipt_sha256": receipt_sha,
        "verify": check,
    }


def _check_rejected_by_evidence(partial: dict) -> bool:
    """Confirm scripts/evidence.py unconditionally rejects partial receipts."""
    raw = json.dumps(partial)
    dummy_source = {"sha": "a" * 64, "head": "a" * 64, "digest": "b" * 64, "seed": 673103}
    try:
        evidence.verify(raw, dummy_source, ({}, set()), 0)
    except (ValueError, KeyError, TypeError):
        return True
    return False


def _weakened_map(rules):
    """Make the first matching rule route the map itself to QUICK."""
    prose = next(r for r in rules["rules"] if r["name"] == "non_normative_prose")
    first = dict(prose, patterns=[IMPACT_FILE, *prose["patterns"]])
    return dict(rules, rules=[first, *(r for r in rules["rules"] if r is not prose)])


def _map_cli_test(repo, cli, env, policy, *, valid_metadata):
    """Use the actual Git paths and planner without supplying a policy-change flag."""
    path = repo / IMPACT_FILE
    original = path.read_bytes()
    path.write_bytes(_canonical_bytes(_weakened_map(strict_json_loads(original))))
    sp.check_call(["git", "add", "--", IMPACT_FILE], cwd=repo, env=_clean_env())

    def plan(*extra):
        data = sp.check_output([*cli, "--risk", "MEDIUM", *extra], cwd=repo, env=env,
                               stderr=sp.PIPE, timeout=30)
        return strict_json_loads(data)

    result = plan()
    assert result["changed_paths"] == result["delta_since_full"] == [IMPACT_FILE]
    assert result["matched_rules"] == ["non_normative_prose"] and "impact_map_modified" in result["reason_codes"]
    assert result["minimum_level"] == result["chosen_level"] == "FULL" and not result["blocked"]
    assert result["omitted_count"] == 0 and "full_suite" in result["command_families"]
    assert {"build_release", "security", "impact_analysis", "contract_review"} <= set(result["specialists"])
    if valid_metadata:
        import review_state as rs
        import task_ops as ops
        assert len(result["cargo_graph"]["features"]) == len(FEATURE_SETS)
        assert not {"missing_or_ambiguous_metadata", "policy_modified"} & set(result["reason_codes"])
        with tempfile.TemporaryDirectory() as state:
            rs.cmd_init(rs.build_parser().parse_args([
                "init", "--state-root", state, "--repo", str(repo), "--task", "fixture",
                "--repository", "local/synthetic", "--client", "codex", "--writer", "owner",
                "--risk", "MEDIUM", "--risk-reason", "synthetic input", "--scope", "selection",
                "--policy-id", policy]))
            info = rs.inspect_repo(str(repo))
            doc = ops.new_ledger(binding=True, task_id="fixture", size="SMALL", risk="MEDIUM", client="codex",
                                 writer_id="owner", base_commit=info["head"], base_tree=info["head_tree"])
            for i in range(3):
                ops.reserve_validation(doc, reservation_id=f"held-{i}", event_id=f"reserve-{i}",
                                       level="FULL", active_seconds=1, test_seconds=1,
                                       expected_generation=doc["generation"])
            td = Path(state) / "revolution-drive-dev/tasks/fixture"
            ops.save_ledger(td, doc, repo_root=repo)
            blocked = plan("--task-dir", str(td))
            assert blocked["chosen_level"] == "FULL" and blocked["blocked"]
            assert {"impact_map_modified", "blocked_no_full_capacity"} <= set(blocked["reason_codes"])
            assert ops.load_ledger(td) == doc
    else:
        assert result["cargo_graph"] is None and "missing_or_ambiguous_metadata" in result["reason_codes"]
    path.write_bytes(original)
    sp.check_call(["git", "add", "--", IMPACT_FILE], cwd=repo, env=_clean_env())


def _metadata_cli_test():
    """Exercise CLI collection and locked offline Cargo on both sides of a README edit."""
    with tempfile.TemporaryDirectory() as tmp:
        repo = Path(tmp)
        env = _clean_env()

        def run(*cmd):
            return sp.check_output(cmd, cwd=repo, env=env, stderr=sp.PIPE, timeout=30)

        run("git", "init", "-q", "-b", "fixture")
        for path in map(Path, (IMPACT_FILE, evidence.RUST, evidence.CASES, "AGENTS.md")):
            (repo / path).parent.mkdir(parents=True, exist_ok=True)
            (repo / path).write_bytes(path.read_bytes())
        (repo / "Cargo.toml").write_text('[workspace]\nmembers = ["crates/*"]\nresolver = "2"\n')
        for pair in (_FIXTURES, _LEGACY):
            name, feature = pair.split("/")
            root = repo / "crates" / name
            (root / "src").mkdir(parents=True)
            (root / "src/lib.rs").touch()
            (root / "Cargo.toml").write_text(
                f'[package]\nname = "{name}"\nversion = "1.0.0"\nedition = "2021"\n[features]\n{feature} = []\n')
        run("cargo", "generate-lockfile", "--offline")
        policy = hashlib.sha256((repo / "AGENTS.md").read_bytes()).hexdigest()
        cli = [sys.executable, "-IB", str(Path(__file__).resolve()), "plan", "--repo", str(repo),
               "--task", "fixture", "--policy-id", policy]
        for risk in ("LOW", "MEDIUM"):
            if risk == "MEDIUM":
                (repo / "Cargo.lock").write_text("invalid-lockfile\n")
            (repo / "README.md").write_text("base\n")
            run("git", "add", ".")
            run("git", "-c", "user.name=Test", "-c", "user.email=t@example.invalid",
                "commit", "--no-gpg-sign", "-qm", "synthetic input")
            (repo / "README.md").write_text("new text\n")
            clean = {k: v for k, v in env.items() if not k.startswith("GIT_")}
            plan = strict_json_loads(sp.check_output([*cli, "--risk", risk], cwd=repo, env=clean,
                                                     stderr=sp.PIPE, timeout=30))
            assert not plan["blocked"]
            if risk == "LOW":
                assert plan["chosen_level"] == "QUICK" and len(plan["cargo_graph"]["features"]) == len(FEATURE_SETS)
            else:
                assert plan["chosen_level"] == "FULL" and plan["cargo_graph"] is None
                assert "missing_or_ambiguous_metadata" in plan["reason_codes"]
            (repo / "README.md").write_text("base\n")
            _map_cli_test(repo, cli, clean, policy, valid_metadata=risk == "LOW")


def self_test() -> None:
    """Deterministic checks covering T3.3 acceptance criteria S01-S13."""
    root = Path(".")
    rules_data = load_impact_rules(root)
    gap = inventory_gap_summary(root)
    assert gap["rust_total"] >= 740
    assert gap["rust_total"] == gap["rust_unmapped_by_cases"] + gap["rust_mapped_by_cases"]
    rust_ids = set((root / evidence.RUST).read_text(encoding="utf-8").splitlines())
    cases_map = strict_json_loads((root / evidence.CASES).read_bytes())

    minimal_meta = {
        "workspace_root": "/repo",
        "workspace_members": ["p-gui"],
        "packages": [
            {"id": "p-gui", "name": "revolution-drive-gui", "manifest_path": "/repo/crates/gui/Cargo.toml",
             "targets": [{"kind": ["bin"], "name": "revolution-drive-gui"}]},
        ],
        "resolve": {"nodes": [{"id": "p-gui", "deps": []}]},
    }

    minimal_meta["workspace_members"].append("sqlite")
    minimal_meta["packages"].append(dict(id="sqlite", name="sqlite", manifest_path="/repo/crates/adapter-sqlite/Cargo.toml",
                                         targets=[dict(kind=["lib"], name="revolution_drive_adapter_sqlite")]))
    minimal_meta["resolve"]["nodes"].append(dict(id="sqlite", deps=[]))
    for node in minimal_meta["resolve"]["nodes"]:
        node["dependencies"] = []
    sample = {",".join(features) or "default": _projection(minimal_meta) for features in FEATURE_SETS}

    def plan_for(paths, **kw):
        args = dict(
            task_id="rd-t3",
            repository="kasiol67/revolution-drive",
            policy_id="pol-1",
            base_commit="a" * 64,
            last_full_candidate="b" * 64,
            risk="MEDIUM",
            phase="interim_correction",
            changed_paths=paths,
            delta_since_full=paths,
            rules_data=rules_data,
            rust_ids=rust_ids,
            cases_map=cases_map,
            metadata=sample, baseline_metadata=sample, verified_layout=True,
            finding_ids=("finding",), all_safety_invariants_verified=True,
        )
        args.update(kw)
        return evaluate_plan(**args)

    # Actual selector outputs on the same inputs, before and after Cargo
    # metadata recovery. Never promote a partial plan through this comparison.
    import test_cycle
    args = dict(risk="HIGH", phase="edit", requested_level="FULL",
                flags={"purpose": "discretionary", "reservation": "resume"})
    present = plan_for(["scripts/test_cycle.py"], **args)
    missing = plan_for(["scripts/test_cycle.py"], metadata=None, **args)
    for selected in (present, missing):
        selected.pop("volatile")
    assert present["cargo_graph"] and missing["cargo_graph"] is None
    assert present["material_digest"] != missing["material_digest"]
    assert test_cycle._same_reserved_full(missing, present)
    assert test_cycle._same_reserved_full(present, missing)

    # Case assignment can improve without shrinking the selected Rust binaries.
    for direct in ([], ["fixture/same"], ["fixture/same", "other/same"]):
        inventory = {"fixture/same", "other/same"}
        full = plan_for(["scripts/cases.json"], rust_ids=inventory, cases_map={"FS01": {"tests": direct}})
        assert full["chosen_level"] == "FULL" and set(full["expected_ids"]) == inventory

    # The union retains unrelated failures even when only documentation changed.
    extra = "file_operations/tr01_trash_then_restore"
    for test in ("locale_tests.reject_volatile", "locale_tests.startup"):
        try:
            repair_scope([test], gui=False, high=False)
        except ValueError:
            continue
        raise AssertionError("unbuilt executable admitted")
    ids, cmds = repair_scope(["inputs.docs", extra, extra], gui=False, high=False)
    assert ids == sorted({"inputs.docs", "inputs.package", extra}) and len(cmds) == 1
    assert _unobserved(ids, ["inputs.package", "inputs.docs"], [extra]) == []
    assert _unobserved(ids, ["inputs.package"], [extra]) == ["inputs.docs"]
    assert _unobserved(set(ids), ids, []) == []
    assert "--test file_operations" in cmds[0] and cmds[0].endswith("--exact tr01_trash_then_restore")
    ids, cmds = repair_scope([extra], gui=True, high=True)
    assert set(GUI_COMMANDS) <= set(cmds) and extra in ids and "locale_tests.startup" in ids
    for invariant in load_impact_rules()["data_safety_invariants"]:
        assert set(invariant["tests"]) <= set(ids)
    for unknown in ([], [evidence.BUS], ["missing/guess"], ["--all"], ["inputs.unknown"]):
        try:
            repair_scope(unknown, gui=False, high=False)
        except ValueError:
            continue
        raise AssertionError("unmapped correction executed")

    # S01: non-normative prose -> QUICK; i18n catalog -> FULL (placeholder/meaning protection)
    p_prose = plan_for(["README.md"], risk="LOW", phase="edit")
    assert p_prose["minimum_level"] == "QUICK" and p_prose["mode"] == "shadow"
    p_ftl = plan_for(["crates/i18n/locales/pl/main.ftl"], risk="MEDIUM", phase="edit")
    assert p_ftl["minimum_level"] == "FULL"

    # S02: cosmetic GUI layout helper -> TARGETED; behavioral/conflict/folders/preferences GUI files -> FULL
    p_layout = plan_for(["crates/gui/src/layout_helper.rs"], risk="MEDIUM", phase="edit")
    assert p_layout["minimum_level"] == "TARGETED" and "gui_smoke" in p_layout["command_families"]
    for gui_prot in ("crates/gui/src/conflict_dialog.rs", "crates/gui/src/folders_page.rs", "crates/gui/src/preferences.rs"):
        assert plan_for([gui_prot], risk="MEDIUM", phase="edit")["minimum_level"] == "FULL", gui_prot
        assert plan_for([gui_prot], risk="HIGH", phase="interim_correction")["minimum_level"] == "FULL", gui_prot

    # S09: real multi-account isolation, atomic persistence, and recovery consent invariants
    inv_by_id = {i["id"]: i for i in rules_data["data_safety_invariants"]}
    assert any("two_account" in t or "another_account" in t for t in inv_by_id["profile_isolation"]["tests"])
    assert any("consent" in t for t in inv_by_id["recovery_consent"]["tests"])
    assert any("interrupted_activation" in t for t in inv_by_id["atomic_persistence"]["tests"])

    # S05 content/mode binding: editing same README.md twice with different bytes MUST change material_digest & plan_id
    with tempfile.TemporaryDirectory() as tmp:
        repo_t = Path(tmp)
        env_t = _clean_env()
        sp.run(["git", "init", "-b", "main", str(repo_t)], env=env_t, check=True, capture_output=True)
        sp.run(["git", "-C", str(repo_t), "config", "user.email", "t@example.invalid"], env=env_t, check=True)
        sp.run(["git", "-C", str(repo_t), "config", "user.name", "Test"], env=env_t, check=True)
        (repo_t / "README.md").write_text("v1\n")
        sp.run(["git", "-C", str(repo_t), "add", "README.md"], env=env_t, check=True)
        sp.run(["git", "-C", str(repo_t), "commit", "-m", "base"], env=env_t, check=True, capture_output=True)
        (repo_t / "README.md").write_text("variant-one\n")
        ms1 = collect_material_state(repo_t, ["README.md"])
        p1 = plan_for(["README.md"], risk="LOW", phase="edit", material_state=ms1, toolchain="1.93.1")
        (repo_t / "README.md").write_text("variant-two\n")
        ms2 = collect_material_state(repo_t, ["README.md"])
        p2 = plan_for(["README.md"], risk="LOW", phase="edit", material_state=ms2, toolchain="1.93.1")
        assert p1["material_digest"] != p2["material_digest"]
        assert p1["plan_id"] != p2["plan_id"]
        head_t = sp.check_output(["git", "-C", str(repo_t), "rev-parse", "HEAD"], env=env_t, text=True).strip()
        assert _delta(repo_t, head_t, {"future"}) == ["README.md", "future"]
        import inputs
        import review_state as rs
        with rs._temp_cwd(repo_t):
            inputs.documentation_links()
            (repo_t / "README.md").write_text("[ordinary](broken.md)")
            try:
                inputs.documentation_links()
            except ValueError:
                pass
            else:
                raise AssertionError("ordinary broken link accepted")
        rec_path = repo_t / "rec.json"
        prose_receipt = make_partial_receipt(p2, passed=p2["expected_ids"], failed=[], skipped=[], verdict="PASS")
        _write_receipt_exclusive(rec_path, prose_receipt)
        assert _read_json_nofollow(rec_path) == prose_receipt
        assert set(sample) == {",".join(features) or "default" for features in FEATURE_SETS}
        assert (rec_path.stat().st_mode & 0o777) == 0o600 and not verify_partial_receipt(prose_receipt, p1)["ok"]
        assert not verify_partial_receipt(dict(prose_receipt, level="FULL"), p2)["ok"]

    # S12 negative checks: duplicate IDs, passed+skipped overlap, extra IDs, inconsistent verdict rejected
    sample_id = p_layout["expected_ids"][0]
    for bad_rc in (
        make_partial_receipt(p_layout, passed=p_layout["expected_ids"] + [sample_id], failed=[], skipped=[], verdict="PASS"),
        make_partial_receipt(p_layout, passed=p_layout["expected_ids"], failed=[], skipped=[sample_id], verdict="PASS"),
        make_partial_receipt(p_layout, passed=p_layout["expected_ids"] + ["extra/not_planned"], failed=[], skipped=[], verdict="PASS"),
        make_partial_receipt(p_layout, passed=p_layout["expected_ids"], failed=[], skipped=[], verdict="FAIL"),
    ):
        assert not verify_partial_receipt(bad_rc, p_layout)["ok"], bad_rc

    # Explicit FULL wins over QUICK
    assert plan_for(["README.md"], risk="LOW", phase="edit", requested_level="FULL")["chosen_level"] == "FULL"

    # S03: protected paths force FULL
    for protected in (
        "crates/adapter-sqlite/src/schema.rs",
        "crates/adapter-sqlite/src/storage.rs",
        "crates/application/src/use_cases/trash.rs",
        "crates/application/src/use_cases/sync/plan.rs",
        "crates/adapter-google/src/auth.rs",
        "crates/adapter-keyring/src/lib.rs",
        "scripts/review_state.py",
        "scripts/test_plan.py",
        "AGENTS.md",
    ):
        assert plan_for([protected], risk="HIGH", phase="edit")["minimum_level"] == "FULL", protected
        selected = plan_for([protected], risk="MEDIUM", phase="edit", verified_layout=False)
        assert selected["minimum_level"] == "FULL" and "security" in selected["specialists"], protected
    assert "database" in plan_for(["crates/adapter-sqlite/src/schema.rs"])["specialists"]
    for path in ("crates/adapter-google/src/auth.rs", "crates/adapter-google/src/drive.rs",
                 "crates/adapter-google/Cargo.toml", "crates/application/src/ports/auth.rs",
                 "crates/application/src/ports/drive.rs", "crates/application/src/tokens.rs",
                 "crates/application/src/use_cases/add_account.rs", "crates/application/src/use_cases/browse_drive.rs"):
        for union, delta in (([path], ["README.md"]), (["README.md"], [path])):
            selected = plan_for(union, delta_since_full=delta)
            assert selected["minimum_level"] == "FULL" and {"sync_engine", "security", "google_drive_api"} <= set(
                selected["specialists"]), (path, selected["specialists"])
    assert "database" in plan_for(["crates/application/src/ports/auth.rs"])["specialists"]
    assert "google_drive_api" not in plan_for(["crates/adapter-fuse/src/lib.rs"])["specialists"]
    old = b"    page.set_margin_end(18);\n"
    assert _margin_only(old, old.replace(b"18", b"16"))
    assert not _margin_only(old, old.replace(b"end", b"start"))
    assert not _margin_only(old, old.replace(b"18", b"call()"))
    assert plan_for(["crates/gui/src/notifications.rs"], verified_layout=False)["minimum_level"] == "FULL"
    assert plan_for(["crates/gui/src/notifications.rs"], risk="HIGH", finding_ids=())["minimum_level"] == "FULL"
    covered = {t for item in inv_by_id.values() for t in item["tests"]}
    assert _safety(dict(passed=sorted(covered), failed=[], ignored=[]), rules_data)
    for check in covered:
        assert not _safety(dict(passed=sorted(covered - {check}), failed=[], ignored=[]), rules_data)

    # S04: multi-hop reverse edges, build/dev deps, cycle safety
    fake_meta = {
        "workspace_members": ["p-a", "p-b", "p-c", "p-cyc"],
        "packages": [
            {"id": "p-a", "name": "a", "targets": [{"kind": ["lib"], "name": "a"}]},
            {"id": "p-b", "name": "b", "targets": [{"kind": ["lib"], "name": "b"}]},
            {"id": "p-c", "name": "c", "targets": [{"kind": ["test"], "name": "c_int"}]},
            {"id": "p-cyc", "name": "cyc", "targets": [{"kind": ["lib"], "name": "cyc"}]},
        ],
        "resolve": {
            "nodes": [
                {"id": "p-b", "deps": [{"pkg": "p-a"}]},
                {"id": "p-c", "deps": [{"pkg": "p-b"}]},
                {"id": "p-a", "deps": [{"pkg": "p-cyc"}]},
                {"id": "p-cyc", "deps": [{"pkg": "p-a"}]},
            ]
        },
    }
    rev, _ = build_reverse_dep_graph(fake_meta)
    assert transitive_reverse_dependents(rev, {"p-a"}) == {"p-a", "p-b", "p-c", "p-cyc"}

    # S05 & S06: path traversal rejected; unknown path/policy/baseline/missing metadata -> FULL
    try:
        plan_for(["../escape.rs"])
    except ValueError:
        pass
    else:
        raise AssertionError("accepted traversal path")
    assert plan_for(["unknown/new_file.xyz"])["minimum_level"] == "FULL"
    for paths, delta in (([IMPACT_FILE], ["README.md"]), (["README.md"], [IMPACT_FILE])):
        args = dict(rules_data=_weakened_map(rules_data), delta_since_full=delta)
        for risk in ("LOW", "MEDIUM", "HIGH"):
            protected = plan_for(paths, risk=risk, **args)
            assert protected["chosen_level"] == "FULL" and "impact_map_modified" in protected["reason_codes"]
            assert "high_eligible_interim_correction" not in protected["reason_codes"]
        for level in ("QUICK", "TARGETED"):
            try:
                plan_for(paths, requested_level=level, **args)
            except ValueError as exc:
                assert "cannot lower minimum level FULL" in str(exc)
            else:
                raise AssertionError("map edit accepted a weaker override")
    assert plan_for(["README.md"], policy_modified=True)["minimum_level"] == "FULL"
    assert plan_for(["README.md"], baseline_modified=True)["minimum_level"] == "FULL"
    assert plan_for(["README.md"], has_ambiguous_or_missing_metadata=True)["minimum_level"] == "FULL"
    # CR-03: missing metadata forces FULL for TARGETED paths
    gui = ["crates/gui/src/layout_helper.rs"]
    for missing in (None, {}, minimal_meta, {"default": _projection(minimal_meta)}):
        assert plan_for(gui, metadata=missing)["minimum_level"] == "FULL"
        assert plan_for(gui, baseline_metadata=missing)["minimum_level"] == "FULL"
        for risk in ("LOW", "MEDIUM"):
            for key in ("metadata", "baseline_metadata"):
                detail = {key: missing}
                fallback = plan_for(["README.md"], risk=risk, phase="edit", **detail)
                assert fallback["chosen_level"] == "FULL" and not fallback["blocked"]
                assert "missing_or_ambiguous_metadata" in fallback["reason_codes"]
                assert plan_for(["README.md"], mandatory_full_capacity_available=False, **detail)["blocked"]
                for requested in ("QUICK", "TARGETED"):
                    try:
                        plan_for(["README.md"], requested_level=requested, **detail)
                    except ValueError:
                        continue
                    raise AssertionError("partial request with unknown metadata")
    import copy
    for field in ("dependencies", "deps"):
        broken = copy.deepcopy(minimal_meta)
        del broken["resolve"]["nodes"][0][field]
        try:
            _projection(broken)
        except (KeyError, ValueError):
            pass
        else:
            raise AssertionError("accepted incomplete resolve node")
    missing_pkg = copy.deepcopy(sample)
    del missing_pkg[_LEGACY]["sqlite"]
    assert plan_for(["README.md"], metadata=missing_pkg)["minimum_level"] == "FULL"
    _metadata_cli_test()
    historical = copy.deepcopy(sample)
    historical[_LEGACY]["revolution-drive-gui"]["dependents"] = ["sqlite"]
    removed = plan_for(gui, baseline_metadata=historical)
    assert removed["plan_id"] != plan_for(gui)["plan_id"]
    assert ["sqlite", "revolution_drive_adapter_sqlite"] in removed["cargo_graph"]["targets"]
    assert any(t.startswith("revolution_drive_adapter_sqlite/") for t in removed["expected_ids"])
    assert not any(t.startswith("revolution_drive_adapter_sqlite/") for t in plan_for(gui)["expected_ids"])

    # S07: no substring collision on target/test IDs
    assert "revolution_drive_adapter_sqlite/checks::live_wal_backup_and_fallback_keep_originals" in rust_ids
    # Caller cannot lower minimum level
    try:
        plan_for(["crates/adapter-sqlite/src/schema.rs"], requested_level="QUICK")
    except ValueError:
        pass
    else:
        raise AssertionError("caller lowered minimum level")

    # S08, S09, S13: HIGH interim corrections (max 2 eligible), missing safety proof -> FULL, new protected delta -> FULL
    p_h1 = plan_for(["crates/gui/src/layout_helper.rs"], risk="HIGH", phase="interim_correction", interim_corrections_used=0)
    assert p_h1["minimum_level"] == "TARGETED" and "data_safety" in p_h1["command_families"]
    p_h2 = plan_for(["crates/gui/src/layout_helper.rs"], risk="HIGH", phase="interim_correction", interim_corrections_used=1)
    assert p_h2["minimum_level"] == "TARGETED"
    p_h3 = plan_for(["crates/gui/src/layout_helper.rs"], risk="HIGH", phase="interim_correction", interim_corrections_used=2)
    assert p_h3["minimum_level"] == "FULL" and "high_interim_limit_reached" in p_h3["reason_codes"]
    p_nosafe = plan_for(["crates/gui/src/layout_helper.rs"], risk="HIGH", phase="interim_correction", all_safety_invariants_verified=False)
    assert p_nosafe["minimum_level"] == "FULL"
    # S13: presentation fix after verified protected change preserves data_safety; new protected delta forces FULL
    p_s13_ok = plan_for(
        ["crates/adapter-sqlite/src/schema.rs", "crates/gui/src/layout_helper.rs"],
        delta_since_full=["crates/gui/src/layout_helper.rs"],
        risk="HIGH",
        phase="interim_correction",
        interim_corrections_used=0,
    )
    assert p_s13_ok["minimum_level"] == "TARGETED" and "data_safety" in p_s13_ok["command_families"]
    p_s13_bad = plan_for(
        ["crates/gui/src/layout_helper.rs"],
        delta_since_full=["crates/adapter-sqlite/src/schema.rs"],
        risk="HIGH",
        phase="interim_correction",
        interim_corrections_used=0,
    )
    assert p_s13_bad["minimum_level"] == "FULL" and "high_new_protected_delta" in p_s13_bad["reason_codes"]

    # S10: exact economic promotion boundaries (120/150, 119/150, 61/80, 60/80, 2 samples)
    assert evaluate_economic_promotion("TARGETED", predicted_targeted_s=120, targeted_samples=3, predicted_full_s=150, full_samples=3, spare_full_available=True)[0] == "FULL"
    assert evaluate_economic_promotion("TARGETED", predicted_targeted_s=119, targeted_samples=3, predicted_full_s=150, full_samples=3, spare_full_available=True)[0] == "TARGETED"
    assert evaluate_economic_promotion("TARGETED", predicted_targeted_s=61, targeted_samples=3, predicted_full_s=80, full_samples=3, spare_full_available=True)[0] == "FULL"
    assert evaluate_economic_promotion("TARGETED", predicted_targeted_s=60, targeted_samples=3, predicted_full_s=80, full_samples=3, spare_full_available=True)[0] == "TARGETED"
    assert evaluate_economic_promotion("TARGETED", predicted_targeted_s=140, targeted_samples=2, predicted_full_s=150, full_samples=3, spare_full_available=True)[0] == "TARGETED"

    # S11: economic promotion never consumes protected FULL reserve; mandatory FULL without capacity blocks
    lvl, eco = evaluate_economic_promotion("TARGETED", predicted_targeted_s=120, targeted_samples=3, predicted_full_s=150, full_samples=3, spare_full_available=False)
    assert lvl == "TARGETED" and eco["reason"] == "declined_protected_full_reserve"
    p_blocked = plan_for(["crates/adapter-sqlite/src/schema.rs"], risk="HIGH", phase="edit", mandatory_full_capacity_available=False)
    assert p_blocked["chosen_level"] == "FULL" and p_blocked["blocked"] is True

    all_metrics = dict(active_seconds=450, local_test_seconds=390, full_starts=1, local_starts=1)
    assert _capacity(dict(usable=all_metrics), active=450, tests=390)
    for k in all_metrics:
        assert not _capacity(dict(usable={**all_metrics, k: all_metrics[k]-1}), active=450, tests=390)
    # S12: partial receipt rejected by evidence.verify() and rejects tampered eligibility flags
    partial = make_partial_receipt(p_layout, passed=p_layout["expected_ids"], failed=[], skipped=[], verdict="PASS")
    assert not verify_partial_receipt(partial, p_layout)["ok"]
    partial.update(source=dict(sha=p_layout["base_commit"], head=p_layout["base_commit"], digest="3"*64),
                   completed_utc="2026-01-01T00:00:00Z", elapsed_seconds=1,
                   metadata=dict(workload_kind="TARGETED", engine="classic", toolchain=p_layout["toolchain"],
                                 policy_id=p_layout["policy_id"]),
                   commands=list(GUI_COMMANDS), errors=[], blocked=[], ignored=[])
    assert verify_partial_receipt(partial, p_layout)["ok"]
    assert not verify_partial_receipt(dict(partial, commands=[]), p_layout)["ok"]
    assert _check_rejected_by_evidence(partial)
    forged = dict(partial, eligible_for_full_approval=True)
    assert not verify_partial_receipt(forged, p_layout)["ok"]
    # Determinism: identical inputs yield identical plan_id
    p_a = plan_for(["crates/gui/src/layout_helper.rs"], risk="MEDIUM", phase="edit")
    p_b = plan_for(["crates/gui/src/layout_helper.rs"], risk="MEDIUM", phase="edit")
    assert p_a["plan_id"] == p_b["plan_id"]


def _capacity(budget, *, active, tests):
    if not budget.get("binding", True):
        return True
    usable = budget["usable"]
    return (usable["full_starts"] >= 1 and usable["local_starts"] >= 1
            and usable["active_seconds"] >= active >= tests > 0
            and usable["local_test_seconds"] >= tests)


def _delta(repo, tree, prospective):
    import review_state as rs
    result = set(prospective)
    for args in (("diff", "--cached", "--no-ext-diff", "--no-renames", "--name-only", "-z", tree, "--"),
                 ("diff", "--no-ext-diff", "--no-renames", "--name-only", "-z", "--"),
                 ("ls-files", "--others", "--exclude-standard", "-z")):
        result.update(_validate_rel_path(os.fsdecode(path)) for path in rs.git_bytes(repo, *args).split(b"\0") if path)
    return sorted(result)


def _trusted_full(td, ledger, repo, policy, rules):
    import review_state as rs
    corrections = 0
    failed = False
    for event in reversed(ledger["events"]):
        if event["op"] != "complete":
            continue
        detail = event["detail"]
        run = detail["launch_id"]
        job = ledger["launches"][run]
        if "pilot" in ledger["reservations"][job["reservation_id"]]:
            # Archived comparisons are never a baseline for reduced verification.
            failed |= not any(e["op"] == "verified_pilot" and e["detail"]["launch"] == run
                              and e["detail"]["regression"] == "PASS" for e in ledger["events"])
            continue  # Comparisons never replace the verified Classic edit.
        if job["level"] != "FULL":
            corrections += 1
            failed |= job["outcome"] != "PASS"
            continue
        record = next((e["detail"] for e in ledger["events"] if e["op"] == "verified_cycle"
                       and e["detail"]["launch"] == run), None)
        if not record or record["regression"] != "PASS":
            failed = True
            continue
        edit = ledger["reservations"][job["reservation_id"]].get("for_edit", run)
        frozen = ledger["candidates"][edit]
        path = td / "evidence"
        summary = rs.read_private_input(str(path / (run + "-verified.json")))
        plan = rs.strict_json_loads(rs.read_private_input(str(path / (run + "-plan.json"))))
        report = rs.read_external_report(str(path / (run + "-report.json")))
        digest, tree = frozen["candidate_digest"], frozen["tree_oid"]
        # Pre-binding records still count toward spend and coverage comparison.
        # They cannot authorize a reduction in test scope.
        if not (job.get("execution") or {}).get("plan_id"):
            return None, False, corrections, True
        rs.check_cycle_plan(ledger, run, job, plan)
        saved = rs.strict_json_loads(summary)
        rs.require(rs.sha256_bytes(summary) == record["summary_sha256"] and not saved["lost_checks"]
                   and rs.sha256_bytes(report) == detail["report_sha256"] == saved["report_sha256"]
                   and saved["task"] == plan["task_id"] == ledger["task_id"]
                   and saved["tree"] == tree and saved["digest"] == digest == job["candidate_digest"]
                   and plan.pop("plan_id") == saved["plan_id"] == record["plan_id"]
                   and rs.sha256_bytes(_canonical_bytes(plan)) == record["plan_id"], "FULL evidence mismatch")
        if plan["policy_id"] != policy:
            return None, False, corrections, True
        verified = rs.verify_regression_report(repo, report, ledger["base_commit"], digest, saved["verified"]["exit_code"], frozen_tree=tree)
        rs.require(verified == saved["verified"] and verified["regression_passed"], "invalid prior verdict")
        return tree, _safety(evidence.parse(report)["observed"], rules), corrections, failed
    return None, False, corrections, failed


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description="Revolution Drive deterministic test selector (shadow mode).")
    sub = parser.add_subparsers(dest="cmd", required=True)
    p_plan = sub.add_parser("plan", help="Emit deterministic shadow test plan.")
    p_plan.add_argument("--task", required=True)
    p_plan.add_argument("--policy-id", required=True)
    p_plan.add_argument("--risk", choices=("LOW", "MEDIUM", "HIGH"), default="HIGH")
    p_plan.add_argument("--phase", default="edit")
    p_plan.add_argument("--repo", default=".")
    p_plan.add_argument("--paths", nargs="*")
    p_plan.add_argument("--last-full", default=None)
    p_plan.add_argument("--reservation-id")
    p_plan.add_argument("--purpose", choices=("discretionary", "final_candidate", "post_publication"),
                        default="discretionary")
    p_plan.add_argument("--active-seconds", type=float, default=390)
    p_plan.add_argument("--test-seconds", type=float, default=390)
    p_plan.add_argument("--delta-since-full", nargs="*", default=None)
    p_plan.add_argument("--history", default=None)
    p_plan.add_argument("--task-dir", default=None)
    p_plan.add_argument("--requested-level", choices=("QUICK", "TARGETED", "FULL"), default=None)
    p_exec = sub.add_parser("execute", help="Shadow-mode guard or isolated QUICK/TARGETED fixture execution.")
    p_exec.add_argument("--plan", required=True)
    p_exec.add_argument("--repo", default=None)
    p_exec.add_argument("--allow-isolated-fixture", action="store_true")
    p_exec.add_argument("--repair-scope", action="store_true")
    p_exec.add_argument("--receipt-out", default=None)
    p_verify = sub.add_parser("verify", help="Verify a partial receipt against a plan JSON file.")
    p_verify.add_argument("--plan", required=True)
    p_verify.add_argument("--receipt", required=True)
    sub.add_parser("gap-summary", help="Print retained Rust IDs unmapped by product cases.")
    sub.add_parser("self-test", help="Run deterministic S01-S13 checks.")
    args = parser.parse_args(argv)

    if args.cmd == "self-test":
        self_test()
        print(json.dumps({"ok": True, "command": "self-test"}))
        return 0
    if args.cmd == "gap-summary":
        print(json.dumps(inventory_gap_summary(Path(".")), sort_keys=True))
        return 0
    if args.cmd == "execute":
        plan = _read_json_nofollow(Path(args.plan))
        res = execute_plan(
            plan,
            repo=Path(args.repo) if args.repo else None,
            allow_isolated_fixture=args.allow_isolated_fixture,
            repair_scope_requested=args.repair_scope,
            receipt_path=Path(args.receipt_out) if args.receipt_out else None,
        )
        print(json.dumps(res, sort_keys=True))
        if not res.get("executed"):
            return 0
        return 0 if res["ok"] else (2 if res["verdict"] == "BLOCKED" or not res["verify"]["ok"] else 1)
    if args.cmd == "verify":
        plan = _read_json_nofollow(Path(args.plan))
        receipt = _read_json_nofollow(Path(args.receipt))
        res = verify_partial_receipt(receipt, plan)
        if "source" not in receipt:
            res = {"ok": False, "problems": ["missing execution evidence"]}
        print(json.dumps(res, sort_keys=True))
        return 0 if res["ok"] else 1
    import review_state as rs
    if args.task_dir:
        import task_ops
        rs.require(not task_ops.owner_stopped(task_ops.load_ledger(Path(args.task_dir))), "owner STOP")
    repo = Path(args.repo).absolute()
    rs.inspect_repo(str(repo))
    rules_data = load_impact_rules(repo)
    rust_ids = set((repo / evidence.RUST).read_text(encoding="utf-8").splitlines())
    cases_map = strict_json_loads((repo / evidence.CASES).read_bytes())
    tracked = set(collect_git_changes(repo))
    prospective = {_validate_rel_path(p) for p in (args.paths or ())} - tracked
    paths = sorted(tracked | prospective)
    head = sp.check_output(["git", "-C", str(repo), "rev-parse", "HEAD"], env=_clean_env(), text=True).strip()
    try:
        meta, base_meta = _snapshot_graph(repo), _snapshot_graph(repo, head)
    except (OSError, ValueError, KeyError, TypeError, AttributeError, sp.SubprocessError):
        meta = base_meta = None
    import runtime_env
    toolchain = runtime_env.cargo_toolchain_version(repo)
    pred_t = None
    samp_t = 0
    pred_f = None
    samp_f = 0
    interim_used = 0
    spare_full = False
    mandatory_full_cap = True
    trusted, safe, failed, findings = None, False, False, ()
    risk = args.risk
    policy = rs.sha256_bytes((repo / "AGENTS.md").read_bytes())
    policy_modified = policy != args.policy_id
    purpose = args.purpose
    if args.task_dir:
        import task_ops
        td_path = Path(args.task_dir)
        led = task_ops.load_ledger(td_path)
        with rs.open_task_context(td_path.parents[2], td_path.name) as (fd, location):
            review = rs.read_state_file(fd)
            rs.require(location == td_path and rs._linked(fd, review) == led, "review and budget disagree")
        rs.require(args.task == td_path.name == led["task_id"] and str(repo) == review["checkout_path"]
                   and led["writer"]["active"] and not led["closed"] and not led["pending_handoff"]
                   and not rs.verify_refs_match_state(repo, review), "wrong task or checkout")
        risk = max((risk, review["highest_risk"], led["risk"]), key=("LOW", "MEDIUM", "HIGH").index)
        findings = tuple(rs.open_finding_ids(review))
        trusted, safe, interim_used, failed = _trusted_full(td_path, led, repo, policy, rules_data)
        b = task_ops.evaluate_budget(led)
        active = task_ops._ms_to_s(task_ops._active_ms(led))
        b["usable"]["active_seconds"] -= active - led["usage"]["active_seconds"]
        spare_full = _capacity(b, active=args.active_seconds, tests=args.test_seconds) and not led["paused"]
        mandatory_full_cap = spare_full
        if args.reservation_id:
            rid = args.reservation_id
            res = led["reservations"][rid]
            edit = res.get("for_edit", rid)
            frozen = led["candidates"][edit]
            rs.require(res["status"] == "reserved" and res["level"] == "FULL" and frozen["reservation_id"] == edit
                       and frozen["candidate_digest"] == rs.verify_index_matches_worktree(
                           repo, Path(review["git_dir"]), review["object_format"]), "unmatched reserved FULL")
            purpose = res["purpose"]
            mandatory_full_cap = not task_ops.owner_stopped(led)
        elif purpose != "discretionary":
            private = task_ops._protection(led, purpose)
            for k in task_ops.GRANT_DELTA_KEYS:
                b["usable"][k] += b["protected_reserve"][k] - private[k]
            mandatory_full_cap = _capacity(b, active=args.active_seconds, tests=args.test_seconds) and not led["paused"]
        policy_modified |= review["policy_id"] != policy and not trusted
    if args.last_full is not None and args.last_full != trusted:
        raise ValueError("unverified FULL override")
    delta = _delta(repo, trusted or head, prospective)
    if args.delta_since_full is not None and sorted(set(args.delta_since_full)) != delta:
        raise ValueError("incorrect delta")
    mat_state = collect_material_state(repo, sorted(set(paths) | set(delta)))
    if args.history:
        try:
            signatures = runtime_env.forecast_metadata(repo, os.environ)
            if signatures and not policy_modified:
                hist_path = Path(args.history)
                pred_f, samp_f = runtime_env.load_median_duration(hist_path, signatures["FULL"])
                pred_t, samp_t = runtime_env.load_median_duration(hist_path, signatures["TARGETED"])
        except (OSError, ValueError, TypeError, KeyError):
            pred_f = pred_t = None
            samp_f = samp_t = 0
    plan = evaluate_plan(
        task_id=args.task,
        repository="kasiol67/revolution-drive",
        policy_id=args.policy_id,
        base_commit=head,
        last_full_candidate=trusted,
        risk=risk,
        policy_modified=policy_modified,
        all_safety_invariants_verified=safe,
        finding_ids=findings,
        unexplained_failure=failed,
        flags=dict(purpose=purpose, reservation=args.reservation_id, interim_count=interim_used),
        phase=args.phase,
        changed_paths=paths,
        delta_since_full=delta,
        rules_data=rules_data,
        rust_ids=rust_ids,
        cases_map=cases_map,
        metadata=meta, baseline_metadata=base_meta,
        material_state=mat_state,
        toolchain=toolchain,
        interim_corrections_used=interim_used,
        spare_full_available=spare_full,
        mandatory_full_capacity_available=mandatory_full_cap,
        verified_layout=_layout(repo, sorted(set(delta)), trusted or head),
        requested_level=args.requested_level,
        predicted_targeted_s=pred_t,
        targeted_samples=samp_t,
        predicted_full_s=pred_f,
        full_samples=samp_f,
        shadow_mode=True,
    )
    print(json.dumps(plan, sort_keys=True, indent=2))
    return 0


if __name__ == "__main__":
    sys.exit(main())
