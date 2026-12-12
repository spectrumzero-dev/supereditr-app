#!/usr/bin/env bash
# Tests scripts/check-notices.sh in a temporary folder, with a stand-in for the generator that writes
# a fixed file: a current file passes, an out-of-date one fails and is left alone, and with
# REGENERATE_NOTICES set an out-of-date one is rewritten with a warning and the check passes. Run by
# scripts/check.sh.
set -uo pipefail
# The caller may be a run that regenerates; each case here sets its own mode.
unset REGENERATE_NOTICES NOTICES_CHECKED_SEPARATELY
HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
TMP="$(mktemp -d)"
trap 'rm -rf "$TMP"' EXIT
failed=0
check() { if [[ "$2" == "$3" ]]; then echo "ok   $1"; else echo "FAIL $1: got '$2', wanted '$3'"; failed=1; fi; }
contains() { if [[ "$2" == *"$3"* ]]; then echo "ok   $1"; else echo "FAIL $1: '$2' doesn't contain '$3'"; failed=1; fi; }

mkdir -p "$TMP/scripts" "$TMP/ui/node_modules" "$TMP/ui/src/settings"
cp "$HERE/../scripts/check-notices.sh" "$TMP/scripts/"
cat > "$TMP/scripts/third-party-notices.py" <<'PY'
import argparse
from pathlib import Path
parser = argparse.ArgumentParser()
parser.add_argument("--output", type=Path, default=Path(__file__).resolve().parent.parent / "ui/src/settings/third-party-notices.json")
parser.parse_args().output.write_bytes(b'{"current": true}\n')
PY
notices="$TMP/ui/src/settings/third-party-notices.json"
run() { (unset GITHUB_ACTIONS; "$TMP/scripts/check-notices.sh" 2>&1); }

printf '{"current": true}\n' > "$notices"
out="$(run)"; check "a current file passes" "$?" 0

printf '{"current": false}\n' > "$notices"
out="$(run)"; status=$?
check "an out-of-date file fails" "$status" 1
contains "and says how to fix it" "$out" "third-party-notices.json is out of date"
check "and is left as it was" "$(cat "$notices")" '{"current": false}'
check "and leaves no temporary files" "$(ls "$TMP/target")" ""

out="$(NOTICES_CHECKED_SEPARATELY=1 run)"; status=$?
check "a platform job leaves the comparison to the notices job" "$status" 0
check "and keeps the committed file" "$(cat "$notices")" '{"current": false}'

out="$(NOTICES_CHECKED_SEPARATELY=1 REGENERATE_NOTICES=1 run)"; status=$?
check "REGENERATE_NOTICES passes an out-of-date file" "$status" 0
check "and rewrites it" "$(cat "$notices")" '{"current": true}'
contains "and warns" "$out" "the committed file is out of date"

out="$(REGENERATE_NOTICES=1 run)"
check "REGENERATE_NOTICES says nothing when the file was current" "$out" ""

exit "$failed"
