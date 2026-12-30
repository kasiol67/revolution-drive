"""Optional verified archive staging for a single disposable hosted runner."""
import hashlib
import json
import os
from pathlib import Path
import re
import stat
import tempfile
import tomllib

POLICY = "locked-crates-v1"
INDEX = "index.crates.io-1949cf8c6b5b557f"
ORIGIN = "registry+https://github.com/rust-lang/crates.io-index"
# Activation also needs the matching literal restore/save pin in the reviewed workflow.
APPROVED_SHA = "55cc8345863c7cc4c66a329aec7e433d2d1c52a9"


def key(lock, *, system, arch, toolchain, domain, policy):
    parts = (policy, system, arch, toolchain, domain)
    if (policy != POLICY or any(not re.fullmatch(r"[a-zA-Z0-9._]+(?:-[a-zA-Z0-9._]+)*", p) for p in parts)
            or domain not in ("dev", "pull_request") or toolchain != "1.93.1"):
        raise ValueError("unapproved cache inputs")
    return policy + "-" + hashlib.sha256(json.dumps(parts).encode() + b"\0" + lock).hexdigest()


def archives(lock):
    entries = {}
    for pkg in tomllib.loads(lock.decode())["package"]:
        if "source" not in pkg:
            continue
        name, version, checksum = pkg["name"], pkg["version"], pkg["checksum"]
        if (pkg["source"] != ORIGIN or not re.fullmatch(r"[\w-]+", name, re.ASCII)
                or not re.fullmatch(r"[0-9][a-zA-Z0-9.+-]*", version) or not re.fullmatch("[0-9a-f]{64}", checksum)):
            raise ValueError("unsupported locked source")
        filename = f"{name}-{version}.crate"
        if filename in entries:
            raise ValueError("duplicate crate")
        entries[filename] = checksum
    if not entries:
        raise ValueError("empty cache")
    return entries


def _copy_verified(lock, source, destination, *, exact):
    expected = archives(lock)
    if (not source.is_absolute() or source.resolve() != source or not source.is_dir()
            or destination.parent.resolve() != destination.parent or os.path.lexists(destination)):
        raise ValueError("unsafe dependency staging")
    if exact and set(os.listdir(source)) != set(expected):
        raise ValueError("unlisted cache material")
    with tempfile.TemporaryDirectory(dir=destination.parent) as tmp:
        result = Path(tmp) / INDEX
        result.mkdir(mode=0o700)
        for name, checksum in expected.items():
            src = source / name
            if not stat.S_ISREG(src.lstat().st_mode):
                raise ValueError("nonregular archive")
            digest = hashlib.sha256()
            with os.fdopen(os.open(src, os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK), "rb") as stream:
                current = os.fstat(stream.fileno())
                if not stat.S_ISREG(current.st_mode) or current.st_nlink != 1 or current.st_size > 128 * 1024**2:
                    raise ValueError("unsafe crate")
                with (result / name).open("xb") as out:
                    while block := stream.read(1024 * 1024):
                        digest.update(block)
                        out.write(block)
            if digest.hexdigest() != checksum:
                raise ValueError("changed crate checksum")
        os.rename(result, destination)


def exchange(mode, lock, *, store, registry, context, event, ref):
    """Only verified .crate bytes cross the boundary. Never touch Cargo configuration."""
    if mode not in ("stage", "restore"):
        raise ValueError("unknown mode")
    dev = event == "push" and ref == "refs/heads/dev"
    pr = event == "pull_request" and re.fullmatch(r"refs/pull/[1-9][0-9]*/merge", ref)
    # Only the trusted producer can populate either lane. Reads never cross lanes.
    if (not dev and not pr or mode == "stage" and not dev
            or mode == "restore" and context["domain"] != ("dev" if dev else "pull_request")):
        raise ValueError("untrusted cache domain")
    entry = store / key(lock, **context)
    if mode == "stage":
        _copy_verified(lock, registry / INDEX, entry, exact=False)
        return "staged"
    if not os.path.lexists(entry):
        return "miss"
    try:
        _copy_verified(lock, entry, registry / INDEX, exact=True)
    except (OSError, ValueError):
        return "cold"
    return "hit"


def hosted(mode, env, lockfile=Path("Cargo.lock")):
    """Return only authoritative outputs for this step. Missing outputs disable transport."""
    if (env.get("RD_DEPENDENCY_POLICY") != POLICY or env.get("RD_CACHE_PIN") != APPROVED_SHA
            or env.get("RUSTUP_TOOLCHAIN") != "1.93.1" or mode not in ("plan", "restore", "stage")):
        raise ValueError("unreviewed cache configuration")
    event, ref = env["GITHUB_EVENT_NAME"], env["GITHUB_REF"]
    dev = (event, ref) == ("push", "refs/heads/dev")
    pr = (event == "pull_request" and env.get("GITHUB_BASE_REF") == "dev"
          and re.fullmatch(r"refs/pull/[1-9][0-9]*/merge", ref))
    if (env.get("GITHUB_REPOSITORY") != "kasiol67/revolution-drive" or not (dev or pr)
            or mode == "stage" and not dev):
        return {}
    ctx = dict(system=env["RUNNER_OS"], arch=env["RUNNER_ARCH"], toolchain=env["RUSTUP_TOOLCHAIN"],
               domain="dev" if dev else "pull_request", policy=POLICY)
    store = Path(env["RUNNER_TEMP"]) / POLICY
    registry = Path(env.get("CARGO_HOME", str(Path.home() / ".cargo"))) / "registry/cache"
    outputs = {}
    try:
        lock = lockfile.read_bytes()
        archives(lock)
        primary = key(lock, **ctx)
        for directory in (registry, store):
            if not directory.is_absolute() or directory.resolve() != directory:
                return {}
            directory.mkdir(mode=0o700, parents=True, exist_ok=True)
        if mode == "plan":
            return {"key": primary} if not any(store.iterdir()) else {}
        if env.get("RD_PLANNED_KEY") != primary:
            return {}
        args = dict(store=store, registry=registry, event=event, ref=ref)
        if mode == "restore":
            if env.get("RD_EXACT_HIT") == "true" and env.get("RD_MATCHED_KEY") == primary:
                return {"imported": exchange(mode, lock, context=ctx, **args)}
            return {}
        # Build the PR copy independently, even on a dev hit. Never republish a restored tree.
        for domain in ("pull_request", "dev"):
            context = ctx | {"domain": domain}
            target = key(lock, **context)
            if not os.path.lexists(store / target):
                exchange(mode, lock, context=context, **args)
                outputs[domain] = target
    except (OSError, RuntimeError, ValueError, KeyError, TypeError):
        # Cargo still performs its normal locked fetch. No save on incomplete staging.
        return {}
    return outputs


if __name__ == "__main__":
    import sys
    result = hosted(sys.argv[1], os.environ)
    with open(os.environ["GITHUB_OUTPUT"], "a", encoding="utf-8") as output:
        for name, value in result.items():
            print(f"{name}={value}", file=output)
    print("Dependency cache", sys.argv[1], sorted(result), result.get("imported", ""))
