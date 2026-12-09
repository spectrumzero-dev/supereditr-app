# shellcheck shell=bash
# The test machine's lock, for scripts/ui-smoke-windows.sh, which sources this file after defining
# `say` (a line for the person running the tests) and `vm` (a command for the test machine's
# PowerShell, over SSH; exit status 255 when SSH couldn't connect).
#
# Two runs on one test machine at once make each other fail, and a test machine can be shared by
# several controllers: a CI runner and people's own computers. So the lock is a file on the test
# machine itself, the one place every controller reaches: C:\SmokeWin.lock, taken and changed only
# by tests/ui/windows/lock.ps1, which makes each step atomic on the test machine. It names its
# holder and when it was taken, and the holder marks it held again every minute or so while the
# tests run. A lock not marked for SMOKE_WIN_LOCK_STALE seconds belongs to a run that died, and the
# next run takes it over and says so.
#
# Rolling the test machine back to a snapshot also rolls the lock back: a snapshot holds no lock, so
# the run that rolled back takes the lock again at once, before it changes anything else, waiting
# while the machine starts (lock_retake). If another run took it in between, it waits for that run
# instead (lock_wait, from the start).
#
# A run stops as soon as it finds the lock another run's or gone, or can't mark it held for long
# (lock_refresh), and then leaves the test machine as it is, without rolling it back. A run waiting
# for a backup on the Proxmox host to end, before it can roll back, marks the lock held on every wait.
#
#   SMOKE_WIN_LOCK_WAIT    how long to wait for another run's lock, in seconds (default 1800)
#   SMOKE_WIN_LOCK_STALE   how long a lock lasts without being marked held (default 900)
#   SMOKE_WIN_LOCK_HOLDER  who this run is, in others' messages (default: the CI run, or user@host)

LOCK_PATH='C:\SmokeWin.lock'
LOCK_WAIT="${SMOKE_WIN_LOCK_WAIT:-1800}" LOCK_STALE="${SMOKE_WIN_LOCK_STALE:-900}" LOCK_POLL=15
LOCK_TOKEN="$(od -An -N8 -tx1 /dev/urandom | tr -d ' \n')"
if [[ -n "${SMOKE_WIN_LOCK_HOLDER:-}" ]]; then
  LOCK_HOLDER="$SMOKE_WIN_LOCK_HOLDER"
elif [[ -n "${GITHUB_RUN_ID:-}" ]]; then
  LOCK_HOLDER="$GITHUB_SERVER_URL/$GITHUB_REPOSITORY/actions/runs/$GITHUB_RUN_ID"
else
  LOCK_HOLDER="$(id -un)@$(hostname -s 2> /dev/null || hostname)"
fi
# Only characters that need no quoting on the way, and no tab, the lock's field separator.
LOCK_HOLDER="$(printf '%s pid %s' "$LOCK_HOLDER" "$$" | tr -cd 'A-Za-z0-9 ._@:/+#()=-' | cut -c1-200)"
# LOCK_MARKED: when this run last took or marked the lock, in $SECONDS.
LOCK_HELD=0 LOCK_OTHER="" LOCK_MARKED=0

