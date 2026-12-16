#!/usr/bin/env bash
# Runs the Windows UI smoke tests against a Windows test machine, from another computer (the
# controller) that reaches it over SSH as an administrator.
#
# The test machine must be a disposable test machine, never anyone's own computer: the tests turn
# Smart App Control off, install and remove SuperEditr, lock the desktop user's session and connect
# it again through SYSTEM tasks (which skips its password), and can change its display scale and
# restart it.
#
# The tests themselves run on the test machine, inside the signed-in desktop user's session
# (tests/ui/windows): they install SuperEditr from the given installer, then review text in Notepad, Edge, Chrome and Windows Terminal with the
# review shortcut, Alt+Enter, Tab, Space, digits, / and Esc, and look at Settings with no AI and with
# a signed-out Claude Code. A double press starts a review, and a keyboard hook Windows removed is
# installed again. Then the races: two identical sentences, the focus moving and the user
# copying while a fix is applied, a paste the app acts on late, and an app that keeps hanging; the
# session locked with the panel open; and WebView2's processes stopping under SuperEditr. No AI
# account and no sign-in is used: reviews come from the built-in rule-based checker. Not covered:
# Word (it needs a licence) and Firefox.
#
#   scripts/ui-smoke-windows.sh --vm USER@HOST --installer FILE --desktop-user NAME [options]
#   scripts/ui-smoke-windows.sh --vm USER@HOST --prepare --desktop-user NAME [options]
#
# For example, against a Proxmox virtual machine with a snapshot prepared for the tests:
#
#   scripts/ui-smoke-windows.sh --vm admin@windows-test --proxmox root@proxmox --vmid 100 \
#     --from-snapshot prepared --desktop-user tests --installer SuperEditr_0.1.7_x64-setup.exe
#
#   --installer FILE     the NSIS installer to test (SuperEditr_x.y.z_x64-setup.exe)
#   --prepare            prepare the test machine for a snapshot that runs start from (see
#                        --from-snapshot) instead of testing, and leave it so: turn Smart App Control
#                        off, compile the helper programs, and open Notepad, Edge, Chrome and Windows
#                        Terminal once in the desktop user's session. Then take the snapshot, with the
#                        machine's memory
#   --desktop-user NAME  the signed-in standard user whose desktop the tests drive
#   --identity FILE      the SSH key for both hosts
#   --out DIR            where results and screenshots go (default build/ui-smoke-windows)
#   --only "CASE ..."    run only these cases: notepad keys double-press hook edge chrome automatic
#                        terminal races lock webview
#                        (install and first-run always run)
#
# When the test machine is a Proxmox virtual machine, these make each run start from a known state
# and leave nothing behind. Both refuse to start while anyone has the machine's console open, since
# the tests drive its desktop. Both also wait, for 45 minutes at most, while the Proxmox host is
# backing up any guest: a backup reads its storage steadily, and runs during one were slow enough
# for browsers and SuperEditr to miss the tests' time limits. Past that they go on and say so. A
# backup that starts during a run holds the machine locked, and the Proxmox host refuses to roll it
# back until the backup ends: the rollback, before the run or after it, is sent again every minute,
# for 90 minutes at most (SMOKE_WIN_ROLLBACK_WAIT, in seconds), with the run's lock marked held
# meanwhile. Past that the run fails, naming the backup's lock.
#
#   --proxmox USER@HOST  the Proxmox host
#   --vmid ID            the virtual machine
#   --from-snapshot NAME roll the virtual machine back to NAME before the run and again after it,
#                        creating and deleting no snapshot. NAME is a snapshot taken with its memory
#                        at the desktop user's signed-in desktop after --prepare, so a run doesn't
#                        pay for that work or for the apps' first start. The usual way to run the
#                        tests
#   --checkpoint         snapshot the virtual machine (with its memory) before the run, then roll
#                        back to it and delete it afterwards: for a machine with no prepared snapshot
#   --smart-app-control-off
#                        turn Smart App Control off before the tests, so an unsigned installer can
#                        run. Needs --from-snapshot or --checkpoint: it can't be turned back on
#   --display-scale PCT  set the desktop user's display scale (100, 150, 200...) and restart before
#                        the tests. Needs --from-snapshot or --checkpoint
#
# Before the tests, a run from a snapshot holds off the work that setting the clock forward makes
# overdue (admin.ps1 quiet): Windows and app updaters, maintenance, Defender's scheduled scans (its
# real-time protection stays on), OneDrive, and the desktop user's notifications, since a
# notification on screen takes the foreground when the window in front closes. Every run then waits
# until the test machine's CPUs have been under 20 % busy for 15 s, for three minutes at most, and
# prints the busiest processes while it waits; past that it goes on and says so.
#
# The lock case locks the desktop user's session, then asks this script to press the review shortcut
# at the lock screen (with --proxmox, which also photographs the console into OUT/shots), and to
# unlock it by connecting the session to the console again.
#
# One run at a time: every run takes the test machine's lock (tests/ui/windows/lock.sh), a file on
# the test machine itself, before it changes anything there, and releases it when it ends, however
# it ends. A run that finds it held waits for it, for 30 minutes at most (SMOKE_WIN_LOCK_WAIT, in
# seconds), and then fails, naming the holder; a lock its holder hasn't marked held for 15 minutes
# belongs to a run that died, and is taken over. A rollback to a snapshot also rolls the lock back,
# so the run takes it again straight after, waiting while the machine starts. A run that finds its
# lock taken over or gone stops, and leaves the test machine as it is, without rolling it back; that
# includes a run waiting for a backup to let it roll back.
#
# Exit status: 0 when every check passed, 1 otherwise. OUT/summary.txt lists every check, OUT/results.tsv
# has one line per check (case, PASS, FAIL or SKIP, check, milliseconds into the case, detail; SKIP for
# a check whose own step failed before it), OUT/timings.tsv the seconds each case took (case, seconds; slowest first, then the total), OUT/shots holds the
# screenshots, OUT/capture.log SuperEditr's log, and OUT/antivirus.txt what Windows' antivirus found or
# blocked during the run. When Windows refuses to start SuperEditr as a virus, or removes it, one check
# fails saying so and the remaining cases don't run.
set -uo pipefail
ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"

