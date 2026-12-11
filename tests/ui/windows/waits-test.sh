#!/usr/bin/env bash
# Runs waits-test.ps1, which tests how the Windows smoke tests wait (tests/ui/windows/waits.ps1) and
# that their scripts parse. Runs where PowerShell is installed (Windows PowerShell or pwsh), so on
# Windows by scripts/check.sh, and says it skipped otherwise.
set -uo pipefail
HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
PS="$(command -v powershell || command -v pwsh)" || { echo "waits-test: no PowerShell here, skipped"; exit 0; }
test="$HERE/waits-test.ps1"
command -v cygpath > /dev/null && test="$(cygpath -w "$test")"
exec "$PS" -NoProfile -NonInteractive -ExecutionPolicy Bypass -File "$test"