lock_now() { date +%s; }
# lock_ps ACTION: runs lock.ps1 on the test machine, and prints its one line.
lock_ps() {
  local script
  # Without its comments: the whole script travels on one command line.
  script="\$Action='$1'; \$Path='$LOCK_PATH'; \$Token='$LOCK_TOKEN'; \$Holder='$LOCK_HOLDER'; \$Now=$(lock_now); \$Stale=$LOCK_STALE"$'\n'
  script+="$(grep -v '^ *#' "$(dirname "${BASH_SOURCE[0]}")/lock.ps1")"
  vm "powershell -NoProfile -NonInteractive -EncodedCommand $(printf '%s' "$script" | iconv -f UTF-8 -t UTF-16LE | base64 | tr -d '\n')" 2> /dev/null | tail -n 1
}
# "HOLDER, who took it N min ago and was last heard from N s ago", from lock.ps1's fields.
lock_describe() {
  local holder since seen now
  IFS=$'\t' read -r holder since seen <<< "$1"
  now="$(lock_now)"
  if [[ "$since" =~ ^[0-9]+$ && "$since" != 0 ]]; then
    printf '%s, who took it %s min ago and was last heard from %s s ago' "$holder" "$(((now - since) / 60))" "$((now - seen))"
  else
    printf '%s' "$holder"
  fi
}
# One attempt: 0 when this run holds the lock, 1 when another run does (LOCK_OTHER says who), 2 when
# the test machine didn't answer, 3 when it couldn't create the lock file at all (said).
lock_try() {
  local out
  out="$(lock_ps take)"
  case "${out%%$'\t'*}" in
    taken) LOCK_HELD=1 LOCK_MARKED=$SECONDS ;;
    took-over)
      LOCK_HELD=1 LOCK_MARKED=$SECONDS
      say "Took the test machine's lock over from $(lock_describe "${out#*$'\t'}"): it hadn't been marked held for over $LOCK_STALE s, so that run is taken to have died"
      ;;
    held) LOCK_OTHER="$(lock_describe "${out#*$'\t'}")"; return 1 ;;
    retry) LOCK_OTHER="${LOCK_OTHER:-another run, which had the lock open just then}"; return 1 ;;
    error) say "The test machine couldn't create its lock file $LOCK_PATH: ${out#*$'\t'}"; return 3 ;;
    *) return 2 ;;
  esac
}
# Waits up to LOCK_WAIT seconds for the lock, while another run holds it or the test machine doesn't
# answer. Fails, naming the holder, when it's still held then, and at once when the test machine
# can't create the lock file.
lock_wait() {
  local start=$SECONDS said="" rc
  LOCK_OTHER=""
  while :; do
    lock_try
    rc=$?
    [[ $rc == 0 ]] && return 0
    [[ $rc == 3 ]] && return 1
    if ((SECONDS - start >= LOCK_WAIT)); then
      if [[ $rc == 1 ]]; then
        say "The test machine is still in use by $LOCK_OTHER; gave up after waiting $((LOCK_WAIT / 60)) min. Run again once it's free."
      else
        say "Couldn't reach the test machine to take its lock for $((LOCK_WAIT / 60)) min"
      fi
      return 1
    fi
    if [[ $rc == 1 && "${LOCK_OTHER%%,*}" != "$said" ]]; then
      said="${LOCK_OTHER%%,*}"
      say "Waiting for the test machine: in use by $LOCK_OTHER"
    fi
    sleep "$LOCK_POLL"
  done
}
# Takes the lock again straight after a rollback, which removed it. 0 when this run holds it again,
# 1 when another run took it first (LOCK_OTHER says who), 2 when the test machine didn't answer for
# LOCK_WAIT seconds or can't create the lock file (said). A machine still starting after the
# rollback doesn't answer for a while, which is no sign of another run: that is waited for, and a
# run that took the lock first is found once the machine answers.
lock_retake() {
  local start=$SECONDS rc
  LOCK_HELD=0 LOCK_OTHER=""
  while :; do
    lock_try
    rc=$?
    case $rc in 0 | 1) return $rc ;; 3) return 2 ;; esac
    if ((SECONDS - start >= LOCK_WAIT)); then
      say "Couldn't reach the test machine to take its lock again for $((LOCK_WAIT / 60)) min after the rollback"
      return 2
    fi
    sleep "$LOCK_POLL"
  done
}
# Marks the lock held now: 0 while this run holds it, 1 (said) once it doesn't or can't be sure it
# does. It doesn't when the lock is another run's, or gone: a run that took it over has ended, or
# someone rolled the test machine back. A test machine that didn't answer is asked again next time,
# until the lock has gone unmarked for three quarters of LOCK_STALE: past that, another run may take
# it over soon, the controllers' clocks may differ, and this run can't tell.
lock_refresh() {
  local out
  [[ "$LOCK_HELD" == 1 ]] || { say "This run doesn't hold the test machine's lock"; return 1; }
  out="$(lock_ps refresh)"
  case "${out%%$'\t'*}" in
    refreshed) LOCK_MARKED=$SECONDS; return 0 ;;
    lost)
      LOCK_HELD=0
      say "This run lost the test machine's lock to $(lock_describe "${out#*$'\t'}"), so it stops here"
      return 1
      ;;
    missing)
      LOCK_HELD=0
      say "This run's lock is gone from the test machine (a run that took it over has ended, or the machine was rolled back), so it stops here"
      return 1
      ;;
  esac
  ((SECONDS - LOCK_MARKED < LOCK_STALE * 3 / 4)) && return 0
  # LOCK_HELD stays: the release removes the lock only if it is still this run's.
  say "Couldn't mark the test machine's lock held for $(((SECONDS - LOCK_MARKED) / 60)) min, so another run may take it over; this run stops here"
  return 1
}
# Removes the lock if it is still this run's.
lock_release() {
  [[ "$LOCK_HELD" == 1 ]] || return 0
  LOCK_HELD=0
  lock_ps release > /dev/null
}