VM="" INSTALLER="" PREPARE=0 USER_NAME="" IDENTITY="" ONLY="" PROXMOX="" VMID="" FROM="" CHECKPOINT=0 SAC_OFF=0 SCALE=""
OUT="$ROOT/build/ui-smoke-windows"
usage() { sed -n '2,/^set -uo/p' "$0" | sed '$d' >&2; exit 2; }
while (($#)); do
  case "$1" in
    --vm) VM="$2"; shift ;;
    --installer) INSTALLER="$2"; shift ;;
    --desktop-user) USER_NAME="$2"; shift ;;
    --identity) IDENTITY="$2"; shift ;;
    --out) OUT="$2"; shift ;;
    --only) ONLY="$2"; shift ;;
    --proxmox) PROXMOX="$2"; shift ;;
    --vmid) VMID="$2"; shift ;;
    --prepare) PREPARE=1 ;;
    --from-snapshot) FROM="$2"; shift ;;
    --checkpoint) CHECKPOINT=1 ;;
    --smart-app-control-off) SAC_OFF=1 ;;
    --display-scale) SCALE="$2"; shift ;;
    *) usage ;;
  esac
  shift
done
[[ -n "$VM" && (-f "$INSTALLER" || "$PREPARE" == 1) && -n "$USER_NAME" ]] || usage
[[ "$PREPARE" == 0 || (-z "$FROM" && "$CHECKPOINT" == 0) ]] || { echo "--prepare leaves its changes, so it doesn't go with --from-snapshot or --checkpoint" >&2; exit 2; }
[[ "$PREPARE" == 1 ]] && INSTALLER=""
[[ -z "$FROM" || "$CHECKPOINT" == 0 ]] || { echo "--from-snapshot and --checkpoint don't go together" >&2; exit 2; }
ROLLS_BACK=0
[[ -n "$FROM" || "$CHECKPOINT" == 1 ]] && ROLLS_BACK=1
[[ "$ROLLS_BACK" == 0 || (-n "$PROXMOX" && -n "$VMID") ]] || { echo "--from-snapshot and --checkpoint need --proxmox and --vmid" >&2; exit 2; }
[[ "$SAC_OFF" == 0 || "$ROLLS_BACK" == 1 ]] || { echo "--smart-app-control-off needs --from-snapshot or --checkpoint: it can't be undone" >&2; exit 2; }
[[ -z "$SCALE" || "$ROLLS_BACK" == 1 ]] || { echo "--display-scale needs --from-snapshot or --checkpoint" >&2; exit 2; }

