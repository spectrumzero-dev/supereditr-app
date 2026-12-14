#!/usr/bin/env bash
# Runs every automated check: formatting, lints, Rust tests, UI type check and tests.
set -euo pipefail
ROOT="$(cd "$(dirname "$0")/.." && pwd)"
cd "$ROOT"

# Bash time works in Git Bash and on macOS without an external timer.
SECONDS=0
stage() {
  local name=$1 status=0
  local TIMEFORMAT="check $name %3Rs"
  shift
  # Git Bash can print 0.:00 instead of 1.000 when time rounds up a second.
  # Use integer microseconds on Bash 5 and keep time for the macOS system Bash.
  if (( BASH_VERSINFO[0] >= 5 )); then
    local start=$EPOCHREALTIME end ms
    "$@" || status=$?
    end=$EPOCHREALTIME
    ms=$(( ( ${end/[.,]/} - ${start/[.,]/} ) / 1000 ))
    printf 'check %s %d.%03ds\n' "$name" "$((ms / 1000))" "$((ms % 1000))" >&2
  else
    time "$@" || status=$?
  fi
  if (( status != 0 )); then
    echo "check $name failed after ${SECONDS}s (exit $status)" >&2
  fi
  return "$status"
}

# Only the three required platform jobs split the work. Local runs keep every available check.
scope=${1:-local}
case "$scope" in
  local|--ci-linux|--ci-macos) ;;
  --ci-windows)
    if ! command -v powershell >/dev/null && ! command -v pwsh >/dev/null; then
      echo "Windows CI requires PowerShell for lock and wait tests." >&2
      exit 1
    fi ;;
  *) echo "Unknown check scope: $scope" >&2; exit 2 ;;
esac

shared_checks() { [[ "$scope" == local || "$scope" == --ci-linux ]]; }
if shared_checks; then
  stage versions node --test tests/versions.test.mjs
  stage composers node --test tests/composers.test.mjs
  # CI's Linux job sets REQUIRE_SHELLCHECK, so the scripts are checked on every change there.
  if command -v shellcheck > /dev/null; then
    stage shellcheck shellcheck -S warning scripts/*.sh tests/*.sh tests/ui/composers/*.sh tests/ui/linux/*.sh tests/ui/windows/*.sh
  elif [[ -n "${REQUIRE_SHELLCHECK:-}" ]]; then
    echo "shellcheck isn't installed." >&2
    exit 1
  fi
  # Security advisories and yanked versions in Cargo.lock, by deny.toml. CI's Linux job sets
  # REQUIRE_CARGO_DENY; elsewhere a machine without cargo-deny skips the check and says so.
  if command -v cargo-deny > /dev/null; then
    stage advisories cargo deny --locked check advisories
  elif [[ -n "${REQUIRE_CARGO_DENY:-}" ]]; then
    echo "cargo-deny isn't installed." >&2
    exit 1
  else
    echo "Skipping the dependency advisory check: cargo-deny isn't installed (cargo install --locked cargo-deny)." >&2
  fi
  # The Windows runner exposes Python as python.exe in Git Bash.
  python=python3
  if [[ "$(uname)" == MINGW* ]]; then
    python=python
  fi
  stage notice-tests "$python" -I tests/third_party_notices_test.py
  stage notice-script-tests tests/check_notices_test.sh
  stage ci-scope-tests tests/ci_scope_test.sh
  stage format cargo fmt --all --check
  stage omarchy node --test tests/omarchy/model.test.mjs
fi
[ -d ui/node_modules ] || stage install-ui npm --prefix ui ci
stage notices scripts/check-notices.sh
mkdir -p target
# The live UI tests run only on a Mac with a display (scripts/ui-smoke.sh); here they must compile.
if [[ "$(uname)" == Darwin ]]; then stage swift xcrun swiftc -typecheck tests/ui/smoke.swift; fi
# Join both checks even on failure. Prefer the foreground status if both fail.
parallel_checks() {
  local pid foreground=0 background=0
  "$2" &
  pid=$!
  "$1" || foreground=$?
  wait "$pid" || background=$?
  if (( foreground )); then return "$foreground"; fi
  return "$background"
}

clippy() { stage clippy cargo clippy --workspace --all-targets -- -D warnings; }
smoke_lock() { stage windows-smoke-lock tests/ui/windows/smoke-lock-test.sh; }
windows_lock() { stage windows-lock tests/ui/windows/lock-test.sh; }
# The simulated rollback tests use their own temporary files and no Rust artifacts.
if [[ "$scope" == local && "${OVERLAP_SMOKE_LOCK:-}" == 1 ]]; then
  parallel_checks clippy smoke_lock
else
  clippy
fi
# The tests write the TypeScript definitions of the IPC payloads from the Rust types
# (src-tauri/src/ipc_contract.rs). Here they write to a directory of this run's own, which is
# compared with the committed ui/src/lib/generated and never changes it: a definition no type writes
# any more shows as a difference too. `git diff --no-index` needs no repository, and the files are
# checked out with LF line endings everywhere (.gitattributes).
generated=ui/src/lib/generated
fresh="$(mktemp -d target/ipc-types.XXXXXX)"
trap 'rm -rf "$fresh"' EXIT
# An absolute path, in Windows form under Git Bash: each crate's tests run in its own directory.
TS_RS_EXPORT_DIR="$(pwd -W 2> /dev/null || pwd)/$fresh" stage rust-tests cargo test --workspace
if ! stage generated-types git diff --no-index --stat --exit-code -- "$generated" "$fresh"; then
  echo "$generated is out of date. To rewrite it from the Rust types: rm $generated/*.ts && cargo test --workspace" >&2
  exit 1
fi
ui_checks() {
  if shared_checks; then
    stage ui-check npm --prefix ui run check || return $?
    stage ui-tests npm --prefix ui test || return $?
  fi
  # Vite checks the actual installed bundle and its package paths on each OS.
  stage ui-build npm --prefix ui run build
}
# Windows can run the real lock races alongside the build. Local overlap remains opt-in.
if [[ "$scope" == --ci-windows || ( "$scope" == local && "${OVERLAP_SMOKE_LOCK:-}" == 1 ) ]]; then
  parallel_checks ui_checks windows_lock
else
  ui_checks
  if [[ "$scope" == local ]]; then windows_lock; fi
  if shared_checks; then smoke_lock; fi
fi
if [[ "$scope" == local || "$scope" == --ci-windows ]]; then
  stage windows-waits tests/ui/windows/waits-test.sh
fi
echo "check total ${SECONDS}s" >&2
echo "All checks passed."
