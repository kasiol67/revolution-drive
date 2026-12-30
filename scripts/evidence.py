"""Turn completed, isolated checks into reproducible regression and release decisions."""
from collections import Counter
import json
import os
import stat
from pathlib import Path
import re

IGNORES = {"revolution_drive_adapter_fuse/tests::mounts_reads_and_unmounts",
           "revolution_drive_adapter_keyring/tests::stores_loads_and_deletes_token"}
BUS = "revolution_drive_adapter_dbus/tests::client_controls_the_served_host"
CASES = "scripts/cases.json"
RUST = "scripts/rust-baseline.txt"
STAGE_TWO = "5b14ea863cb38a4c05c2ae2ff91c0ce49c5ecd70b6a1a6b76516ae7f665ed291"
LEGACY = {f"{prefix}{number:02}" for prefix, total in
            dict(FS=9, TR=5, EX=5, CF=3, GD=5, RC=3, AU=6, UI=2, ST=2, PK=1, DC=1, LC=8, CI=8).items()
            for number in range(1, total+1)}
PROTECTION = {"VE": 13, "MC": 14, "DB": 16, "DS": 15}
REQUIRED = LEGACY | {f"{prefix}{number:02}" for prefix, total in PROTECTION.items()
                     for number in range(1, total+1)}
# The only two inventory revisions under the old contract. Never accept a
# reduced current or later historical map just because it has the old shape.
LEGACY_REVISIONS = {STAGE_TWO, "756072118d7c13ebefc979ee6b528a0627e148cf24cd86c90af8de9904fd2ffb"}


def require(condition, message):
    if not condition:
        raise ValueError(message)


def observation_channel():
    """Take the private result descriptor before starting any checks."""
    info = os.fstat(0)
    require(stat.S_ISREG(info.st_mode) and info.st_nlink == 0 and info.st_size == 0,
            "expected a private, empty execution channel")
    channel = os.fdopen(os.dup(0), "w", encoding="utf-8")
    with open(os.devnull, "rb") as empty:
        os.dup2(empty.fileno(), 0)
    return channel


def parse(data):
    def unique(pairs):
        result = dict(pairs)
        require(len(result) == len(pairs), "duplicate JSON key")
        return result
    try:
        return json.loads(data, object_pairs_hook=unique)
    except (UnicodeError, json.JSONDecodeError):
        raise ValueError("invalid JSON") from None


def names(items):
    require(isinstance(items, list) and all(isinstance(s, str) and s.strip() for s in items)
            and len(set(items)) == len(items), "invalid or duplicate check ID")
    return set(items)


def inventory(raw_cases, raw_rust, revision=None):
    cases = parse(raw_cases)
    required = LEGACY if revision in LEGACY_REVISIONS else REQUIRED
    require(isinstance(cases, dict) and set(cases) == required, "case inventory mismatch")
    for key, row in cases.items():
        require(isinstance(row, dict) and set(row) in ({"tests"}, {"tests", "gap"}), key + " fields")
        tests = names(row["tests"])
        if "gap" in row:
            require(isinstance(row["gap"], str) and row["gap"].strip()
                    and row["gap"].isprintable(), key + " invalid gap")
        else:
            require(tests, key + " undocumented gap")
    rust = names(raw_rust.splitlines())
    require(BUS in rust and not rust & IGNORES and
            all(re.fullmatch(r"\w+/[\w:]+", item) for item in rust), "invalid Rust inventory")
    return cases, rust


def losses(current, previous):
    """Compare identities, including the edges from cases to tests, never totals."""
    cases, rust = current
    old, retained = previous
    known = retained | {test for row in old.values() for test in row["tests"]}
    issues = [f"removed {name}" for name in sorted(retained - rust)]
    # A removed edge also catches PARTIAL falling to MISSING.
    for key, row in old.items():
        before, after = set(row["tests"]), set(cases[key]["tests"])
        if before - after:
            issues.append(f"{key} lost " + ", ".join(sorted(before - after)))
        if "gap" not in row and "gap" in cases[key]:
            issues.append(f"{key} lost PASS")
        promoted = "gap" in row and ("gap" not in cases[key] or (not before and after))
        if promoted and not after - known:
            issues.append(f"{key} promoted without a new test")
    return issues


def baseline(git, *, tree=None, history_head="HEAD"):
    if tree is None:
        current = inventory(Path(CASES).read_bytes(), Path(RUST).read_text())
    else:
        current = inventory(git("show", tree + ":" + CASES), git("show", tree + ":" + RUST).decode())
    # Require the whole history, including both parents of a PR merge and earlier
    # improvements on the same development branch. A squash starts its own floor.
    require(git("rev-parse", "--is-shallow-repository").strip() == b"false", "fetch full history")
    commits = git("rev-list", "--full-history", history_head, "--", CASES, RUST).decode().splitlines()
    issues = set()
    for commit in commits:
        if commit != STAGE_TWO and not git("ls-tree", commit, "--", "scripts/evidence.py"):
            continue
        old = inventory(git("show", commit + ":" + CASES), git("show", commit + ":" + RUST).decode(), commit)
        issues.update(losses(current, old))
    return current, sorted(issues)