REMOTE='C:\SmokeWin'
mkdir -p "$OUT"
rm -rf "${OUT:?}/shots" "$OUT/results.tsv" "$OUT/summary.txt" "$OUT/capture.log" "$OUT/timings.tsv" "$OUT/antivirus.txt" "$OUT/vm"
SSH_OPTS=(-o ConnectTimeout=10 -o ServerAliveInterval=10 -o BatchMode=yes -o StrictHostKeyChecking=accept-new -o LogLevel=ERROR)
[[ -n "$IDENTITY" ]] && SSH_OPTS+=(-i "$IDENTITY" -o IdentitiesOnly=yes)
say() { printf '%s\n' "$*" >&2; }

# SSH that tries again when the connection itself fails (exit 255), never when the command does.
retry_ssh() {
  local rc
  for _ in 1 2 3 4 5 6; do
    "$@"
    rc=$?
    [[ $rc -ne 255 ]] && return $rc
    sleep 3
  done
  return 255
}
# vm COMMAND: Windows PowerShell on the test machine, the SSH server's shell there.
vm() { retry_ssh ssh "${SSH_OPTS[@]}" "$VM" "$1" | tr -d '\r'; }
admin() { vm "powershell -NoProfile -ExecutionPolicy Bypass -File $REMOTE\\admin.ps1 $*"; }
px() { retry_ssh ssh "${SSH_OPTS[@]}" "$PROXMOX" "$@"; }
copy_to() { retry_ssh scp -q "${SSH_OPTS[@]}" "$@"; }
# shellcheck source=tests/ui/windows/lock.sh
source "$ROOT/tests/ui/windows/lock.sh"

# The snapshot or the checkpoint -----------------------------------------------------------------

