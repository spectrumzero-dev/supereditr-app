#!/usr/bin/env bash
# Checks that ui/src/settings/third-party-notices.json is what scripts/third-party-notices.py writes
# from the current Cargo.lock, ui/package-lock.json and rust-toolchain.toml. Run by scripts/check.sh,
# and on its own by CI's notices job.
#
# With REGENERATE_NOTICES set, it rewrites the file instead and warns that it did. CI sets it in the
# check jobs of Dependabot's pull requests, which change the lockfiles but never this file, so the
# build and tests there show their own result against the notices the update needs. CI's notices job
# never sets it, so an out-of-date file still fails that pull request.
set -euo pipefail
# Only the platform jobs set this. The required notices job compares the committed file.
if [[ "${NOTICES_CHECKED_SEPARATELY:-}" == 1 && -z "${REGENERATE_NOTICES:-}" ]]; then
  echo "Checking the committed file in the separate notices job."
  exit 0
fi
ROOT="$(cd "$(dirname "$0")/.." && pwd)"
cd "$ROOT"
[ -d ui/node_modules ] || npm --prefix ui ci
# The Windows runner exposes Python as python.exe in Git Bash.
python=python3
if [[ "$(uname)" == MINGW* ]]; then
  python=python
fi
notices=ui/src/settings/third-party-notices.json
if [[ -n "${REGENERATE_NOTICES:-}" ]]; then
  before="$(git hash-object "$notices")"
  "$python" -I scripts/third-party-notices.py
  if [[ "$(git hash-object "$notices")" != "$before" ]]; then
    message="Rewrote $notices for this run only; the committed file is out of date (see CI's notices job)."
    if [[ -n "${GITHUB_ACTIONS:-}" ]]; then echo "::warning file=$notices::$message"; else echo "$message" >&2; fi
  fi
  exit 0
fi
mkdir -p target
fresh="$(mktemp -d target/third-party-notices.XXXXXX)"
trap 'rm -rf "$fresh"' EXIT
"$python" -I scripts/third-party-notices.py --output "$fresh/third-party-notices.json"
if ! git diff --no-index --stat --exit-code -- "$notices" "$fresh/third-party-notices.json"; then
  echo "$notices is out of date. Run npm --prefix ui ci, then $python -I scripts/third-party-notices.py, and commit the file." >&2
  exit 1
fi
