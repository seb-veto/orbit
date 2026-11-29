#!/usr/bin/env bash
# Runs the checks CI requires before anything merges to main, in CI's order,
# so a push is green the first time. The three required checks are the jobs
# in .github/workflows/ci.yml: rustfmt, Smoke test script and macOS (CEF
# backend).
#
#   bash scripts/preflight.sh            # everything this machine can run
#   bash scripts/preflight.sh --quick    # rustfmt and the script tests only
#
# On Linux (a cloud session) only the first two run, and the script says so:
# the macOS job still has to go green in CI before the change is done. On a
# Mac it also runs clippy, the tests, the rustdoc check, the dev bundle and
# the smoke test, exactly as the macOS job does. Missing tools are listed all
# at once, so they can be installed in one go.
set -euo pipefail

ROOT="$(cd "$(dirname "$0")/.." && pwd)"
cd "$ROOT"

quick=0
for arg in "$@"; do
  case "$arg" in
    --quick) quick=1 ;;
    -h|--help) sed -n '2,15p' "$0"; exit 0 ;;
    *) echo "unknown argument: $arg" >&2; exit 64 ;;
  esac
done

passed=()
step() {
  local name="$1"; shift
  printf '\n==> %s\n' "$name"
  "$@"
  passed+=("$name")
}

missing=()
need() { command -v "$1" >/dev/null 2>&1 || missing+=("$1"); }
need cargo
need python3
need git
if [[ "$(uname -s)" == Darwin && $quick == 0 ]]; then
  need ninja
  need cmake
fi
if ((${#missing[@]})); then
  echo "missing: ${missing[*]}" >&2
  echo "install them together, then run this again (on a Mac: brew install ${missing[*]})" >&2
  exit 69
fi

# Cargo reads every path dependency's manifest, and vendor/ is not in git.
if [[ ! -d vendor/zed ]]; then
  step "Vendor gpui" bash scripts/vendor-gpui.sh
fi

# Not --all: that takes in the vendored Zed, which is not ours to format.
step "rustfmt" cargo fmt --check
step "Smoke test script" python3 -m unittest discover -s scripts -p 'test_*.py'

if [[ $quick == 1 ]]; then
  printf '\nPassed: %s\n' "${passed[*]}"
  echo "Quick run: the macOS (CEF backend) checks did not run."
  exit 0
fi

if [[ "$(uname -s)" != Darwin ]]; then
  printf '\nPassed: %s\n' "${passed[*]}"
  echo "Not a Mac: macOS (CEF backend) runs in CI only. The change is not done until that job is green."
  exit 0
fi

step "clippy" cargo clippy --workspace --all-targets -- -D warnings
step "cargo test" cargo test --workspace
step "rustdoc links" env RUSTDOCFLAGS="-D warnings" cargo doc -p gpui-cef --no-deps
step "Build the .app bundle" cargo run -p xtask
step "Smoke test the bundle" python3 scripts/smoke_test.py \
  --bundle target/bundle/orbit-browser.app --out smoke/dev

printf '\nPassed: %s\n' "${passed[*]}"
echo "Every check CI requires passed on this Mac."
