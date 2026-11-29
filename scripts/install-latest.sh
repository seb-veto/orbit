#!/usr/bin/env bash
# Installs Rings on this Mac from the newest green build of main, with nothing
# to compile: CI builds and smoke-tests the release bundle on every push to
# main and keeps it as the "Rings-macOS" artifact.
#
#   bash scripts/install-latest.sh             # newest green main
#   bash scripts/install-latest.sh RUN_ID      # a given CI run
#
# Needs only gh, signed in to an account that can read the repo. The bundle is
# ad-hoc signed, uses stock CEF (no H.264, see docs/codecs.md) and the mock
# Keychain, like any dev build. gh does not mark the download as quarantined,
# so it opens without a Gatekeeper prompt.
set -euo pipefail

REPO="${ORBIT_REPO:-seb-veto/orbit}"
APP_NAME="Rings"

command -v gh >/dev/null || { echo "gh is missing (brew install gh)" >&2; exit 69; }
[[ "$(uname -s)" == Darwin ]] || { echo "Rings runs on macOS only" >&2; exit 69; }

run="${1:-}"
if [[ -z "$run" ]]; then
  run="$(gh run list --repo "$REPO" --workflow ci.yml --branch main --event push \
    --status success --limit 1 --json databaseId --jq '.[0].databaseId')"
fi
[[ -n "$run" && "$run" != null ]] || { echo "no green build of main yet" >&2; exit 1; }

if pgrep -x orbit-browser >/dev/null; then
  echo "$APP_NAME is running; quit it first" >&2
  exit 1
fi

work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT
echo "Downloading $APP_NAME from CI run $run"
gh run download "$run" --repo "$REPO" --name Rings-macOS --dir "$work"
# ditto keeps the framework's symlinks and the signature intact.
ditto -x -k "$work/Rings.zip" "$work/out"
[[ -d "$work/out/$APP_NAME.app" ]] || { echo "the artifact has no $APP_NAME.app" >&2; exit 1; }

incoming="/Applications/.$APP_NAME.incoming.app"
installed="/Applications/$APP_NAME.app"
rm -rf "$incoming"
ditto "$work/out/$APP_NAME.app" "$incoming"
rm -rf "$installed"
mv "$incoming" "$installed"
echo "Installed $installed from run $run"
open "$installed"