def commands(*, scripts=None):
    app = "io.github.kasiol67.RevolutionDrive"
    if scripts is None:
        scripts = (p for d in ("scripts", "packaging") for p in Path(d).glob("*.sh"))
    common = {
        *("bash -n " + str(p) for p in scripts),
        "sh -n flatpak/fusermount3-host",
        f"desktop-file-validate data/{app}.desktop",
        f"appstreamcli validate --no-net data/{app}.metainfo.xml",
        "glib-compile-resources --sourcedir=data --generate-dependencies data/resources.gresource.xml",
        "cargo fmt --all -- --check",
        "cargo clippy --workspace --all-targets --locked --offline -- -D warnings",
        "cargo test --locked --offline -p revolution-drive-adapter-dbus -- --ignored client_controls_the_served_host",
        "cargo build --workspace --locked --offline",
        "cargo build --workspace --locked --offline --features revolution-drive-composition/isolated-fixtures",
    }
    return common | {"cargo test --workspace --locked --offline --no-fail-fast"}


def classify(observed, expected, regressions, *, frozen=None):
    cases, rust = expected
    require(isinstance(observed, dict) and set(observed) ==
            {"passed", "failed", "ignored", "commands", "errors", "blocked"}, "incomplete execution record")
    passed, failed, ignored, ok, errors, blocked = (names(observed[k]) for k in
            ("passed", "failed", "ignored", "commands", "errors", "blocked"))
    require(not (passed & failed or ignored & (passed | failed) or ok & errors), "conflicting results")
    mapped = {t for row in cases.values() for t in row["tests"]}
    checks = rust | {t for t in mapped if "/" not in t}
    missing = checks - passed - failed
    unexpected = (passed | failed) - checks
    problems = sorted(blocked)
    if missing:
        problems.append("not executed: " + ", ".join(sorted(missing)))
    if unexpected:
        problems.append("unrecorded tests: " + ", ".join(sorted(unexpected)))
    if any("/" in test and test not in rust for test in mapped):
        problems.append("mapped Rust test absent from retained inventory")
    if ignored != IGNORES:
        problems.append("unexpected ignore inventory")
    scripts, manual = frozen if frozen is not None else (None, Path("docs/tests.md").read_text())
    if ok | errors != commands(scripts=scripts):
        problems.append("incomplete or unexpected command inventory")
    ids = re.findall(r"^\| ([A-Z]{2}\d{2}) \|", manual, re.M)
    if sorted(ids) != sorted(cases):
        problems.append("documented cases differ")
    rows = {}
    for key, row in sorted(cases.items()):
        tests = set(row["tests"])
        status = ("FAIL" if tests & failed else "BLOCKED" if tests - passed else
                  "MISSING" if not tests else "PARTIAL" if "gap" in row else "PASS")
        rows[key] = dict(row, status=status)
    if failed or errors or regressions:
        regression, release, reason, code = "FAIL", "FAIL", "failure", 1
    elif problems:
        regression, release, reason, code = "BLOCKED", "BLOCKED", "incomplete", 2
    elif any(row["status"] != "PASS" for row in rows.values()):
        regression, release, reason, code = "PASS", "BLOCKED", "coverage", 2
    else:
        regression, release, reason, code = "PASS", "PASS", "complete", 0
    return dict(regression=regression, release=release, reason=reason, code=code, cases=rows,
                problems=problems, regressions=regressions)


def report(identity, observed, floor, *, frozen=None):
    return dict(schema=1, identity=identity, observed=observed, verdict=classify(observed, *floor, frozen=frozen))


def verify(data, identity, floor, code, *, frozen=None):
    received = parse(data)
    require(isinstance(received, dict), "invalid report")
    rebuilt = report(identity, received.get("observed"), floor, frozen=frozen)
    require(json.dumps(received, sort_keys=True) == json.dumps(rebuilt, sort_keys=True),
            "stale or inconsistent report")
    require(code == rebuilt["verdict"]["code"], "process status mismatch")
    return rebuilt


def summary(document, *, brief=False):
    verdict, obs, identity = (document[k] for k in ("verdict", "observed", "identity"))
    cases = verdict["cases"]
    counts = Counter(row["status"] for row in cases.values())
    passed = sum("/" in name for name in obs["passed"])
    failed = sum("/" in name for name in obs["failed"])
    lines = [f"## Regression Tests {verdict['regression']} · Release Readiness {verdict['release']}",
             f"Reason {verdict['reason']} · exit {verdict['code']}",
             f"Tested {identity['sha']} · source head {identity['head']}",
             f"Input digest {identity['digest']}",
             f"Rust passed={passed} failed={failed} ignored={len(obs['ignored'])}",
             f"Cases {len(cases)} · " + " · ".join(f"{key} {counts[key]}" for key in
                                                 ("PASS", "PARTIAL", "MISSING", "FAIL", "BLOCKED")),
             "Manual Google sign-in pending · FUSE pending · desktop Secret Service pending · installed Flatpak pending",
             "No package built by regression.", ""]
    for problem in obs["errors"] + obs["failed"] + verdict["regressions"] + verdict["problems"]:
        lines.append("- Check issue · " + problem)
    if brief and verdict["regression"] == "PASS":
        lines.append("All case details and gap reasons are in RD_REPORT.")
        return "\n".join(lines)
    for key, row in cases.items():
        if row["status"] != "PASS":
            lines.append(f"- {key} {row['status']} · {row.get('gap', 'see execution evidence')}")
    return "\n\n".join(lines[:7]) + "\n" + "\n".join(lines[7:])
