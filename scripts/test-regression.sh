#!/usr/bin/env bash
# Run from the repository root. Preparation (cargo fetch --locked) is separate.
set -euo pipefail
umask 077
export PYTHONDONTWRITEBYTECODE=1
exec python3 -I scripts/regression.py
