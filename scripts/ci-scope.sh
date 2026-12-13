#!/usr/bin/env bash
# Decides whether a pull request changes documentation only, for CI's scope job. Reads the changed
# paths on standard input, one per line, and prints docs_only=true when every one is a Markdown file
# at the repository root or under docs/, and docs_only=false otherwise, including for an empty list.
#
# Markdown elsewhere doesn't count, because some of it is read by tests and builds:
# packaging/omarchy/README.md and tests/ui/composers/licenses/, for example.
set -euo pipefail
paths=0
docs_only=true
while IFS= read -r path || [[ -n "$path" ]]; do
  [[ -n "$path" ]] || continue
  paths=$((paths + 1))
  if [[ ! "$path" =~ ^([^/]+|docs/.+)\.md$ ]]; then
    docs_only=false
  fi
done
if (( paths == 0 )); then docs_only=false; fi
echo "docs_only=$docs_only"
