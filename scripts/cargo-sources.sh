#!/usr/bin/env bash
set -euo pipefail
test "$(git rev-parse HEAD)" = "$GITHUB_SHA"
work=$(mktemp -d)
trap 'rm -rf -- "$work"' EXIT
curl -fsSL https://raw.githubusercontent.com/flatpak/flatpak-builder-tools/3d6ff6697785b52ae34db8078e0ad5188a710b1f/cargo/flatpak-cargo-generator.py -o "$work/gen.py"
echo "0a2db6be87d75910facef28ab46d4d6460802e8419ab850d0caa6a364d26b380  $work/gen.py" | sha256sum --check -
python3 -m venv "$work/venv"
"$work/venv/bin/pip" install 'aiohttp>=3.9.5,<4' 'tomlkit>=0.13.3,<1' 'PyYAML>=6.0.2,<7'
"$work/venv/bin/python" "$work/gen.py" Cargo.lock -o flatpak/cargo-sources.json
python3 -m json.tool flatpak/cargo-sources.json >/dev/null
python3 -B scripts/inputs.py crates data flatpak packaging
(cd flatpak && sha256sum cargo-sources.json > cargo-sources.sha256)
