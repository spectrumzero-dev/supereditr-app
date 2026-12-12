#!/usr/bin/env bash
# Tests the Windows smoke tests' lock (tests/ui/windows/lock.sh and lock.ps1) against a lock file in
# a temporary folder on this computer, with PowerShell standing in for the test machine's: taking it,
# waiting for it and giving up with the holder's name, taking over a stale one, refreshing it (and
# finding it taken, gone, or the machine silent), releasing it, taking it again after a rollback, a
# lock file that can't be created, and runs racing to take it. Runs where PowerShell is installed
# (Windows PowerShell or pwsh), so on Windows by scripts/check.sh, and says it skipped otherwise.
set -uo pipefail
HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
PS="$(command -v powershell || command -v pwsh)" || { echo "lock-test: no PowerShell here, skipped"; exit 0; }
TMP="$(mktemp -d)"
trap 'rm -rf "$TMP"' EXIT
failed=0
check() { if [[ "$2" == "$3" ]]; then echo "ok   $1"; else echo "FAIL $1: got '$2', wanted '$3'"; failed=1; fi; }
contains() { if [[ "$2" == *"$3"* ]]; then echo "ok   $1"; else echo "FAIL $1: '$2' doesn't contain '$3'"; failed=1; fi; }
say() { printf '%s\n' "$*" >&2; }
# The test machine: this computer's PowerShell, given the command the script would send over SSH.
# UNREACHABLE=1 makes it answer like SSH that couldn't connect, and so does each of the next N
# connections after `down N` (a machine still starting).
vm() {
  [[ "${UNREACHABLE:-0}" == 1 ]] && return 255
  local left=0
  [[ -f "$TMP/down" ]] && read -r left < "$TMP/down"
  ((left > 0)) && { echo $((left - 1)) > "$TMP/down"; return 255; }
  "$PS" -NoProfile -NonInteractive -EncodedCommand "${1##* }" | tr -d '\r'
}
# shellcheck source=tests/ui/windows/lock.sh
source "$HERE/lock.sh"
# Unsetting SECONDS removes Bash's real clock. Polling advances both the wait
# deadline and the timestamps sent to PowerShell without sleeping.
unset SECONDS
SECONDS=0
sleep() { SECONDS=$((SECONDS + $1)); }
lock_now() { echo $((1700000000 + SECONDS)); }
LOCK_POLL=1
lockfile() { local p="$TMP/$1.lock"; command -v cygpath > /dev/null && p="$(cygpath -w "$p")"; printf '%s' "$p"; }
# run HOLDER COMMAND...: runs the commands as another run, in a subshell with its own token.
run() {
  local holder="$1"
  shift
  (LOCK_TOKEN="$(od -An -N8 -tx1 /dev/urandom | tr -d ' \n')" LOCK_HOLDER="$holder" LOCK_HELD=0; "$@")
}

LOCK_PATH="$(lockfile basic)"
check "a free lock is taken" "$(lock_ps take)" taken
check "taking it again keeps it" "$(lock_ps take)" taken
contains "another run finds it held and named" "$(run Rhyan lock_ps take)" "held	$LOCK_HOLDER	"
check "the holder refreshes it" "$(lock_ps refresh)" refreshed
contains "another run's refresh finds it lost" "$(run Rhyan lock_ps refresh)" "lost	$LOCK_HOLDER	"
contains "another run can't release it" "$(run Rhyan lock_ps release)" "not-mine	$LOCK_HOLDER	"
check "another run's release leaves it" "$([[ -f "$TMP/basic.lock" ]] && echo there)" there
check "the holder releases it" "$(lock_ps release)" released
check "releasing removes the file" "$([[ -f "$TMP/basic.lock" ]] && echo there)" ""
check "a missing lock's release" "$(lock_ps release)" missing

# Waiting gives up after SMOKE_WIN_LOCK_WAIT, with the holder's name.
LOCK_PATH="$(lockfile wait)"
run "Brynlee at QuillPoint" lock_ps take > /dev/null
start=$SECONDS
LOCK_WAIT=3 lock_wait 2> "$TMP/said"
rc=$?
out="$(<"$TMP/said")"
check "waiting on a held lock fails" "$rc" 1
contains "and names the holder" "$out" "still in use by Brynlee at QuillPoint, who took it 0 min ago"
check "at the three-second deadline" "$((SECONDS - start))" 3

# A waiter gets the lock once its holder releases it.
LOCK_PATH="$(lockfile handover)"
# Release with the other owner's token on the first poll. Keep this sleep override
# local to the waiter. The races below still run eight real processes at once.
LOCK_TOKEN=feedc0de LOCK_HOLDER=Kyndal lock_ps take > /dev/null
out="$(
  sleep() {
    SECONDS=$((SECONDS + $1))
    LOCK_TOKEN=feedc0de lock_ps release > /dev/null
  }
  LOCK_WAIT=20 lock_wait 2>&1
)"
rc=$?
check "a waiter takes the lock once it's released" "$rc" 0
contains "and said whom it waited for" "$out" "Waiting for the test machine: in use by Kyndal"
check "and holds it" "$(lock_ps refresh)" refreshed

