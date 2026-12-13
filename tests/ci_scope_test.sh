#!/usr/bin/env bash
# Tests scripts/ci-scope.sh: only a pull request whose every changed path is Markdown at the
# repository root or under docs/ counts as documentation only. Run by scripts/check.sh.
set -uo pipefail
HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
failed=0
check() { if [[ "$2" == "$3" ]]; then echo "ok   $1"; else echo "FAIL $1: got '$2', wanted '$3'"; failed=1; fi; }
scope() { printf '%s' "$1" | "$HERE/../scripts/ci-scope.sh"; }

check "root Markdown is documentation" "$(scope $'README.md\nAGENTS.md\n')" docs_only=true
check "Markdown under docs/ is documentation" "$(scope $'docs/testing.md\ndocs/deep/er/notes.md\n')" docs_only=true
check "a non-ASCII Markdown name is documentation" "$(scope $'docs/café.md\n')" docs_only=true
check "a last line without a newline counts" "$(scope 'README.md')" docs_only=true
check "code beside documentation runs the checks" "$(scope $'README.md\nsrc-tauri/src/lib.rs\n')" docs_only=false
check "a last code line without a newline counts" "$(scope $'README.md\nscripts/check.sh')" docs_only=false
check "Markdown a test reads runs the checks" "$(scope $'packaging/omarchy/README.md\n')" docs_only=false
check "Markdown a build reads runs the checks" "$(scope $'tests/ui/composers/licenses/slate.md\n')" docs_only=false
check "an image under docs/ runs the checks" "$(scope $'docs/panel.png\n')" docs_only=false
check "a workflow runs the checks" "$(scope $'.github/workflows/ci.yml\n')" docs_only=false
check "a root file that only ends in md runs the checks" "$(scope $'notmd\n')" docs_only=false
check "a folder named like a Markdown file runs the checks" "$(scope $'notes.md/build.rs\n')" docs_only=false
check "a name Windows cannot check out runs the checks" "$(scope $'docs/Setup: Windows.md\n')" docs_only=false
check "a part ending in a dot runs the checks" "$(scope $'docs/notes./a.md\n')" docs_only=false
check "a Windows device name runs the checks" "$(scope $'docs/nul.md\n')" docs_only=false
check "a name with spaces and dots inside is documentation" "$(scope $'docs/v1.2 release notes.md\n')" docs_only=true
check "no changed paths run the checks" "$(scope '')" docs_only=false

exit "$failed"
