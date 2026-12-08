#!/usr/bin/env bash
# Runs scripts/ui-smoke-windows.sh against a pretend Proxmox host and test machine, to test how a run
# holds the test machine's lock around rollbacks: a machine slow to start after a rollback, another
# run taking the machine during one, and the lock taken over or gone while the tests run. Stand-ins
# for ssh and scp answer as the host and the machine would; the machine's lock is a file in a
# temporary folder, changed by tests/ui/windows/lock.ps1 run by this computer's PowerShell. Every
# wait is 50 times shorter. Runs where PowerShell is installed (Windows PowerShell or pwsh), so on
# Windows by scripts/check.sh, and says it skipped otherwise.
set -uo pipefail
ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../../.." && pwd)"
PS="$(command -v powershell || command -v pwsh)" || { echo "smoke-lock-test: no PowerShell here, skipped"; exit 0; }
TMP="$(mktemp -d)"
trap 'rm -rf "$TMP"' EXIT
failed=0
check() { if [[ "$2" == "$3" ]]; then echo "ok   $1"; else echo "FAIL $1: got '$2', wanted '$3'"; failed=1; fi; }
contains() { if [[ "$2" == *"$3"* ]]; then echo "ok   $1"; else echo "FAIL $1: '$2' doesn't contain '$3'"; failed=1; fi; }
lacks() { if [[ "$2" != *"$3"* ]]; then echo "ok   $1"; else echo "FAIL $1: '$2' contains '$3'"; failed=1; fi; }

mkdir "$TMP/bin"
export PS REAL_SLEEP
REAL_SLEEP="$(command -v sleep)"
# Every wait, 50 times shorter.
cat > "$TMP/bin/sleep" << 'EOF'
#!/usr/bin/env bash
exec "$REAL_SLEEP" "$(awk -v s="$1" 'BEGIN { printf "%.2f", s / 50 }')"
EOF
# The host's task list, read by the script's Python: no backup and no console open.
cat > "$TMP/bin/python3" << 'EOF'
#!/usr/bin/env bash
cat > /dev/null
echo 0
EOF
# Copies nothing, but fetching the results brings back one passed check.
cat > "$TMP/bin/scp" << 'EOF'
#!/usr/bin/env bash
dest="${*: -1}"
[[ "$dest" == */vm ]] && mkdir -p "$dest" && printf 'case\tPASS\tcheck\t0\t\n' > "$dest/results.tsv"
exit 0
EOF
# ssh [-o OPTION | -i FILE]... HOST COMMAND, as the host "pve" or the test machine "win". $FAKE holds
# their state: status (running or stopped), down (connections the machine refuses while it starts),
# lock (the machine's lock file), snap/NAME (snapshots, with the lock they hold), events (rollbacks
# and the tests starting). FAKE_DISK_ONLY=1: a rollback leaves the machine stopped. FAKE_BOOT: the
# connections a started machine refuses. FAKE_INTRUDE=N: after the first rollback another run takes
# the lock, for N lock requests. FAKE_TAKE_AT=N and FAKE_TAKE=gone|HOLDER: the driver's Nth answer
# finds the lock removed or another run's. FAKE_DONE_AT=N: the driver's Nth answer is "done".
cat > "$TMP/bin/ssh" << 'EOF'
#!/usr/bin/env bash
while [[ "$1" == -* ]]; do shift 2; done
host="$1" cmd="$2" F="$FAKE"
winpath() { if command -v cygpath > /dev/null; then cygpath -w "$1"; else printf '%s' "$1"; fi; }
foreign() { printf 'feedc0de\t%s\t%s\t%s pid 7' "$(date +%s)" "$(date +%s)" "$1" > "$F/lock"; }
count() { local n; n=$(($(cat "$F/$1" 2> /dev/null || echo 0) + 1)); echo "$n" > "$F/$1"; echo "$n"; }
if [[ "$host" == pve ]]; then
  read -r _ action _ name _ <<< "$cmd"
  case "$cmd" in
    "qm status "*) echo "status: $(cat "$F/status")" ;;
    "qm start "*)
      [[ "$(cat "$F/status")" == stopped ]] || { echo "already running" >&2; exit 1; }
      echo running > "$F/status"
      echo "${FAKE_BOOT:-0}" > "$F/down"
      ;;
    "qm rollback "*)
      n="$(count rollbacks)"
      ((n <= 5)) || { echo "fake host: too many rollbacks" >&2; exit 1; }
      echo "rollback $name" >> "$F/events"
      rm -f "$F/lock"
      [[ -f "$F/snap/$name/lock" ]] && cp "$F/snap/$name/lock" "$F/lock"
      if [[ "${FAKE_DISK_ONLY:-0}" == 1 ]]; then echo stopped > "$F/status"; else echo running > "$F/status"; fi
      if [[ "$n" == 1 && -n "${FAKE_INTRUDE:-}" ]]; then foreign Brynlee; echo "$FAKE_INTRUDE" > "$F/intrude"; fi
      ;;
    "qm snapshot "*) mkdir -p "$F/snap/$name" && { [[ ! -f "$F/lock" ]] || cp "$F/lock" "$F/snap/$name/lock"; } ;;
    "qm delsnapshot "*) rm -rf "${F:?}/snap/$name" ;;
    "qm listsnapshot "*)
      echo '`-> clean 2026-01-01 00:00:00 a clean machine'
      for s in "$F"/snap/*; do [[ -d "$s" ]] && echo "\`-> ${s##*/} 2026-01-01 00:00:00 a checkpoint"; done
      ;;
    "qm config "*) echo "name: test-machine" ;;
    "pvesh get "*) echo "[]" ;;
    *) echo "fake host: unknown command $cmd" >&2; exit 1 ;;
  esac
  exit 0