SNAPSHOT="" ROLLED_BACK=0
console_open() {
  # "localhost" is the Proxmox host itself, so nothing is left for its shell to work out.
  px "pvesh get /nodes/localhost/tasks --vmid $VMID --source active --output-format json" |
    python3 -I -c 'import json, sys; print(sum(t.get("type") in ("vncproxy", "vncshell", "spiceproxy", "termproxy") for t in json.load(sys.stdin)))'
}
backups_running() {
  px "pvesh get /nodes/localhost/tasks --typefilter vzdump --source active --output-format json" |
    python3 -I -c 'import json, sys; print(len(json.load(sys.stdin)))'
}
# Waits while the host backs up any guest, for 45 minutes at most.
wait_for_backups() {
  local running waited=0
  running="$(backups_running)" || { say "Couldn't ask the Proxmox host about backups"; return; }
  [[ "$running" == 0 ]] && return
  say "The Proxmox host is running a backup, which slows this machine's disk; waiting for it to end"
  while [[ "$running" != 0 && "$waited" -lt 2700 ]]; do
    sleep 30; waited=$((waited + 30))
    keep_lock
    running="$(backups_running)" || { say "Couldn't ask the Proxmox host about backups after $((waited / 60)) min; going on"; return; }
  done
  if [[ "$running" == 0 ]]; then say "The backup ended after $((waited / 60)) min"
  else say "A backup is still running after $((waited / 60)) min; going on, so slow checks may fail"; fi
}
# Nobody at the console, no backup running on the host, and none holding the machine.
check_free() {
  local open lock
  wait_for_backups
  open="$(console_open)" || { say "Couldn't ask the Proxmox host about consoles"; exit 1; }
  [[ "$open" == 0 ]] || { say "Someone has the console of VM $VMID open; not driving its desktop"; exit 1; }
  lock="$(px "qm config $VMID" | sed -n 's/^lock: //p')"
  [[ -z "$lock" ]] || { say "VM $VMID is locked ($lock), maybe by a backup"; exit 1; }
}
vm_status() { px "qm status $VMID" | awk '{print $2}'; }
ROLLBACK_WAIT="${SMOKE_WIN_ROLLBACK_WAIT:-5400}" ROLLBACK_POLL=60
# Sends the rollback to snapshot $1, as px would: sent again when the connection fails (exit 255),
# never when the command does. The exception is a backup: while one holds the machine, the host
# refuses with "VM ID is locked (backup)", also exit 255. That is no failed connection, so it is
# caught first, and the rollback is sent again every ROLLBACK_POLL seconds, for ROLLBACK_WAIT seconds
# at most (a backup has been seen to take about an hour). Each wait marks this run's lock held, and a
# run that lost it stops there without rolling back (keep_lock).
send_rollback() {
  local out rc start=$SECONDS failures=0 waiting=0
  while :; do
    out="$(ssh "${SSH_OPTS[@]}" "$PROXMOX" "qm rollback $VMID $1" 2>&1 > /dev/null)"
    rc=$?
    if [[ "$out" == *"is locked (backup)"* ]]; then
      if ((SECONDS - start >= ROLLBACK_WAIT)); then
        say "VM $VMID is still locked by a backup on the Proxmox host after $(((SECONDS - start) / 60)) min, so the rollback to $1 wasn't done"
        return 1
      fi
      ((waiting)) || say "The Proxmox host refuses the rollback to $1 while a backup holds VM $VMID locked; sending it again every $ROLLBACK_POLL s until the backup ends, for $((ROLLBACK_WAIT / 60)) min at most"
      waiting=1
      sleep "$ROLLBACK_POLL"
      keep_lock
      continue
    fi
    [[ -n "$out" ]] && printf '%s\n' "$out" >&2
    if [[ $rc -ne 255 ]]; then
      [[ $rc == 0 && "$waiting" == 1 ]] && say "The backup let go of VM $VMID after $(((SECONDS - start) / 60)) min; rolled back to $1"
      return $rc
    fi
    ((++failures < 6)) || return 255
    sleep 3
  done
}
# Rolls back to snapshot $1, and starts the machine if the snapshot has no memory to resume.
rollback_to() {
  send_rollback "$1" || return 1
  [[ "$(vm_status)" == running ]] || px "qm start $VMID" > /dev/null || [[ "$(vm_status)" == running ]]
}
from_snapshot() {
  check_free
  px "qm listsnapshot $VMID" | grep -- "-> $FROM " > /dev/null || { say "VM $VMID has no snapshot $FROM"; exit 1; }
  while :; do
    say "Rolling VM $VMID back to $FROM"
    rollback_to "$FROM" || { say "The rollback to $FROM failed; not running the tests on whatever VM $VMID holds now"; exit 1; }
    # The snapshot holds no lock, so the rollback let go of this run's: take it again before
    # anything else, waiting while the machine starts. A run that took it in between rolls back
    # itself, so this one waits for that run, then rolls back again.
    lock_retake
    case $? in
      0) break ;;
      1) say "Another run took the test machine while it rolled back: $LOCK_OTHER" ;;
      *) exit 1 ;;
    esac
    lock_wait || exit 1
    check_free
  done
  ROLLED_BACK=1
}
take_checkpoint() {
  check_free
  SNAPSHOT="smoke-$(date +%Y%m%d-%H%M%S)"
  say "Checkpoint $SNAPSHOT of VM $VMID, with its memory"
  px "qm snapshot $VMID $SNAPSHOT --vmstate 1 --description 'SuperEditr Windows smoke test run, rolled back and deleted when the run ends.'" > /dev/null ||
    { say "The checkpoint failed"; exit 1; }
  px "qm listsnapshot $VMID" | grep -- "-> $SNAPSHOT " > /dev/null || { say "The checkpoint isn't listed"; exit 1; }
}
restore_checkpoint() {
  [[ -n "$SNAPSHOT" ]] || return 0
  say "Rolling VM $VMID back to $SNAPSHOT and deleting it"
  if ! rollback_to "$SNAPSHOT"; then
    # The checkpoint is the only way back: it stays, and the run fails.
    say "The rollback to $SNAPSHOT failed, so VM $VMID may still hold this run's changes (Smart App Control off, SuperEditr installed). The checkpoint stays: roll back to it by hand, then delete it."
    exit 1
  fi
  # The checkpoint holds this run's lock as it was then, maybe old enough for a waiting run to take
  # over: mark it held before deleting the checkpoint.
  lock_refresh || { say "The checkpoint $SNAPSHOT stays: delete it once no run uses VM $VMID"; exit 1; }
  if px "qm delsnapshot $VMID $SNAPSHOT" > /dev/null && ! px "qm listsnapshot $VMID" | grep -- "-> $SNAPSHOT " > /dev/null; then
    SNAPSHOT=""
  else
    say "Couldn't delete the checkpoint $SNAPSHOT"
    exit 1
  fi
}
# After the run, back to the snapshot it started from. A failed rollback fails the run.
restore_snapshot() {
  [[ "$ROLLED_BACK" == 1 ]] || return 0
  ROLLED_BACK=0
  say "Rolling VM $VMID back to $FROM"
  if ! rollback_to "$FROM"; then
    say "The rollback to $FROM failed, so VM $VMID may still hold this run's changes (SuperEditr installed). Roll it back to $FROM by hand before the next run."
    exit 1
  fi
}
# A run that no longer holds the lock, or can't be sure it does, leaves the test machine as it is:
# another run may be using it.
leave_machine() {
  ROLLED_BACK=0
  [[ -n "$SNAPSHOT" ]] && say "The checkpoint $SNAPSHOT stays: delete it once no run uses VM $VMID"
  SNAPSHOT=""
}
# Marks the lock held. A run that lost it stops there.
keep_lock() {
  lock_refresh && return 0
  leave_machine
  exit 1
}
# However the run ends, back to the snapshot or the checkpoint, then the lock released. Ctrl+C and
# the runner cancelling the job end it through here too, and nothing but SIGKILL interrupts this.
# The rollback happens only while this run still holds the lock.
finish() {
  local rc=$?
  trap '' INT TERM HUP
  if [[ "$ROLLED_BACK" == 1 || -n "$SNAPSHOT" ]] && ! lock_refresh; then
    leave_machine
    rc=1
  fi
  (restore_checkpoint && restore_snapshot) || rc=1
  lock_release
  exit "$rc"
}
trap finish EXIT
trap 'exit 130' INT
trap 'exit 143' TERM
trap 'exit 129' HUP

