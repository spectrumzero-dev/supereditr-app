#!/usr/bin/env bash
# Runs scripts/ui-smoke-windows.sh against a pretend Proxmox host and test machine, to test how a run
# holds the test machine's lock around rollbacks: a machine slow to start after a rollback, another
# run taking the machine during one, the lock taken over or gone while the tests run, and a backup
# holding the machine locked when it should roll back. Fake ssh handles lock ownership and snapshot
# state here. lock-test.sh covers the real PowerShell file operations and concurrent writers.
set -uo pipefail
ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../../.." && pwd)"
TMP="$(mktemp -d)"
trap 'rm -rf "$TMP"' EXIT
failed=0
check() { if [[ "$2" == "$3" ]]; then echo "ok   $1"; else echo "FAIL $1: got '$2', wanted '$3'"; failed=1; fi; }
contains() { if [[ "$2" == *"$3"* ]]; then echo "ok   $1"; else echo "FAIL $1: '$2' doesn't contain '$3'"; failed=1; fi; }
lacks() { if [[ "$2" != *"$3"* ]]; then echo "ok   $1"; else echo "FAIL $1: '$2' contains '$3'"; failed=1; fi; }

mkdir "$TMP/bin"
# The host's task list, read by the script's Python: no backup and no console open.
cat > "$TMP/bin/python3" << 'EOF'
#!/usr/bin/env bash
cat > /dev/null
echo 0
EOF
# Fetch one passed check and, when requested, a Windows capture log.
cat > "$TMP/bin/scp" << 'EOF'
#!/usr/bin/env bash
dest="${*: -1}"
[[ "$dest" == */setup.exe && -n "${FAKE_UPLOAD_FAIL:-}" ]] && exit 1
if [[ "$dest" == */vm ]]; then
  mkdir -p "$dest"
  printf 'case\tPASS\tcheck\t0\t\n' > "$dest/results.tsv"
  if [[ -n "$FAKE_TIMING" ]]; then
    printf '%s\r\n' "$FAKE_TIMING" "${FAKE_TIMING/owner=other/owner=QuillPoint}" \
      "${FAKE_TIMING/format=13/format=QuillPoint}" "$FAKE_TIMING extra" 'unrelated capture line' > "$dest/capture.log"
  fi
