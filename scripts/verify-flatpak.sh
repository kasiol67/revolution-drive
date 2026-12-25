#!/usr/bin/env bash
set -euo pipefail
umask 077
app=io.github.kasiol67.RevolutionDrive
file="RevolutionDrive-$LABEL-$ARCH.flatpak"
test -s "$file"
test "$(git rev-parse HEAD)" = "$GITHUB_SHA"
test "$ARCH" = "$(uname -m)"
python3 -B scripts/inputs.py flatpak_app
test -s flatpak_app/metadata
work=$(mktemp -d)
trap 'rm -rf -- "$work"' EXIT
export HOME="$work/home" XDG_CONFIG_HOME="$work/config" XDG_CACHE_HOME="$work/cache" XDG_DATA_HOME="$work/data" XDG_RUNTIME_DIR="$work/runtime"
mkdir -m700 "$HOME" "$XDG_CONFIG_HOME" "$XDG_CACHE_HOME" "$XDG_DATA_HOME" "$XDG_RUNTIME_DIR"
flatpak install --user --noninteractive --no-deps --bundle "$file"
ref="$app/$ARCH/$BRANCH"
install=$(flatpak info --user --show-location "$ref")
test -x "$install/files/bin/revolution-drive-gui"
test -x "$install/files/bin/revolution-drive"
test -x "$install/files/bin/fusermount3-host"
python3 -B scripts/inputs.py "$install"
test -s "$install/metadata"
grep -Fx "name=$app" "$install/metadata"
grep -Fx "runtime=org.gnome.Platform/$ARCH/51" "$install/metadata"
python3 -B scripts/metadata.py verify-permissions "$install/metadata"
python3 scripts/metadata.py "$work/expected"
cmp "data/$app.service" "$install/files/share/dbus-1/services/$app.service"
cmp "$work/expected/$app.desktop" "$install/files/share/applications/$app.desktop"
cmp "$work/expected/$app.metainfo.xml" "$install/files/share/metainfo/$app.metainfo.xml"
# Use the actual installed applications with no host bus, network or host home.
export ref app RD_LANGUAGE_REPORT="$work/installed-languages"
unshare --net -- dbus-run-session -- xvfb-run -a bash scripts/installed.sh
test -s "$RD_LANGUAGE_REPORT"
mkdir verified
mv "$file" verified/
cd verified
sha256sum "$file" > SHA256SUMS
sha256sum --check SHA256SUMS
base_version=$(python3 -c 'import tomllib; print(tomllib.load(open("../Cargo.toml","rb"))["workspace"]["package"]["version"])')
printf '%s\n' "base_version=$base_version" "commit=$GITHUB_SHA" "build_label=$LABEL" "app_id=$app" "runtime=org.gnome.Platform//51" "arch=$ARCH" "branch=$BRANCH" \
  "run=$GITHUB_SERVER_URL/$GITHUB_REPOSITORY/actions/runs/$GITHUB_RUN_ID" \
  "manifest=$(sha256sum ../flatpak/$app.yml | cut -d' ' -f1)" \
  "lock=$(sha256sum ../Cargo.lock | cut -d' ' -f1)" \
  "installation=passed" "credentials=clean" "startup=passed" "languages=passed" "catalogs=$(cat "$RD_LANGUAGE_REPORT")" \
  "fuse=pending" "manual-login=pending" > BUILD-INFO.txt
python3 -B ../scripts/inputs.py .