# The antivirus's record ----------------------------------------------------------------------

# What the antivirus found, read before the rollback, which takes its record along. It has a time
# limit well inside the lock's, and comes after any results are saved, so a scan that hangs costs neither.
# The reader runs as a process group of its own (set -m), so ending it ends its ssh too, and writes
# straight to the file, so what it had read by then is kept.
SCAN_LIMIT="${SMOKE_WIN_SCAN_LIMIT:-300}"
save_antivirus() {
  local reader ticks=0 raw="$OUT/antivirus.raw" missed=""
  keep_lock
  set -m
  retry_ssh ssh "${SSH_OPTS[@]}" "$VM" "powershell -NoProfile -ExecutionPolicy Bypass -File $REMOTE\\admin.ps1 detections $REMOTE $USER_NAME" > "$raw" 2>&1 < /dev/null &
  reader=$!
  set +m
  while kill -0 "$reader" 2> /dev/null; do
    if ((ticks++ >= SCAN_LIMIT * 5)); then
      kill -- "-$reader" 2> /dev/null
      missed=": no answer in $SCAN_LIMIT s"
      break
    fi
    command sleep 0.2
  done
  if wait "$reader" 2> /dev/null; then missed=""; else missed="Couldn't read all that Windows' antivirus found$missed"; fi
  { tr -d '\r' < "$raw"; [[ -z "$missed" ]] || printf '%s\n' "$missed"; } > "$OUT/antivirus.txt"
  rm -f "$raw"
  say "$(cat "$OUT/antivirus.txt")"
  keep_lock
}

# Run -------------------------------------------------------------------------------------------

# A stopped machine can't be asked for its lock. A rollback would start it anyway.
if [[ "$ROLLS_BACK" == 1 && "$(vm_status)" == stopped ]]; then
  say "VM $VMID is stopped; starting it"
  px "qm start $VMID" > /dev/null