fi
exit 0
EOF
# ssh [-o OPTION | -i FILE]... HOST COMMAND, as the host "pve" or the test machine "win". $FAKE holds
# their state: status (running or stopped), down (connections the machine refuses while it starts),
# lock (the machine's lock file), snap/NAME (snapshots, with the lock they hold), events (rollbacks
# and the tests starting). FAKE_DISK_ONLY=1: a rollback leaves the machine stopped. FAKE_BOOT: the
# connections a started machine refuses. FAKE_INTRUDE=N: after the first rollback another run takes
# the lock, for N lock requests. FAKE_TAKE_AT=N and FAKE_TAKE=gone|HOLDER: the driver's Nth answer
# finds the lock removed or another run's. FAKE_DONE_AT=N: the driver's Nth answer is "done".
# FAKE_BACKUP_AT=N and FAKE_BACKUP=M: from the Nth rollback request on, a backup holds the machine
# locked, and the host refuses the next M rollbacks, as "refused" events; every lock refresh while it
# refuses is a "refresh" event. FAKE_BACKUP_TAKE=gone: the lock is removed when the first is refused.
cat > "$TMP/bin/ssh" << 'EOF'
#!/usr/bin/env bash
while [[ "$1" == -* ]]; do shift 2; done
host="$1" cmd="$2" F="$FAKE"
foreign() { printf 'feedc0de\t%s\t%s\t%s pid 7' "$(date +%s)" "$(date +%s)" "$1" > "$F/lock"; }
count() {
  local n=0
  [[ -f "$F/$1" ]] && read -r n < "$F/$1"
  echo "$((n + 1))" > "$F/$1"
  echo "$((n + 1))"
}
if [[ "$host" == pve ]]; then
  read -r _ action _ name _ <<< "$cmd"
  case "$cmd" in
    "qm status "*) echo "status: $(<"$F/status")" ;;
    "qm start "*)
      [[ "$(<"$F/status")" == stopped ]] || { echo "already running" >&2; exit 1; }
      echo running > "$F/status"
      echo "${FAKE_BOOT:-0}" > "$F/down"
      ;;
    "qm rollback "*)
      [[ "$(count requests)" == "${FAKE_BACKUP_AT:-}" ]] && echo "$FAKE_BACKUP" > "$F/backup"
      left=0
      [[ -f "$F/backup" ]] && read -r left < "$F/backup"
      if ((left > 0)); then
        echo $((left - 1)) > "$F/backup"
        echo refused >> "$F/events"
        [[ "${FAKE_BACKUP_TAKE:-}" == gone && ! -f "$F/refusing" ]] && rm -f "$F/lock"
        touch "$F/refusing"
        echo "VM 100 is locked (backup)" >&2
        exit 255
      fi
      rm -f "$F/refusing"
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
left=0
[[ -f "$F/down" ]] && read -r left < "$F/down"
if ((left > 0)); then echo $((left - 1)) > "$F/down"; exit 255; fi
[[ "$(<"$F/status")" == running ]] || exit 255
case "$cmd" in
  *-EncodedCommand*)
    # Another run that took the lock during the rollback lets go after FAKE_INTRUDE requests.
    if [[ -f "$F/intrude" ]]; then
      read -r n < "$F/intrude"
      n=$((n - 1))
      if ((n > 0)); then echo "$n" > "$F/intrude"; else rm -f "$F/intrude" "$F/lock"; fi
    fi
    script="$(printf '%s' "${cmd##* }" | base64 -d | iconv -f UTF-16LE -t UTF-8)"
    # Read the four quoted inputs on lock_ps's first line. Only the token proves ownership.
    IFS="'" read -r _ action _ path _ token _ holder _ <<< "$script"
    [[ "$path" == 'C:\SmokeWin.lock' && -n "$token" && -n "$holder" ]] || exit 1
    [[ -f "$F/refusing" && "$action" == refresh ]] && echo refresh >> "$F/events"
    owner=""
    if [[ -f "$F/lock" ]]; then
      IFS=$'\t' read -r owner since seen name < "$F/lock"
    fi
    if [[ -n "$owner" && "$owner" != "$token" ]]; then
      case "$action" in
        take) reply=held ;;
        refresh) reply=lost ;;
        release) reply=not-mine ;;
        *) exit 1 ;;
      esac
      printf '%s\t%s\t%s\t%s\n' "$reply" "$name" "$since" "$seen"
    elif [[ "$action" == take ]]; then
      printf '%s\t0\t0\t%s\n' "$token" "$holder" > "$F/lock"
      echo taken
    elif [[ -z "$owner" ]]; then
      echo missing
    elif [[ "$action" == refresh ]]; then
      echo refreshed
    elif [[ "$action" == release ]]; then
      rm -f "$F/lock"
      echo released
    else
      exit 1
    fi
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
  *admin.ps1\ detections*)
    [[ -f "$F/out/results.tsv" ]] && echo "results saved" >> "$F/scan"
    [[ -z "${FAKE_DETECTIONS_FAIL:-}" ]] || { echo "access denied" >&2; exit 1; }
    if [[ -n "${FAKE_DETECTIONS_HANG:-}" ]]; then
      echo "Threat Name: QuillPoint.Early"
      echo "$$" > "$F/hanging"
      exec sleep 600
    fi
    echo "Threat Name: QuillPoint.Test"
    ;;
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
  # Unsetting Bash's SECONDS turns it into an ordinary variable. Only waits advance it.
  # Run the driver in a fresh shell so its exit trap still owns cleanup.
  env PATH="$TMP/bin:$PATH" FAKE="$F" SMOKE_WIN_LOCK_WAIT=60 SMOKE_WIN_LOCK_HOLDER=Rhyan ${env[@]+"${env[@]}"} \
    bash -c 'unset SECONDS; SECONDS=0; sleep() { SECONDS=$((SECONDS + $1)); }; source "$0" "$@"' \
    "$ROOT/scripts/ui-smoke-windows.sh" --vm win --installer "$TMP/setup.exe" --desktop-user Rhyan \
    --proxmox pve --vmid 100 --out "$F/out" "$@" > "$F/said" 2>&1
  rc=$?
  said="$(<"$F/said")"
  events="$(paste -sd ';' "$F/events" 2> /dev/null | sed 's/;/; /g')"
}
lock_left() { [[ -f "$F/lock" ]] && cut -f4 "$F/lock" | sed 's/ pid .*//'; }

# The job log keeps only bounded clipboard timings from the Windows capture log.
timing='123.456 clipboard timeout: owner=other format=13 opened_ms=2 reading_ms=- waited_ms=500 stop_ms=4'
smoke plain FAKE_TIMING="$timing" -- --from-snapshot clean
check "one complete timing survives Windows line endings" "$(grep 'clipboard timeout:' "$F/said")" "$timing"
lacks "and unrelated capture lines stay private" "$said" "unrelated capture line"
check "a run from a snapshot passes" "$rc" 0
check "and rolls back before and after the tests" "$events" "rollback clean; tests; rollback clean"
check "and leaves no lock" "$(lock_left)" ""