fi
left="$(cat "$F/down" 2> /dev/null || echo 0)"
if ((left > 0)); then echo $((left - 1)) > "$F/down"; exit 255; fi
[[ "$(cat "$F/status")" == running ]] || exit 255
case "$cmd" in
  *-EncodedCommand*)
    # Another run that took the lock during the rollback lets go after FAKE_INTRUDE requests.
    if [[ -f "$F/intrude" ]]; then
      n=$(($(cat "$F/intrude") - 1))
      if ((n > 0)); then echo "$n" > "$F/intrude"; else rm -f "$F/intrude" "$F/lock"; fi
    fi
    script="$(printf '%s' "${cmd##* }" | base64 -d | iconv -f UTF-16LE -t UTF-8)"
    old='C:\SmokeWin.lock' new="$(winpath "$F/lock")"
    # The path appears once. Split around it: a replacement in ${script//...} treats quotes and
    # backslashes differently from one bash version to the next.
    script="${script%%"$old"*}$new${script#*"$old"}"
    "$PS" -NoProfile -NonInteractive -EncodedCommand "$(printf '%s' "$script" | iconv -f UTF-8 -t UTF-16LE | base64 | tr -d '\n')"
    ;;
  *admin.ps1\ state*)
    n="$(count states)"
    if [[ "$n" == "${FAKE_TAKE_AT:-}" ]]; then
      if [[ "$FAKE_TAKE" == gone ]]; then rm -f "$F/lock"; else foreign "$FAKE_TAKE"; fi
    fi
    if ((n >= ${FAKE_DONE_AT:-1})); then echo done; else echo running; fi
    ;;
  *admin.ps1\ start*) echo "tests" >> "$F/events" ;;
  *admin.ps1\ session*) echo yes ;;
  *admin.ps1*) echo ok ;;
esac
exit 0
EOF
chmod +x "$TMP/bin/"*
: > "$TMP/setup.exe"