# A lock its holder stopped marking is taken over, and that is said.
LOCK_PATH="$(lockfile stale)"
# take_at AGE: takes the lock as if AGE seconds ago.
take_at() { SECONDS=$((SECONDS - $1)); lock_ps take; }
run Rhyan take_at 1000 > /dev/null
check "a stale lock isn't taken over early" "$(LOCK_STALE=2000 lock_ps take | cut -f1)" held
out="$(LOCK_STALE=900 lock_wait 2>&1)"
check "a stale lock is taken over" "$?" 0
contains "and says whose it was" "$out" "Took the test machine's lock over from Rhyan, who took it 16 min ago and was last heard from 100"
check "the new holder holds it" "$(lock_ps refresh)" refreshed
held_refresh() { LOCK_HELD=1; lock_refresh; }
out="$(run Rhyan held_refresh 2>&1)"
check "the old holder's refresh fails" "$?" 1
contains "and says who took it" "$out" "This run lost the test machine's lock to $LOCK_HOLDER"

# A lock gone from the test machine (a run that took it over has ended, or someone rolled the machine
# back) is no longer this run's: the refresh fails, so the run stops without rolling back.
LOCK_PATH="$(lockfile gone)"
lock_ps take > /dev/null
rm -f "$TMP/gone.lock"
LOCK_HELD=1
lock_refresh 2> "$TMP/said"
check "a refresh that finds the lock gone fails" "$?" 1
contains "and says so" "$(<"$TMP/said")" "This run's lock is gone from the test machine"
check "and the run no longer holds it" "$LOCK_HELD" 0
check "and nothing put it back" "$([[ -f "$TMP/gone.lock" ]] && echo there)" ""

# A test machine that doesn't answer a refresh: the run keeps going while nobody could have taken the
# lock over yet, and stops once someone could have.
LOCK_PATH="$(lockfile quiet)"
lock_ps take > /dev/null
LOCK_HELD=1 LOCK_MARKED=$SECONDS
UNREACHABLE=1 lock_refresh 2> /dev/null
check "an unanswered refresh soon after marking keeps the lock" "$?" 0
LOCK_HELD=1 LOCK_MARKED=$((SECONDS - 700))
out="$(UNREACHABLE=1 lock_refresh 2>&1)"
check "an unanswered refresh after nearly LOCK_STALE fails" "$?" 1
contains "and says why" "$out" "Couldn't mark the test machine's lock held for 11 min"
LOCK_HELD=1
lock_release

# After a rollback: a machine still starting is waited for, not taken for another run.
LOCK_PATH="$(lockfile retake)"
echo 3 > "$TMP/down"
out="$(lock_retake 2>&1; echo "rc $?")"
check "retaking the lock waits while the machine starts" "${out##*rc }" 0
check "and takes it" "$(lock_ps refresh)" refreshed
check "and says nothing of another run" "${out%rc *}" ""
lock_ps release > /dev/null
run Brynlee lock_ps take > /dev/null
out="$(lock_retake 2>&1; echo "rc $?|$LOCK_OTHER")"
check "retaking a lock another run took fails" "${out%%|*}" "rc 1"
contains "and names that run" "$out" "|Brynlee, who took it"
out="$(UNREACHABLE=1 LOCK_WAIT=2 lock_retake 2>&1; echo "rc $?")"
check "retaking from a machine that never answers fails" "${out##*rc }" 2
contains "and says so" "$out" "Couldn't reach the test machine to take its lock again"

# A test machine that can't create the lock file at all fails at once, with the reason, instead of
# waiting as if another run held it.
LOCK_PATH="$(lockfile no-such-folder/x)"
start=$SECONDS
LOCK_WAIT=60 lock_wait 2> "$TMP/said"
check "a lock file that can't be created fails the wait" "$?" 1
out="$(<"$TMP/said")"
check "without polling" "$((SECONDS - start))" 0
contains "and says why" "$out" "couldn't create its lock file"

# A lock file whose writer stopped before writing to it.
LOCK_PATH="$(lockfile empty)"
: > "$TMP/empty.lock"
contains "an empty lock is taken over" "$(lock_ps take)" "took-over	a run that stopped before writing its name"

# A test machine that doesn't answer.
LOCK_PATH="$(lockfile unreachable)"
out="$(UNREACHABLE=1 LOCK_WAIT=2 lock_wait 2>&1)"
check "an unreachable test machine fails the wait" "$?" 1
contains "and says so" "$out" "Couldn't reach the test machine"

# Eight runs at once: exactly one takes a free lock, and exactly one takes over a stale one.
race() {
  local expected=$1 i reply winners=0
  local -a pids
  for i in {1..8}; do
    run "racer $i" lock_ps take > "$TMP/racer.$i" &
    pids[$i]=$!
  done
  # Check each result separately. Counting only the replies can hide a crashed racer.
  for i in "${!pids[@]}"; do
    if ! wait "${pids[$i]}"; then
      echo "FAIL racer $i exited unsuccessfully"
      failed=1
      continue
    fi
    reply="$(<"$TMP/racer.$i")"
    case "${reply%%$'\t'*}" in
      "$expected") winners=$((winners + 1)) ;;
      held|retry) ;;
      *) echo "FAIL racer $i returned '$reply'"; failed=1 ;;
    esac
  done
  check "eight runs racing for a lock: exactly one $expected" "$winners" 1
}
LOCK_PATH="$(lockfile race)"
race taken
LOCK_PATH="$(lockfile race-stale)"
run Rhyan take_at 5000 > /dev/null
race took-over

# shellcheck disable=SC2015
[[ "$failed" == 0 ]] && echo "lock-test: all passed" || { echo "lock-test: failed"; exit 1; }
