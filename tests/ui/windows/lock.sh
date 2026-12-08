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
# the run that rolled back takes the lock again at once, before it changes anything else, and if
# another run took it in between, it waits for that run instead (lock_wait, from the start).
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
LOCK_HELD=0 LOCK_OTHER=""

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
# the test machine didn't answer.
lock_try() {
  local out
  out="$(lock_ps take)"
  case "${out%%$'\t'*}" in
    taken) LOCK_HELD=1 ;;
    took-over)
      LOCK_HELD=1
      say "Took the test machine's lock over from $(lock_describe "${out#*$'\t'}"): it hadn't been marked held for over $LOCK_STALE s, so that run is taken to have died"
      ;;
    held) LOCK_OTHER="$(lock_describe "${out#*$'\t'}")"; return 1 ;;
    retry) LOCK_OTHER="${LOCK_OTHER:-another run, which had the lock open just then}"; return 1 ;;
    *) return 2 ;;
  esac
}
# Waits up to LOCK_WAIT seconds for the lock. Fails, naming the holder, when it's still held then.
lock_wait() {
  local start=$SECONDS said="" rc
  LOCK_OTHER=""
  while :; do
    lock_try
    rc=$?
    [[ $rc == 0 ]] && return 0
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
# Marks the lock held now. Fails only when another run has taken it over; a test machine that
# didn't answer is asked again next time.
lock_refresh() {
  local out
  [[ "$LOCK_HELD" == 1 ]] || return 0
  out="$(lock_ps refresh)"
  [[ "${out%%$'\t'*}" == lost ]] || return 0
  LOCK_HELD=0
  say "This run lost the test machine's lock to $(lock_describe "${out#*$'\t'}"), so it stops here"
  return 1
}
lock_release() {
  [[ "$LOCK_HELD" == 1 ]] || return 0
  LOCK_HELD=0
  lock_ps release > /dev/null
}