fi
lock_wait || exit 1
[[ -n "$FROM" ]] && from_snapshot
[[ "$CHECKPOINT" == 1 ]] && take_checkpoint
[[ "$PREPARE" == 1 && -n "$PROXMOX" && -n "$VMID" ]] && check_free

say "Copying the tests${INSTALLER:+ and the installer}"
vm "Remove-Item -Recurse -Force $REMOTE -ErrorAction SilentlyContinue; New-Item -ItemType Directory -Force $REMOTE\\out | Out-Null" > /dev/null
copy_to "$ROOT/tests/ui/windows/"{driver.ps1,admin.ps1,helpers.ps1,waits.ps1,desktop.cs,fake-claude.cs,racepad.cs} "$ROOT/tests/ui/linux/fields.html" \
  "$ROOT/tests/ui/composers/composers.bundle.js" "$VM:C:/SmokeWin/" || { say "Couldn't copy the tests"; exit 1; }
if [[ "$PREPARE" == 1 ]]; then
  SAC_OFF=1 ONLY=warm-up
else
  # The antivirus can refuse the installer as it is written.
  copy_to "$INSTALLER" "$VM:C:/SmokeWin/setup.exe" || { say "Couldn't copy the installer"; save_antivirus; exit 1; }
fi
# admin_ok ACTION...: runs a step that needs an administrator and says what it printed. If the step
# failed, the run ends there, so no test runs on a machine left half prepared.
admin_ok() {
  local out
  out="$(admin "$@")" || { say "The test machine's $1 step failed: $out"; exit 1; }
  say "$out"
}
# A snapshot comes back with the clock it had when it was taken. Setting it to the present makes
# every update and maintenance job scheduled since then overdue at once, so those are held off first.
[[ -n "$FROM" ]] && admin_ok quiet "$REMOTE" "$USER_NAME"
[[ -n "$FROM" ]] && admin_ok clock -Seconds "$(date +%s)"
[[ "$SAC_OFF" == 1 ]] && admin_ok smart-app-control-off
[[ "$PREPARE" == 1 ]] && admin_ok helpers "$REMOTE"
if [[ -n "$SCALE" ]]; then
  # The machine restarts as this step ends, which can cut the connection, so its own words say
  # whether it worked; the restart is confirmed by the boot time, and the scale is read back once
  # the desktop user is signed in again, which is when Windows applies it.
  booted="$(admin boot-time)"
  scaled="$(admin scale "$REMOTE" "$USER_NAME" "$SCALE")"
  [[ "$scaled" == *"scale $SCALE% for"* ]] || { say "Couldn't set the display scale: $scaled"; exit 1; }
  say "$scaled"
  sleep 30
  # Back once SSH answers and the desktop user is signed in again.
  for _ in $(seq 60); do
    [[ "$(admin session "$REMOTE" "$USER_NAME" 2> /dev/null)" == yes ]] && break
    sleep 5
  done
  sleep 20
  [[ -n "$booted" && "$(admin boot-time)" != "$booted" ]] || { say "The test machine didn't restart after the scale change"; exit 1; }
  now="$(admin scale-is "$REMOTE" "$USER_NAME")"
  [[ "$now" == "$SCALE" ]] || { say "The display scale is ${now:-unknown}%, not $SCALE%"; exit 1; }
  keep_lock
fi
session="$(admin session "$REMOTE" "$USER_NAME")"
[[ "$session" == yes ]] || { say "$USER_NAME isn't signed in at the test machine's desktop: $session"; exit 1; }
# Work the machine started before the run (the clock set forward, the install of the tests' files)
# slows every app the tests open, so the tests wait for it to settle, for three minutes at most.
if [[ "$PREPARE" == 0 ]]; then
  say "Waiting for the test machine to settle"
  admin_ok settle
fi

