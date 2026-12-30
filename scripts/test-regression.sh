#!/usr/bin/env bash
# Run from the repository root. Preparation (cargo fetch --locked) is separate.
set -euo pipefail
umask 077
export PYTHONDONTWRITEBYTECODE=1
if ! command -v python3 >/dev/null; then
    echo "Regression Tests BLOCKED · Release Readiness BLOCKED · missing Python"
    exit 2
fi
exec python3 -IB scripts/regression.py
