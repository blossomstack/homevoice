#!/usr/bin/env bash
# Build and sign HomeVoice, then publish it to appshelf (apps.lan.tthh.ca) for the family's phones.
#
# Credentials (ASC_KEY_ID, ASC_ISSUER_ID, ASC_PRIVATE_KEY, ASC_TEAM_ID,
# BUILD_KEYCHAIN_PASSWORD) come from the blossomstack developer account's folder
# in the `apple-appstore` Infisical project. Just run `scripts/testflight.sh`:
# with no ASC_* in the environment it re-execs itself under the ops repo's
# scripts/apple-run.sh. Set OPS_REPO if ops is not found. A stale ops checkout
# defaults to the old developer account: keep it at origin/main.
set -euo pipefail

REPO_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"

if [[ -z "${ASC_KEY_ID:-}" ]]; then
  if [[ -z "${OPS_REPO:-}" ]]; then
    # From a worktree, REPO_ROOT is .claude/worktrees/<name>; the main checkout
    # (git's common dir) sits beside ops.
    common="$(cd "$(git -C "$REPO_ROOT" rev-parse --path-format=absolute --git-common-dir)/.." && pwd)"
    for candidate in "$REPO_ROOT/../ops" "$common/../ops" "$common/../october/ops"; do
      [[ -f "$candidate/scripts/apple-run.sh" ]] && OPS_REPO="$candidate" && break
    done
  fi
  : "${OPS_REPO:?ops repo not found — set OPS_REPO to its checkout}"
  export OPS_REPO # the re-run under apple-run.sh needs it for appshelf-publish.sh
  APPLE_ACCOUNT=blossomstack exec "$OPS_REPO/scripts/apple-run.sh" "$0" "$@"
fi

for v in ASC_KEY_ID ASC_ISSUER_ID ASC_PRIVATE_KEY ASC_TEAM_ID; do
  [[ -n "${!v:-}" ]] || {
    echo "missing $v — is it set in the apple-appstore Infisical project's /blossomstack folder?" >&2
    exit 1
  }
done

# A stale ops checkout hands out the old developer account's credentials.
if [[ "$ASC_TEAM_ID" != 8BR9K249XB ]]; then
  echo "got credentials for team $ASC_TEAM_ID, not 8BR9K249XB — update the ops checkout or set OPS_REPO" >&2
  exit 1
fi

KEYDIR="$(mktemp -d)"
KEYFILE="$KEYDIR/AuthKey_${ASC_KEY_ID}.p8"
printf '%s\n' "$ASC_PRIVATE_KEY" >"$KEYFILE"
chmod 600 "$KEYFILE"

# Xcode's automatic signing writes new certificates into the default keychain.
# In a non-interactive shell the login keychain is locked ("User interaction
# is not allowed"), so build inside a dedicated keychain we can unlock. It is
# PERSISTENT (password in the vault as BUILD_KEYCHAIN_PASSWORD): a throwaway
# keychain would strand a freshly minted signing cert's private key on every
# run, and Xcode then refuses to create another one. The user's default
# keychain setup is restored on exit, whatever happens.
: "${BUILD_KEYCHAIN_PASSWORD:?missing BUILD_KEYCHAIN_PASSWORD in the vault}"
KEYCHAIN="$HOME/Library/Keychains/asc-build.keychain-db"
ORIG_DEFAULT="$(security default-keychain | xargs)"
ORIG_LIST="$(security list-keychains -d user | xargs)"
# A build running at the same time may have left the build keychain as the
# default. Restoring that breaks every app that saves credentials (Claude
# Code's login refresh failed), so the login keychain stands in for it.
LOGIN_KEYCHAIN="$HOME/Library/Keychains/login.keychain-db"
[[ "$ORIG_DEFAULT" == "$KEYCHAIN" ]] && ORIG_DEFAULT="$LOGIN_KEYCHAIN"
ORIG_LIST="$(printf '%s\n' $ORIG_LIST | { grep -vxF "$KEYCHAIN" || true; } | xargs)"
[[ -n "$ORIG_LIST" ]] || ORIG_LIST="$LOGIN_KEYCHAIN"
cleanup() {
  security default-keychain -s "$ORIG_DEFAULT" 2>/dev/null || true
  # shellcheck disable=SC2086
  security list-keychains -d user -s $ORIG_LIST 2>/dev/null || true
  security lock-keychain "$KEYCHAIN" 2>/dev/null || true
  rm -rf "$KEYDIR"
}
trap cleanup EXIT
if [[ ! -f "$KEYCHAIN" ]]; then
  security create-keychain -p "$BUILD_KEYCHAIN_PASSWORD" "$KEYCHAIN"
fi
security unlock-keychain -p "$BUILD_KEYCHAIN_PASSWORD" "$KEYCHAIN"
security set-keychain-settings -lut 21600 "$KEYCHAIN"
# Only this keychain: opening the project in Xcode.app mints a second signing
# identity in the locked login keychain, and codesign picking it fails with
# errSecInternalComponent.
security list-keychains -d user -s "$KEYCHAIN"
security default-keychain -s "$KEYCHAIN"

AUTH_ARGS=(
  -allowProvisioningUpdates
  -authenticationKeyPath "$KEYFILE"
  -authenticationKeyID "$ASC_KEY_ID"
  -authenticationKeyIssuerID "$ASC_ISSUER_ID"
)

BUILD="$REPO_ROOT/ios/build"
ARCHIVE="$BUILD/HomeVoice.xcarchive"
rm -rf "$ARCHIVE"

cd "$REPO_ROOT/ios"
xcodegen generate

xcodebuild archive \
  -project HomeVoice.xcodeproj -scheme HomeVoice \
  -destination 'generic/platform=iOS' \
  -archivePath "$ARCHIVE" \
  "${AUTH_ARGS[@]}" \
  CODE_SIGN_STYLE=Automatic \
  DEVELOPMENT_TEAM="$ASC_TEAM_ID"

if [[ "${1:-}" == --archive-only ]]; then
  echo "Signed archive at $ARCHIVE"
  exit 0
fi

# Ad hoc export + upload to appshelf; it stamps the build number so it installs over the last one.
"$OPS_REPO/scripts/appshelf-publish.sh" "$ARCHIVE"
