#!/usr/bin/env bash
# Called only from the protected production job. Never source project code here.
set -euo pipefail
umask 077
test "$GITHUB_REF" = refs/heads/main
test "$GITHUB_ACTOR" = kasiol67
test "$GITHUB_TRIGGERING_ACTOR" = kasiol67
test "$GITHUB_EVENT_NAME" = workflow_dispatch
test "$GITHUB_SHA" = "$EXPECTED"
test "$GITHUB_REPOSITORY" = kasiol67/revolution-drive
test "$BRANCH" = stable
test "$LABEL" = "$VERSION"
test -n "$SIGNING_KEY" && test -n "$FINGERPRINT" || exit 1
gh api "repos/$GITHUB_REPOSITORY/actions/runs/$GITHUB_RUN_ID/approvals" |
  python3 scripts/policy.py approval
test "$(gh api "repos/$GITHUB_REPOSITORY/commits/main" --jq .sha)" = "$EXPECTED"
export GNUPGHOME
GNUPGHOME=$(mktemp -d)
trap 'gpgconf --kill gpg-agent || true; rm -rf -- "$GNUPGHOME"' EXIT
printf '%s' "$SIGNING_KEY" | gpg --batch --import
unset SIGNING_KEY
test "$(gpg --batch --with-colons --list-secret-keys | awk -F: '$1=="fpr" && !n++{print $10}')" = "$FINGERPRINT"
mkdir release
for arch in x86_64 aarch64; do
  dir="pair/$arch"
  (cd "$dir" && sha256sum --check SHA256SUMS)
  cp "$dir"/*.flatpak release/
  cp "$dir/BUILD-INFO.txt" "release/BUILD-INFO-$arch.txt"
  sums="release/SHA256SUMS-$arch"
  cp "$dir/SHA256SUMS" "$sums"
  gpg --batch --local-user "$FINGERPRINT" --armor --detach-sign "$sums"
  gpg --batch --verify "$sums.asc" "$sums"
done
tags=$(git ls-remote --tags origin "refs/tags/v$VERSION")
test -z "$tags"
# Creating a new immutable reference fails on a concurrent allocation.
gh api "repos/$GITHUB_REPOSITORY/git/refs" -f ref="refs/tags/v$VERSION" -f sha="$EXPECTED" >/dev/null
verify_tag() {
  local actual
  actual=$(gh api "repos/$GITHUB_REPOSITORY/git/ref/tags/v$VERSION" --jq .object.sha)
  test "$actual" = "$EXPECTED"
}
verify_tag
gh release create "v$VERSION" release/* --verify-tag --target "$GITHUB_SHA" --title "Revolution Drive $VERSION" --generate-notes --draft
verify_tag
gh release edit "v$VERSION" --draft=false