keep_lock
say "Running the tests in $USER_NAME's session"
# Cases joined with commas: the test machine's shell would split them at spaces.
admin start "$REMOTE" "$USER_NAME" ${ONLY:+"'${ONLY// /,}'"} > /dev/null
mkdir -p "$OUT/shots"
# The virtual machine's console, as anyone in front of it would see it: the lock screen included.
console_shot() {
  [[ -n "$PROXMOX" && -n "$VMID" ]] || return 0
  local tmp="/tmp/smoke-console-$VMID.ppm" shot="$OUT/shots/$1.ppm"
  # One command whose text depends only on the virtual machine's ID, with the image on its standard
  # output: no file copy and no second command, so the Proxmox host can allow this key a short
  # list of exact commands and nothing else.
  px "qm monitor $VMID <<< 'screendump $tmp' > /dev/null && cat $tmp && rm -f $tmp" > "$shot"
  # A PPM image starts with "P6"; anything else is a failed command's leftovers.
  [[ "$(head -c 2 "$shot" 2> /dev/null)" == P6 ]] || { rm -f "$shot"; return 0; }
  command -v sips > /dev/null && sips -s format png "$shot" --out "$OUT/shots/$1.png" > /dev/null && rm -f "$shot"
  return 0
}
# Does what the driver asked for, and answers it.
answer() {
  local done=""
  case "$1" in
    lock)
      if [[ -n "$PROXMOX" && -n "$VMID" ]]; then
        console_shot console-lock-screen
        px "qm sendkey $VMID ctrl-shift-f2" && sleep 3
        console_shot console-lock-screen-after-the-shortcut
        done="pressed the review shortcut at the lock screen; "
      fi
      local unlocked
      unlocked="$(admin unlock "$REMOTE" "$USER_NAME")"
      # Unlocked only when the session is active at the console again.
      if [[ "$unlocked" == *" Active" ]]; then done+="$unlocked; unlocked"; else done+="$unlocked; still locked"; fi
      ;;
    *) done="nothing to do for '$1'" ;;
  esac
  vm "Set-Content -Path $REMOTE\\out\\answer.txt -Value '${done//\'/}'" > /dev/null
  say "Asked to $1: $done"
}
state=""
for i in $(seq 480); do
  sleep 5
  ((i % 12)) || keep_lock
  state="$(admin state "$REMOTE")"
  if [[ "$state" == asking* ]]; then
    answer "${state#asking }"
    continue
  fi
  [[ "$state" == running ]] || break
done
say "The driver: $state"
admin stop > /dev/null

copy_to -r "$VM:C:/SmokeWin/out" "$OUT/vm" || say "Couldn't fetch the results"
for f in results.tsv summary.txt capture.log timings.tsv; do [[ -f "$OUT/vm/$f" ]] && mv "$OUT/vm/$f" "$OUT/"; done
# Next to the console's photographs, if any.
[[ -d "$OUT/vm/shots" ]] && find "$OUT/vm/shots" -type f -exec mv {} "$OUT/shots/" \;
rm -rf "$OUT/vm"

save_antivirus
vm "Remove-Item -Recurse -Force $REMOTE -ErrorAction SilentlyContinue" > /dev/null

[[ -f "$OUT/summary.txt" ]] && cat "$OUT/summary.txt"
# Keep bounded diagnostics in the job log after the smoke artifact expires. Never print
# arbitrary format names, process names or other capture.log contents here.
if [[ -f "$OUT/capture.log" ]]; then
  sed 's/\r$//' "$OUT/capture.log" | grep -E '^[0-9]+[.][0-9]+ clipboard timeout: owner=(chrome|edge|powershell|supereditr|other|unknown) format=[0-9]+ opened_ms=([0-9]+|-) reading_ms=([0-9]+|-) waited_ms=[0-9]+ stop_ms=[0-9]+$' || true
fi
if [[ -n "${GITHUB_STEP_SUMMARY:-}" && -f "$OUT/timings.tsv" ]]; then
  { printf '### Windows UI smoke tests: seconds per case, slowest first\n\n| Case | Seconds |\n| --- | ---: |\n'
    awk -F '\t' '{ printf "| %s | %s |\n", $1, $2 }' "$OUT/timings.tsv"; } >> "$GITHUB_STEP_SUMMARY"
fi
[[ "$state" == "done" && -f "$OUT/results.tsv" ]] || { say "The driver didn't finish"; exit 1; }
! cut -f2 "$OUT/results.tsv" | grep FAIL > /dev/null
