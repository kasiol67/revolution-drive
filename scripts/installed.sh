#!/usr/bin/env bash
set -euo pipefail
export GTK_A11Y=atspi
test ! -e "$HOME/.var/app/$app"
python3 -B scripts/installed.py