# smoke NAME [VAR=VALUE]... -- [OPTION]...: one run of the script against a fresh pretend host and
# machine (running, no lock), with the fake's settings and the script's options. Sets rc, said (what
# the run said), events (rollbacks and tests, one per line, joined with "; ") and F.
smoke() {
  local name="$1"
  shift
  local -a env=()
  while [[ "$1" != -- ]]; do env+=("$1"); shift; done
  shift
  F="$TMP/$name"
  mkdir -p "$F/snap"
  echo running > "$F/status"
  env PATH="$TMP/bin:$PATH" FAKE="$F" SMOKE_WIN_LOCK_WAIT=60 SMOKE_WIN_LOCK_HOLDER=Rhyan ${env[@]+"${env[@]}"} \
    "$ROOT/scripts/ui-smoke-windows.sh" --vm win --installer "$TMP/setup.exe" --desktop-user Rhyan \
    --proxmox pve --vmid 100 --out "$F/out" "$@" > "$F/said" 2>&1
  rc=$?
  said="$(cat "$F/said")"
  events="$(paste -sd ';' "$F/events" 2> /dev/null | sed 's/;/; /g')"
}
lock_left() { [[ -f "$F/lock" ]] && cut -f4 "$F/lock" | sed 's/ pid .*//'; }

smoke plain -- --from-snapshot clean
check "a run from a snapshot passes" "$rc" 0
check "and rolls back before and after the tests" "$events" "rollback clean; tests; rollback clean"
check "and leaves no lock" "$(lock_left)" ""

# A snapshot without memory: the machine starts after the rollback and doesn't answer for a while.
# That is no other run: the run waits for it and goes on, without rolling back again.
smoke slow-start FAKE_DISK_ONLY=1 FAKE_BOOT=10 -- --from-snapshot clean
check "a machine slow to start after the rollback is waited for" "$rc" 0
check "and not rolled back again" "$events" "rollback clean; tests; rollback clean"
lacks "and isn't blamed on another run" "$said" "Another run took"

# Another run takes the lock during the rollback: the run waits for it, then rolls back again.
smoke intruder FAKE_INTRUDE=3 -- --from-snapshot clean
check "a run whose machine was taken during the rollback still passes" "$rc" 0
contains "and says who took it" "$said" "Another run took the test machine while it rolled back: Brynlee pid 7"
check "and rolls back again once that run is done" "$events" "rollback clean; rollback clean; tests; rollback clean"

# The lock gone while the tests run (a run that took it over has ended, or someone rolled the
# machine back): the run stops at its next refresh and leaves the machine as it is.
smoke gone FAKE_TAKE_AT=3 FAKE_TAKE=gone FAKE_DONE_AT=30 -- --from-snapshot clean
check "a run whose lock is gone fails" "$rc" 1
contains "and says so" "$said" "This run's lock is gone from the test machine"
check "and doesn't roll the machine back" "$events" "rollback clean; tests"

# Another run's lock while the tests run: the same, and that run's lock stays.
smoke lost FAKE_TAKE_AT=3 FAKE_TAKE=Kyndal FAKE_DONE_AT=30 -- --from-snapshot clean
check "a run that lost its lock fails" "$rc" 1
contains "and says to whom" "$said" "This run lost the test machine's lock to Kyndal pid 7"
check "and doesn't roll the machine back" "$events" "rollback clean; tests"
check "and leaves that run's lock" "$(lock_left)" Kyndal

# The lock gone just as the tests end, before any refresh: the rollback at the end checks it first.
smoke gone-at-end FAKE_TAKE_AT=1 FAKE_TAKE=gone -- --from-snapshot clean
check "a run whose lock is gone at the end fails" "$rc" 1
contains "and says so" "$said" "This run's lock is gone from the test machine"
check "and doesn't roll the machine back" "$events" "rollback clean; tests"

# A checkpoint holds this run's lock: rolling back to it keeps the lock this run's, and the
# checkpoint and the lock are gone at the end.
smoke checkpoint -- --checkpoint
check "a run with a checkpoint passes" "$rc" 0
contains "and rolls back to it" "$events" "tests; rollback smoke-"
check "and deletes it" "$(ls "$F/snap")" ""
check "and leaves no lock" "$(lock_left)" ""

if [[ "$failed" == 0 ]]; then
  echo "smoke-lock-test: all passed"
else
  echo "smoke-lock-test: failed; what the last run said:"
  cat "$F/said"
  exit 1
fi