contains "and says what the antivirus found" "$said" "Threat Name: QuillPoint.Test"
check "and saves it" "$(cat "$F/out/antivirus.txt")" "Threat Name: QuillPoint.Test"

# The antivirus's record can't be read: the run says so, and its result stays the tests'.
smoke no-detections FAKE_DETECTIONS_FAIL=1 -- --from-snapshot clean
check "a run that can't read the antivirus's record keeps its result" "$rc" 0
contains "and says why" "$(cat "$F/out/antivirus.txt")" "access denied"
contains "and that it's not the whole record" "$(cat "$F/out/antivirus.txt")" "Couldn't read all that Windows' antivirus found"

# The antivirus's scan hangs after the tests: the run ends it, with the results already saved, and
# still rolls back holding its lock.
smoke scan-hangs FAKE_DETECTIONS_HANG=1 SMOKE_WIN_SCAN_LIMIT=1 -- --from-snapshot clean
check "a run whose antivirus scan hangs keeps its result" "$rc" 0
check "which was saved before the scan" "$(cat "$F/scan")" "results saved"
contains "and what the antivirus had said by then" "$(cat "$F/out/antivirus.txt")" "Threat Name: QuillPoint.Early"
contains "and says the scan didn't end" "$said" "no answer in 1 s"
check "and rolls back" "$events" "rollback clean; tests; rollback clean"
check "and leaves no lock" "$(lock_left)" ""
# A container without an init process keeps an ended process listed, as a zombie (Z).
check "and no connection open" "$(ps -o stat= -p "$(<"$F/hanging")" | grep -v '^ *Z')" ""

# The antivirus refuses the installer as it is copied: the run fails, with what the antivirus found.
smoke upload-refused FAKE_UPLOAD_FAIL=1 -- --from-snapshot clean
check "a run that can't copy the installer fails" "$rc" 1
check "and saves what the antivirus found" "$(cat "$F/out/antivirus.txt")" "Threat Name: QuillPoint.Test"
check "and runs no tests, and rolls back" "$events" "rollback clean; rollback clean"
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

# A backup that starts during the run holds the machine locked, and the host refuses the closing
# rollback until it ends: the run waits, marking its lock held, and rolls back once it can.
smoke backup-ends FAKE_BACKUP_AT=2 FAKE_BACKUP=2 -- --from-snapshot clean
check "a run whose closing rollback waits for a backup passes" "$rc" 0
check "and marks its lock held while it waits, then rolls back" "$events" "rollback clean; tests; refused; refresh; refused; refresh; rollback clean"
contains "and says why it waits" "$said" "while a backup holds VM 100 locked"
check "and leaves no lock" "$(lock_left)" ""

# The opening rollback goes the same way.
smoke backup-at-start FAKE_BACKUP_AT=1 FAKE_BACKUP=1 -- --from-snapshot clean
check "a run whose opening rollback waits for a backup passes" "$rc" 0
check "and runs the tests once it has rolled back" "$events" "refused; refresh; rollback clean; tests; rollback clean"

# A backup that outlasts the wait: the run fails, naming the backup's lock.
smoke backup-stays FAKE_BACKUP_AT=2 FAKE_BACKUP=1000 SMOKE_WIN_ROLLBACK_WAIT=120 -- --from-snapshot clean
check "a run whose closing rollback a backup blocks too long fails" "$rc" 1
contains "and names the backup's lock" "$said" "VM 100 is still locked by a backup"
contains "and says the machine wasn't rolled back" "$said" "The rollback to clean failed"
check "and refreshes once per minute until the two-minute deadline" "$events" "rollback clean; tests; refused; refresh; refused; refresh; refused"

# The lock gone while the run waits for a backup: the run stops there, without rolling back.
smoke backup-gone FAKE_BACKUP_AT=2 FAKE_BACKUP=5 FAKE_BACKUP_TAKE=gone -- --from-snapshot clean
check "a run whose lock goes while it waits for a backup fails" "$rc" 1
contains "and says so" "$said" "This run's lock is gone from the test machine"
check "and stops waiting without rolling back" "$events" "rollback clean; tests; refused; refresh"

if [[ "$failed" == 0 ]]; then
  echo "smoke-lock-test: all passed"
else
  echo "smoke-lock-test: failed; what the last run said:"
  cat "$F/said"
  exit 1
fi
