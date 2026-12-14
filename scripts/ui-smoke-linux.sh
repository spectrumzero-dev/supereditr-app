#!/usr/bin/env bash
# Runs the Linux UI smoke tests against SuperEditr installed on a desktop virtual machine on a
# Proxmox host. It runs on another computer (the controller), which reaches both over SSH:
#
#   - the virtual machine, as the desktop's user, to start apps, read the screen's windows, the
#     accessibility bus and the clipboard, and take grim screenshots (tests/ui/linux);
#   - the Proxmox host, to press real keys on the virtual machine's keyboard (`qm sendkey`) and its
#     pointer's buttons (`qm monitor`). Keys meant as the user's own (the review shortcut, Alt+Enter,
#     Esc) take this path, so they go through the desktop's binds as a person's keys do.
#
# Never wtype: after a wtype keystroke, Hyprland's send_shortcut fails until a real key is pressed.
#
#   scripts/ui-smoke-linux.sh --vm USER@HOST --proxmox USER@HOST --vmid ID --package URL [options]
#
#   --desktop NAME     the desktop layer, tests/ui/linux/NAME.sh (default hyprland)
#   --snapshot NAME    roll the virtual machine back to this snapshot first, and start it
#   --deps "URL ..."   more packages to install with SuperEditr (gnome-text-editor, fcitx5-hangul)
#   --identity FILE    the SSH key for both hosts
#   --out DIR          where results and screenshots go (default build/ui-smoke-linux)
#   --only "CASE ..."  run only these cases (setup always runs)
#   --keep-install     test the existing install; restart it if needed to enable the diagnostic log
#   --hard             also run the hard cases (more monitors, scaling, XWayland, an input method,
#                      a large field, a frozen app, a silent program on the accessibility bus,
#                      Hyprland restarting)
#
# Exit status: 0 when every check passed, 1 otherwise. OUT/summary.txt lists every check with its
# time, OUT/results.tsv has one line per check, OUT/timings.tsv the seconds each case took (case,
# seconds; slowest first, then the total), and OUT/shots holds the screenshots.
set -uo pipefail # Not -e: one failed step is a failed check, and the run goes on to the next.
ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
# Prints this header, every comment line above `set`, as the help.
usage() { sed -n '2,/^set -uo/p' "$0" | sed '$d' >&2; exit 2; }

DESKTOP=hyprland VM="" PROXMOX="" VMID="" PACKAGE="" SNAPSHOT="" DEPS="" IDENTITY="" ONLY="" HARD=0 KEEP=0
OUT="$ROOT/build/ui-smoke-linux"
while (($#)); do
  case "$1" in
    --desktop) DESKTOP="$2"; shift ;;
    --vm) VM="$2"; shift ;;
    --proxmox) PROXMOX="$2"; shift ;;
    --vmid) VMID="$2"; shift ;;
    --package) PACKAGE="$2"; shift ;;
    --snapshot) SNAPSHOT="$2"; shift ;;
    --deps) DEPS="$2"; shift ;;
    --identity) IDENTITY="$2"; shift ;;
    --out) OUT="$2"; shift ;;
    --only) ONLY="$2"; shift ;;
    --hard) HARD=1 ;;
    --keep-install) KEEP=1 ;;
    *) usage ;;
  esac
  shift
done
[[ -n "$VM" && -n "$PROXMOX" && -n "$VMID" && -n "$PACKAGE" ]] || usage
[[ -f "$ROOT/tests/ui/linux/$DESKTOP.sh" ]] || { echo "No desktop layer tests/ui/linux/$DESKTOP.sh" >&2; exit 2; }

mkdir -p "$OUT"
rm -rf "${OUT:?}/shots" "$OUT/results.tsv" "$OUT/summary.txt" "$OUT/timings.tsv"
# A short path: an SSH control socket's path must fit in 104 bytes.
CONTROL="$(mktemp -d /tmp/ui-smoke.XXXXXX)"
SSH=(ssh -o ControlMaster=auto -o "ControlPath=$CONTROL/%C" -o ControlPersist=300 -o ConnectTimeout=10
  -o ServerAliveInterval=10 -o StrictHostKeyChecking=accept-new -o LogLevel=ERROR)
[[ -n "$IDENTITY" ]] && SSH+=(-i "$IDENTITY" -o IdentitiesOnly=yes)
cleanup() {
  timings
  for host in "$VM" "$PROXMOX"; do "${SSH[@]}" -O exit "$host" 2> /dev/null || true; done
  rm -rf "$CONTROL"
}
trap cleanup EXIT

# vm 'commands' runs on the virtual machine with tests/ui/linux/vm.sh loaded.
vm() { "${SSH[@]}" "$VM" "DESKTOP=$DESKTOP; source ~/supereditr-smoke/vm.sh; $1"; }
px() { "${SSH[@]}" "$PROXMOX" "$@"; }
# key COMBO...: real key presses, such as key meta_l-alt-e alt-ret.
key() {
  local cmd="" k
  for k; do cmd+="qm sendkey $VMID $k && "; done
  px "${cmd}true"
}
# click X Y: moves the pointer through the desktop, then presses the left button. QEMU's tablet
# doesn't move the pointer on its own.
click() {
  vm "d_cursor_move $1 $2"
  px "printf 'mouse_button 1\nmouse_button 0\n' | qm monitor $VMID > /dev/null 2>&1"
}

# Values shared with the app. Each is pinned to the app's own value by
# tests/contracts/driver-constants.json, so a change to the app's value fails scripts/check.sh until
# this driver changes with it.
# The panel's window is larger than its card by transparent room for its shadow, in pixels at scale
# 1: overlay::PAD_SIDE on each side, PAD_TOP above and PAD_BOTTOM below.
PANEL_PAD_SIDE=26
PANEL_PAD_TOP=16
PANEL_PAD_BOTTOM=38
# The most writes a proofread is pasted in, change by change (MAX_WRITES in platform/linux/replace.rs).
MAX_WRITES=4
# The pads as jq variables: $side, $top and $bottom.
PANEL_PADS=(--argjson side "$PANEL_PAD_SIDE" --argjson top "$PANEL_PAD_TOP" --argjson bottom "$PANEL_PAD_BOTTOM")

# Results ------------------------------------------------------------------------------------

CASE="" CASE_STARTED=0 PASSED=0 FAILED=0
# Each finished case as "case<TAB>milliseconds", for timings; CASE_OPEN while one is running.
TIMINGS=() CASE_OPEN=0 TIMED=0
now_ms() { python3 -c 'import time; print(int(time.time() * 1000))'; }
log() { printf '%s\n' "$@" | tee -a "$OUT/summary.txt"; }
begin_case() {
  CASE="$1" CASE_STARTED=$(now_ms) CASE_OPEN=1
  log "" "== $1: $2"
}
end_case() {
  local ms=$(($(now_ms) - CASE_STARTED))
  TIMINGS+=("$CASE"$'\t'"$ms") CASE_OPEN=0
  log "   ($CASE took $((ms / 1000)) s)"
}
# timings: once per run, the seconds each case took, slowest first, then the whole run's, in
# summary.txt, OUT/timings.tsv and, in CI, the job's summary. A case cut short is marked unfinished.
timings() {
  ((TIMED == 0)) || return 0
  TIMED=1
  local now rows=() tsv="$OUT/timings.tsv"
  now=$(now_ms)
  rows=(${TIMINGS[@]+"${TIMINGS[@]}"})
  ((CASE_OPEN)) && rows+=("$CASE (unfinished)"$'\t'"$((now - CASE_STARTED))")
  {
    ((${#rows[@]})) && printf '%s\n' "${rows[@]}" | sort -t $'\t' -k2,2nr
    printf 'total\t%s\n' "$((now - ${STARTED:-$now}))"
  } | awk -F '\t' '{ printf "%s\t%.1f\n", $1, $2 / 1000 }' > "$tsv"
  log "" "Seconds per case, slowest first:" "$(awk -F '\t' '{ printf "  %7.1f s  %s\n", $2, $1 }' "$tsv")"
  if [[ -n "${GITHUB_STEP_SUMMARY:-}" ]]; then
    { printf '### Linux UI smoke tests: seconds per case, slowest first\n\n| Case | Seconds |\n| --- | ---: |\n'
      awk -F '\t' '{ printf "| %s | %s |\n", $1, $2 }' "$tsv"; } >> "$GITHUB_STEP_SUMMARY"
  fi
}
# check NAME OK DETAIL
check() {
  local status=PASS
  if [[ "$2" == 1 || "$2" == true ]]; then PASSED=$((PASSED + 1)); else status=FAIL FAILED=$((FAILED + 1)); fi
  log "   $status $1${3:+ — $3}"
  printf '%s\t%s\t%s\t%s\t%s\n' "$CASE" "$status" "$1" "$(($(now_ms) - CASE_STARTED))" "${3:-}" >> "$OUT/results.tsv"
}
note() { log "   NOTE $*"; }
wants() { [[ -z "$ONLY" || " $ONLY " == *" $1 "* ]]; }
# ok COMMAND...: 1 when the command succeeds, 0 otherwise, for check.
ok() { if "$@"; then echo 1; else echo 0; fi; }
has() { grep -qE -- "$2" <<< "$1"; }
lacks() { ! has "$@"; }
is() { [[ "$1" == "$2" ]]; }
# both CMD1 A1 B1 CMD2 A2 B2: two predicates of two arguments each.
both() { "$1" "$2" "$3" && "$4" "$5" "$6"; }
isnt() { [[ "$1" != "$2" ]]; }
below() { (("$1" < "$2")); }

# Whether the panel's card sits wholly on one monitor and touches the target window. The window
# is larger than the card by transparent room for its shadow (PANEL_PADS).
# placement PANEL_JSON WINDOW_JSON prints "ok …" or "bad …".
placement() {
  vm "d_monitors" | jq -r --argjson p "$1" --argjson w "$2" "${PANEL_PADS[@]}" '
    ($p.at[0] + $side) as $x | ($p.at[1] + $top) as $y | ($p.size[0] - 2 * $side) as $pw | ($p.size[1] - $top - $bottom) as $ph
    | [.[] | select($x >= .x and $y >= .y and $x + $pw <= .x + .width and $y + $ph <= .y + .height)] as $on
    | ($x < $w.at[0] + $w.size[0] and $x + $pw > $w.at[0] and $y < $w.at[1] + $w.size[1] and $y + $ph > $w.at[1]) as $touches
    | (if ($on | length) > 0 and $touches then "ok" else "bad" end)
      + " card \($pw)x\($ph) at \($x),\($y) on \(if ($on | length) > 0 then $on[0].name else "no single monitor" end); window at \($w.at[0]),\($w.at[1]) \($w.size[0])x\($w.size[1])"'
}

# Whether the card is next to where it should open, whichever rule applies (capture.rs, anchor):
# the selection if the app reports a position inside its window, else the pointer if it's over the
# window, else near the window's top-left corner. A Wayland app's position is relative to its
# window, and only an XWayland app's is on screen. "Next to" allows for the card's gap, for a line
# of text and for being kept on screen.
# next_to PANEL_JSON WINDOW_JSON RECT_JSON_OR_null POINTER_JSON prints "ok …" or "bad …".
next_to() {
  jq -nr --argjson p "$1" --argjson w "$2" --argjson rect "$3" --argjson pointer "$4" "${PANEL_PADS[@]}" '
    def inside($x; $y): $x >= $w.at[0] and $x < $w.at[0] + $w.size[0] and $y >= $w.at[1] and $y < $w.at[1] + $w.size[1];
    def max2($a; $b): if $a > $b then $a else $b end;
    (if $rect == null then null elif $w.xwayland then $rect else [$rect[0] + $w.at[0], $rect[1] + $w.at[1], $rect[2], $rect[3]] end) as $selection
    | (if $selection != null and inside($selection[0]; $selection[1]) then {kind: "selection", at: $selection}
       elif inside($pointer[0]; $pointer[1]) then {kind: "pointer", at: [$pointer[0] - 24, $pointer[1] - 10, 1, 20]}
       else {kind: "window corner", at: [$w.at[0] + 24, $w.at[1] + 48, 1, 20]} end) as $want
    | ($p.at[0] + $side) as $x | ($p.at[1] + $top) as $y | ($p.size[0] - 2 * $side) as $pw | ($p.size[1] - $top - $bottom) as $ph
    | max2(max2($x - ($want.at[0] + $want.at[2]); $want.at[0] - ($x + $pw)); 0) as $across
    | max2(max2($y - ($want.at[1] + $want.at[3]); $want.at[1] - ($y + $ph)); 0) as $down
    | (if $across <= 40 and $down <= 48 then "ok" else "bad" end)
      + " card \($pw)x\($ph) at \($x),\($y); \($want.kind) at \($want.at | map(floor) | join(",")): \($across) across, \($down) down"'
}

# Steps --------------------------------------------------------------------------------------

boot() {
  begin_case boot "roll back to $SNAPSHOT and start"
  local status
  status="$(px "qm status $VMID" | awk '{print $2}')"
  if [[ "$status" == running ]]; then
    # Omarchy's session ignores the ACPI power button, so shut down from inside.
    vm "sudo systemctl poweroff" > /dev/null 2>&1 || true
    for _ in $(seq 60); do [[ "$(px "qm status $VMID" | awk '{print $2}')" == stopped ]] && break; sleep 2; done
    [[ "$(px "qm status $VMID" | awk '{print $2}')" == stopped ]] || px "qm stop $VMID"
  fi
  "${SSH[@]}" -O exit "$VM" 2> /dev/null || true
  px "qm rollback $VMID $SNAPSHOT && qm start $VMID" > /dev/null
  local up=0
  for _ in $(seq 90); do
    if "${SSH[@]}" -o ConnectTimeout=3 "$VM" 'systemctl --user show-environment | grep -q HYPRLAND_INSTANCE_SIGNATURE && hyprctl -i 0 monitors > /dev/null 2>&1' 2> /dev/null; then up=1; break; fi
    sleep 2
  done
  check "the virtual machine is back at $SNAPSHOT with the desktop running" "$up"
  [[ "$up" == 1 ]] || exit 1
  sleep 5  # the bar and portals finish starting
  end_case
}

install() {
  begin_case install "copy the tests and install SuperEditr"
  COPYFILE_DISABLE=1 tar --no-xattrs -C "$ROOT/tests/ui/linux" -cf - . -C "$ROOT/tests/ui/composers" composers.bundle.js |
    "${SSH[@]}" "$VM" 'rm -rf ~/supereditr-smoke && mkdir -p ~/supereditr-smoke && tar -C ~/supereditr-smoke -xf -'
  # Downloaded first: pacman -U of an address also asks for a signature file, which a private
  # repository may not have.
  vm "app_quit; rm -rf ~/.config/app.supereditr ~/.local/state/supereditr /tmp/smoke-pkgs; mkdir -p /tmp/smoke-pkgs
    (cd /tmp/smoke-pkgs && for url in $PACKAGE $DEPS; do curl -fsSO \"\$url\" || echo \"couldn't download \$url\"; done
     sudo pacman -U --noconfirm ./*.pkg.tar.zst) > \$OUT/pacman.log 2>&1; echo \$?" | {
    read -r status
    check "pacman installs the package" "$(ok is "$status" 0)" "$(basename "$PACKAGE")"
  }
  note "installed: $(vm 'pacman -Q supereditr-bin gnome-text-editor fcitx5-hangul 2> /dev/null | tr "\n" " "')"
  note "desktop: $(vm 'd_name'), $(vm 'd_monitors')"
  end_case
}

first_run() {
  begin_case first-run "first launch, Set up Omarchy, and the next start"
  vm 'app_start'
  local settings
  settings="$(vm 'wait_for_window "^supereditr \| SuperEditr Settings$" 15')"
  check "the first launch opens Settings" "$(ok isnt "$settings" null)"
  check "diagnostic logs are off on first launch" "$(ok vm 'test ! -e "$LOG" && test ! -e "${LOG%.log}.old.log"')"
  local binds
  binds="$(vm 'for _ in $(seq 50); do [ "$(d_binds)" -ge 2 ] && break; sleep 0.2; done; d_binds')"
  check "SuperEditr adds its two binds" "$(ok is "$binds" 2)" "$binds binds"
  vm 'sleep 2; shot 01-first-run'
  # Set up Omarchy, as the setup page's buttons do it, once the window is on the accessibility bus.
  vm 'for _ in $(seq 30); do python3 $SMOKE/probe.py press "SuperEditr Settings" "Set up Omarchy…" | grep -q pressed && break; sleep 0.5; done' > /dev/null
  sleep 1
  local made
  made="$(vm 'python3 $SMOKE/probe.py press "SuperEditr Settings" "Make these changes"; sleep 2; shot 02-set-up-omarchy;
    grep -c -- --force-renderer-accessibility ~/.config/chromium-flags.conf; test -f ~/.config/autostart/supereditr.desktop && echo autostart')"
  check "Set up Omarchy adds the Chromium flag and open at login" "$(ok both has "$made" autostart has "$made" "^[1-9]")" "$(tr '\n' ' ' <<< "$made")"
  local vs_code_flag
  vs_code_flag="$(vm 'grep -c -- --force-renderer-accessibility ~/.config/code-flags.conf')"
  check "Set up Omarchy adds the VS Code flag" "$(ok is "$vs_code_flag" 1)" "$vs_code_flag"
  # With no AI, Get Started's badge offers Set up AI, and so does a line on Styles, where only
  # Proofread works. Each opens Models.
  local no_ai
  no_ai="$(vm 'python3 $SMOKE/probe.py press "SuperEditr Settings" "Set up AI"; sleep 1
    python3 $SMOKE/probe.py press "SuperEditr Settings" "Styles"; sleep 1; shot 03-no-ai-styles
    python3 $SMOKE/probe.py press "SuperEditr Settings" "Set up AI"')"
  check "with no AI, Get Started offers Set up AI" "$(ok has "$(sed -n 1p <<< "$no_ai")" '"pressed": true')" "$(sed -n 1p <<< "$no_ai")"
  check "with no AI, Styles offers Set up AI" "$(ok has "$(sed -n 3p <<< "$no_ai")" '"pressed": true')" "$(sed -n 3p <<< "$no_ai")"
  # The tests read the diagnostic log and need foot reviewed as a copy-only app.
  check "enable diagnostic logging and foot reviews for smoke tests" "$(ok vm 'app_quit
    jq ".diagnostic_log = true | .excluded_apps -= [\"foot\"]" "$SETTINGS" > "$SETTINGS.new" &&
    mv "$SETTINGS.new" "$SETTINGS"')"
  local mark decided opened
  mark="$(vm log_mark)"
  vm 'app_start'
  # SuperEditr's line on whether Settings opens is its decision. The window is looked for after it,
  # and no sooner than before: once the binds are there, and 3 s more.
  decided="$(vm "wait_log $mark 'start: Settings ' 15")"
  opened="$(vm 'for _ in $(seq 40); do [ "$(d_binds)" -ge 2 ] && break; sleep 0.2; done; sleep 3; d_addr "^supereditr \| SuperEditr Settings$"')"
  check "once Omarchy is set up, the next start doesn't open Settings" "$(ok both has "$decided" "start: Settings stays closed" is "$opened" null)" "${decided#* }"
  [[ "$opened" == null ]] || vm "d_focus $opened; hyprctl dispatch 'hl.dsp.window.close({ window = \"address:$opened\" })' > /dev/null"
  end_case
}

# The DevTools port of the Chromium the test runs now.
CDP=9222
start_chromium() {
  # $1 port, $2 profile name, $3 extra flags, $4 binary
  CDP="$1"
  vm "pkill -x chromium; sleep 1; d_exec \"${4:-chromium} $3 --remote-debugging-port=$1 --user-data-dir=\$SMOKE/$2 --no-first-run --no-default-browser-check --password-store=basic file://\$SMOKE/fields.html\""
  vm "for _ in \$(seq 60); do CDP_PORT=$1 cdp 'document.readyState' 2> /dev/null | grep -q complete && break; sleep 0.5; done; wait_for_window '^chromium(-browser)? \\| SuperEditr smoke fields' 10 > /dev/null; sleep 3"
}

# The user's clipboard before a replacement: "html" (a Chromium copy, about nine types, with the
# test page open), "image" (a PNG) or "text".
set_clipboard() {
  case "$1" in
    html)
      # A popup from the test page, so it opens in the Chromium already running (with CDP_PORT).
      vm "CDP_PORT=$CDP cdp \"window.open('clipboard.html', 'clip', 'popup,width=500,height=200') !== null\" > /dev/null
        c=\$(wait_for_window \"Rhyan's clipboard\" 10); d_focus \$c; sleep 0.5; d_keys \$c CTRL A; sleep 0.2; d_keys \$c CTRL C; sleep 0.5
        hyprctl dispatch \"hl.dsp.window.close({ window = \\\"address:\$c\\\" })\" > /dev/null; sleep 0.5" ;;
    # wl-copy stays behind to serve the copy: without its output redirected, SSH waits for it.
    image) vm 'wl-copy --type image/png < /usr/share/icons/hicolor/128x128/apps/supereditr.png > /dev/null 2>&1; sleep 0.3' ;;
    text) vm "wl-copy 'Rhyan wrote this himself.' < /dev/null > /dev/null 2>&1; sleep 0.3" ;;
  esac
}

# wait_replaced MARK APP_ID SECONDS prints the line that says how a replacement in the app ended
# (log_lines.rs, Replaced), or nothing. Other lines start "replace APP_ID: " too, such as one about
# the clipboard after a paste, and come before it: a wait for the bare prefix would take one of them.
wait_replaced() {
  local mark="$1" app="$2" seconds="$3"
  vm "wait_log $mark 'replace $app: (applied|copy-only|uncertain|clipboard kept) ' $seconds"
}

# review_and_apply CASE_LABEL WINDOW_REGEX APP_ID SHOT [apply|copy]: presses the review shortcut over
# the selection in the window in front, waits for a suggestion and presses Alt+Enter. Sets
# REVIEW_PANEL, REVIEW_READ and REVIEW_RESULT.
review_and_apply() {
  local label="$1" window="$2" app="$3" name="$4" mode="${5:-apply}" mark win panel_ms text where rect pointer
  mark="$(vm log_mark)"
  win="$(vm "d_active")"
  rect="$(vm "field $(jq -r .pid <<< "$win") | jq -c '.selection_rect // null'")"
  pointer="$(vm d_cursor)"
  key meta_l-alt-e
  panel_ms="$(vm 'wait_panel 6')"
  check "$label: the review shortcut opens the panel with focus" "$(ok isnt "$panel_ms" none)" "after $panel_ms ms (including the key press)"
  REVIEW_READ="$(vm "wait_log $mark 'shortcut $app: ' 3")"
  if [[ "$panel_ms" == none ]]; then REVIEW_RESULT=""; return; fi
  text="$(vm "wait_panel_text '[0-9]+ changes?' 15")"
  check "$label: the panel shows a fix" "$(ok has "$text" "[0-9]+ changes?")" "${text:0:120}"
  # The compositor can lose a resize or move made while it maps the panel, and SuperEditr puts it
  # back within moments (overlay.rs, keep_placed): the panel gets two seconds to be whole and in place.
  local whole try
  for try in 1 2 3 4 5 6 7 8; do
    REVIEW_PANEL="$(vm panel_placed)"
    where="$(placement "$REVIEW_PANEL" "$win")"
    whole="$(vm panel_whole)"
    if has "$where" "^ok" && has "$whole" "^ok"; then break; fi
    sleep 0.25
  done
  check "$label: the panel is on one monitor, over the app" "$(ok has "$where" "^ok")" "${where#* } (look $try)"
  check "$label: the panel's window is as tall as its card" "$(ok has "$whole" "^ok")" "${whole#* }"
  where="$(next_to "$REVIEW_PANEL" "$win" "${rect:-null}" "$pointer")"
  check "$label: the panel is next to what was reviewed" "$(ok has "$where" "^ok")" "${where#* }"
  vm "shot $name-review"
  [[ "$window" == "-" ]] || true
  if [[ "$mode" == copy ]]; then
    # Alt+Enter only ever replaces: where it can't, the panel says so and stays open, and Ctrl+C
    # copies the fix.
    local before after
    before="$(vm clip_digest)"
    key alt-ret
    text="$(vm "wait_panel_text 'Nothing replaced' 3")"
    check "$label: Alt+Enter says nothing was replaced" "$(ok has "$text" "Nothing replaced")" "${text:0:120}"
    after="$(vm 'sleep 0.3; clip_digest')"
    clip_same "$before" "$after" "$label: Alt+Enter leaves the clipboard alone"
    key ctrl-c
    text="$(vm "wait_panel_text 'Copied' 3")"
    check "$label: Ctrl+C in the panel copies the fix" "$(ok has "$text" "Copied")" "${text:0:120}"
    key esc
    REVIEW_RESULT="copy"
  else
    key alt-ret
    REVIEW_RESULT="$(wait_replaced "$mark" "$app" 6)"
  fi
  vm 'wait_closed 3' || true
  sleep 0.5
}

# clip_same BEFORE AFTER LABEL: the same types with the same bytes. A restore may add the
# password-manager hint, so clipboard history doesn't record the user's own copy a second time, and
# either side may be such a restore, so the hint isn't compared.
clip_same() {
  local diff
  diff="$(diff <(grep -v '^x-kde-passwordManagerHint ' <<< "$1") <(grep -v '^x-kde-passwordManagerHint ' <<< "$2") | grep '^[<>]' | head -4 | tr '\n' ' ')"
  check "$3" "$(ok both is "$diff" "" isnt "$1" "")" "$(wc -l <<< "$1" | tr -d ' ') types${diff:+; differs: $diff}"
}

chromium_cases() {
  begin_case chromium "the composers page in Chromium, read through AT-SPI and pasted"
  start_chromium 9222 chrome --force-renderer-accessibility
  local page
  page="$(vm "d_addr '^chromium(-browser)? \\| SuperEditr smoke fields'")"
  vm "shot 10-chromium-page"
  local kinds=(html image text) i=0 id before after value mark how
  for id in plain rich code markdown tiptap lexical slate quill; do
    set_clipboard "${kinds[$((i % 3))]}"
    i=$((i + 1))
    vm "d_focus $page; sleep 0.3; d_cursor_move \$(d_active | jq -r '.at[0] + 300') \$(d_active | jq -r '.at[1] + 200')" > /dev/null
    local selected
    selected="$(vm "cdp_select $id")"
    [[ "$selected" == true ]] || note "$id: couldn't select the field ($selected)"
    sleep 0.4
    before="$(vm clip_digest)"
    mark="$(vm log_mark)"
    review_and_apply "$id" page chromium "11-chromium-$id"
    check "$id: read through AT-SPI, pasting allowed" "$(ok has "$REVIEW_READ" "via AT-SPI.*pasting allowed")" "${REVIEW_READ#* }"
    check "$id: Alt+Enter applies" "$(ok has "$REVIEW_RESULT" ": applied")" "${REVIEW_RESULT#* }"
    value="$(vm "cdp_value $id")"
    case "$id" in
      plain | rich) check "$id: the field holds the fix" "$(ok both has "$value" "They're going" lacks "$value" "Their going")" "${value:0:100}" ;;
      *)
        check "$id: both fixes land" "$(ok both has "$value" "They're going to love" has "$value" "really run")" "$(tr '\n' '/' <<< "${value:0:140}")"
        local state
        state="$(vm "cdp \"document.getElementById('$id-state').textContent\"")"
        note "$id: the page describes the field as $state"
        # A proofread of formatted text is pasted change by change, each over only the words it
        # fixes, so every editor keeps its code, bold, link and paragraphs, whatever it does with
        # pasted HTML.
        how="$(vm "log_since $mark | grep 'paste chromium: ' | cut -d' ' -f2- | tr '\n' ';'")"
        check "$id: the proofread is applied in place" "$(ok has "$how" "applied in place: 2 changes in 2 writes")" "$how"
        check "$id: the code, bold, link and paragraphs are as they were" "$(ok has "$state" "typo=0; code=teh fix\|their going to work; bold=today; links=the notes; paragraphs=3; empty=1")" "${state:0:140}"
        ;;
    esac
    after="$(vm 'sleep 0.3; clip_digest')"
    clip_same "$before" "$after" "$id: the clipboard (${kinds[$(((i - 1) % 3))]}) is restored, every type"
    vm "shot 11-chromium-$id-applied"
  done

  # The formats document: a heading, bold, italics, a link, code, lists, a quote, a code block and a
  # line break, with typos.
  # - "steps": a proofread of five changes away from the edges of the link, bold and code, two of
  #   them in the quote, is pasted in four writes, so every editor keeps every structure, whatever
  #   it does with HTML. Quill shows its code block as plain text, so its proofread also fixes the
  #   code: more writes than are made in place, so its fix replaces the whole selection.
  # - "formats": one fix is a comma right after the link, where editors differ in whether pasted
  #   text joins the link, so the fix replaces the whole selection, with its formatting as HTML.
  # An editor that pastes HTML holds the same structure after a whole-selection fix as before.
  local text structure fixed
  for id in steps-div steps-markdown steps-tiptap steps-lexical steps-slate steps-quill \
    formats-tiptap formats-lexical formats-quill; do
    set_clipboard text
    vm "d_focus $page; sleep 0.3; d_cursor_move \$(d_active | jq -r '.at[0] + 300') \$(d_active | jq -r '.at[1] + 200')" > /dev/null
    selected="$(vm "cdp_select $id")"
    [[ "$selected" == true ]] || note "$id: couldn't select the field ($selected)"
    sleep 0.4
    state="$(vm "cdp \"document.getElementById('$id-state').textContent\"")"
    structure="${state%%; text=*}"
    mark="$(vm log_mark)"
    key meta_l-alt-e
    text="$(vm "wait_panel_text '[0-9]+ changes?' 15")"
    check "$id: the panel shows the fixes" "$(ok has "$text" "[0-9]+ changes?")" "${text:0:120}"
    vm "shot 13-chromium-$id-review"
    key alt-ret
    REVIEW_RESULT="$(wait_replaced "$mark" chromium 10)"
    vm 'wait_closed 3' || true
    sleep 0.5
    how="$(vm "log_since $mark | grep 'paste chromium: ' | cut -d' ' -f2- | tr '\n' ';'")"
    check "$id: Alt+Enter applies" "$(ok has "$REVIEW_RESULT" ": applied")" "${REVIEW_RESULT#* }"
    fixed="fixed the .*Second step.*really good news"
    [[ "$id" == steps-* ]] && fixed="$fixed for the team"
    case "$id" in
      steps-quill) check "$id: more than $MAX_WRITES writes replace the whole selection, with its formatting as HTML" "$(ok both has "$how" "take [0-9]+ writes, more than $MAX_WRITES" has "$how" "goes as HTML")" "$how" ;;
      steps-*) check "$id: the proofread is applied in place, the quote's two changes in one write" "$(ok has "$how" "applied in place: 5 changes in 4 writes")" "$how" ;;
      formats-*) check "$id: the whole selection is replaced, with its formatting as HTML" "$(ok both has "$how" "the whole selection: " has "$how" "goes as HTML")" "$how" ;;
    esac
    state="$(vm "cdp \"document.getElementById('$id-state').textContent\"")"
    check "$id: the fixes land" "$(ok both has "$state" "$fixed" lacks "$state" "you you")" "${state:0:520}"
    check "$id: every structure is kept" "$(ok is "${state%%; text=*}" "$structure")" "was ${structure:0:160}; is ${state%%; text=*}"
    vm "shot 13-chromium-$id-applied"
  done

  # Refused: a password field, and a selection holding a key. The panel's message saying why is
  # SuperEditr's answer: the panel is read once it shows (crates/core's sensitive.rs words the
  # secret's), and no sooner than 1.5 s after the shortcut.
  local refused
  for id in password secret; do
    vm "d_focus $page; sleep 0.2; cdp_select $id" > /dev/null
    set_clipboard text
    vm "d_focus $page; sleep 0.3; cdp_select $id" > /dev/null
    before="$(vm clip_digest)"
    mark="$(vm log_mark)"
    refused='[Pp]assword'
    [[ "$id" == secret ]] && refused='looks like'
    key meta_l-alt-e
    text="$(vm "sleep 1.5; wait_panel_text '$refused' 5")"
    vm "shot 12-chromium-$id"
    if [[ "$id" == password ]]; then
      check "password: the review is refused" "$(ok both lacks "$text" "[0-9] changes?" has "$text" "[Pp]assword")" "panel: ${text:0:120}; log: $(vm "log_since $mark | grep 'shortcut chromium' | cut -d' ' -f2- | head -1")"
    else
      check "secret: the review is refused" "$(ok both lacks "$text" "[0-9] changes?" has "$text" "looks like")" "panel: ${text:0:140}"
    fi
    key esc
    vm 'wait_closed 3' || true
    after="$(vm clip_digest)"
    clip_same "$before" "$after" "$id: the clipboard is untouched"
  done
  vm 'pkill -x chromium' || true
  end_case
}

chromium_plain_case() {
  begin_case chromium-plain "Chromium without accessibility: a guarded copy, copy-only"
  # The binary itself, which skips ~/.config/chromium-flags.conf and so the accessibility flag.
  start_chromium 9223 chrome-plain "" /usr/lib/chromium/chromium
  local page before during after
  page="$(vm "d_addr '^chromium(-browser)? \\| SuperEditr smoke fields'")"
  set_clipboard html
  vm "d_focus $page; sleep 0.3; CDP_PORT=9223 cdp_select plain" > /dev/null
  before="$(vm clip_digest)"
  # Started as the binary itself, Chromium names its windows chromium-browser.
  review_and_apply "plain Chromium" page chromium-browser 20-chromium-plain copy
  check "plain Chromium: read with a guarded copy, copy-only" "$(ok has "$REVIEW_READ" "guarded copy.*copy-only")" "${REVIEW_READ#* }"
  during="$(vm clip_text)"
  check "plain Chromium: the clipboard holds the fix" "$(ok has "$during" "They're going")" "clipboard: ${during:0:80}"
  after="$(vm "CDP_PORT=9223 cdp_value plain")"
  check "plain Chromium: the field is unchanged" "$(ok has "$after" "Their going")" "${after:0:80}"
  note "the clipboard held $(wc -l <<< "$before" | tr -d ' ') types before the review"
  vm 'pkill -x chromium' || true
  end_case
}

foot_case() {
  begin_case foot "foot: a fresh terminal selection, read with a guarded copy, copy-only"
  vm "pkill -x foot; echo 'Their going to love this, and it work good.' > /tmp/smoke-foot.txt
    d_exec \"foot -T smoke-foot -e sh -c 'cat /tmp/smoke-foot.txt; exec sh'\""
  local f before mark during after read text
  f="$(vm 'wait_for_window "^foot \| smoke-foot" 10')"
  # Nothing is selected in the new terminal. Give it a recent copy made outside foot.
  vm "d_focus $f; sleep 0.5"
  set_clipboard text
  check "foot: the clipboard holds unrelated text before the shortcut" "$(ok is "$(vm clip_text)" "Rhyan wrote this himself.")"
  before="$(vm clip_digest)"
  mark="$(vm log_mark)"
  key meta_l-alt-e
  text="$(vm "wait_panel_text 'hold Shift' 5")"
  read="$(vm "wait_log $mark 'shortcut foot: ' 3")"
  check "foot: a recent copy without a terminal selection shows selection guidance" "$(ok both has "$text" "hold Shift" has "$read" "hold Shift")" "${read#* }"
  clip_same "$before" "$(vm clip_digest)" "foot: the recent clipboard copy survives the timeout"
  key esc
  vm 'wait_closed 3' || true

  # foot's keyboard search selects text: Ctrl+Shift+R, the first word, then Ctrl+W per extra word.
  vm "d_focus $f; sleep 0.5; d_keys $f 'CTRL SHIFT' R; sleep 0.2; for k in T h e i r; do d_keys $f '' \$k; done
    for _ in 1 2 3 4; do d_keys $f CTRL W; done; sleep 0.2; d_keys $f '' Return; sleep 0.3"
  set_clipboard image
  vm "d_focus $f; sleep 0.3"
  before="$(vm clip_digest)"
  mark="$(vm log_mark)"
  key meta_l-alt-e
  vm 'wait_panel 6' > /dev/null || true
  read="$(vm "wait_log $mark 'shortcut foot: ' 3")"
  check "foot: read with a guarded copy (Ctrl+Insert), copy-only" "$(ok has "$read" "guarded copy.*copy-only")" "${read#* }"
  during="$(vm 'sleep 0.5; clip_digest')"
  clip_same "$before" "$during" "foot: the clipboard is restored after the copy, every type"
  text="$(vm "wait_panel_text '[0-9]+ changes?' 15")"
  check "foot: the panel shows a fix" "$(ok has "$text" "[0-9]+ changes?")" "${text:0:100}"
  vm 'shot 30-foot-review'
  local cleared
  cleared="$(vm clip_digest)"
  key alt-ret
  text="$(vm "wait_panel_text 'Nothing replaced' 3")"
  check "foot: Alt+Enter says nothing was replaced" "$(ok has "$text" "Nothing replaced")" "${text:0:120}"
  clip_same "$cleared" "$(vm 'sleep 0.3; clip_digest')" "foot: Alt+Enter leaves the clipboard alone"
  key ctrl-c
  vm "wait_panel_text 'Copied' 3" > /dev/null || true
  key esc
  vm 'wait_closed 3' || true
  after="$(vm 'sleep 0.3; clip_text')"
  check "foot: Ctrl+C copies the fix, and nothing is typed into the terminal" "$(ok has "$after" "They're going")" "clipboard: ${after:0:80}; $(vm "log_since $mark | grep -c 'replace foot'") replace attempts"
  vm 'shot 31-foot-after; pkill -x foot' || true
  end_case
}

SAMPLE="Their going to love this, and it work good. See you tomorow."

start_editor() {
  # $1 extra environment (GDK_BACKEND=x11), $2 file name
  # Without its saved session, the editor reopens neither earlier files nor their unsaved drafts.
  vm "editor_quit; rm -rf ~/.local/share/org.gnome.TextEditor; printf '%s' \"$SAMPLE\" > /tmp/$2; sleep 0.5
    d_exec '${1:+env $1 }gnome-text-editor --standalone --ignore-session /tmp/$2'
    e=\$(wait_for_window '^(org.gnome.TextEditor|gnome-text-editor) \\| $2' 15); d_focus \$e
    for _ in \$(seq 30); do field \$(d_pid \$e) | jq -e '.chars > 0' > /dev/null && break; sleep 0.3; done; echo \$e"
}

editor_cases() {
  begin_case editor "gnome-text-editor: applied, verified, one undo; quick fix"
  local e pid before after value mark result
  e="$(start_editor "" smoke-sample.txt | tail -1)"
  pid="$(vm "d_pid $e")"
  check "gnome-text-editor opens" "$(ok both isnt "$e" null isnt "$pid" "")" "$(vm d_active)"
  set_clipboard image
  vm "d_focus $e; sleep 0.3; select_all $e; sleep 0.3"
  before="$(vm clip_digest)"
  review_and_apply "gnome-text-editor" "$e" org.gnome.TextEditor 40-editor
  check "gnome-text-editor: read through AT-SPI, pasting allowed" "$(ok has "$REVIEW_READ" "via AT-SPI.*pasting allowed")" "${REVIEW_READ#* }"
  check "gnome-text-editor: Alt+Enter applies, verified through AT-SPI" "$(ok has "$REVIEW_RESULT" ": applied")" "${REVIEW_RESULT#* }"
  value="$(vm "field $pid | jq -r .text")"
  check "gnome-text-editor: the document holds the fix" "$(ok both has "$value" "They're going" has "$value" tomorrow)" "${value:0:100}"
  after="$(vm 'sleep 0.3; clip_digest')"
  clip_same "$before" "$after" "gnome-text-editor: the clipboard (image) is restored"
  vm "d_keys $e CTRL Z; sleep 0.5"
  # A slow undo gets three seconds more; a second Ctrl+Z is never pressed.
  for _ in 1 2 3 4 5 6; do
    value="$(vm "field $pid | jq -r .text")"
    [[ "$value" == "$SAMPLE" ]] && break
    sleep 0.5
  done
  check "gnome-text-editor: one undo puts the original back" "$(ok is "$value" "$SAMPLE")" "${value:0:100}"
  vm 'shot 41-editor-undone'

  # The footer's replace key is a button: pressing it does what Alt+Enter does.
  vm "d_focus $e; sleep 0.3; select_all $e; sleep 0.3"
  mark="$(vm log_mark)"
  key meta_l-alt-e
  vm 'wait_panel 6' > /dev/null || true
  vm "wait_panel_text '[0-9]+ changes?' 15" > /dev/null || true
  local pressed
  pressed="$(vm 'python3 $SMOKE/probe.py press "SuperEditr suggestions" "~replace"')"
  check "the footer's replace key is a button" "$(ok has "$pressed" '"pressed": true')" "$pressed; panel: $(vm panel_text | head -c 160)"
  result="$(wait_replaced "$mark" org.gnome.TextEditor 6)"
  check "pressing the replace key applies the fix" "$(ok has "$result" ": applied")" "${result#* }"
  value="$(vm "field $pid | jq -r .text")"
  check "pressing the replace key: the document holds the fix" "$(ok both has "$value" "They're going" has "$value" tomorrow)" "${value:0:100}"
  vm 'wait_closed 3' || true
  vm "d_keys $e CTRL Z; sleep 0.5"
  vm 'shot 41b-editor-replace-key'

  # Quick fix: no panel, the fix goes straight in.
  vm "d_focus $e; sleep 0.3; select_all $e; sleep 0.3"
  mark="$(vm log_mark)"
  key meta_l-alt-r
  result="$(wait_replaced "$mark" org.gnome.TextEditor 10)"
  check "quick fix: applies without a review" "$(ok has "$result" ": applied")" "${result#* }"
  value="$(vm "field $pid | jq -r .text")"
  check "quick fix: the document holds the fix" "$(ok has "$value" "They're going")" "${value:0:100}"
  vm 'shot 42-editor-quick-fix'
  end_case
}

placement_case() {
  begin_case placement "the panel opens by the selection (or the pointer), on screen and over the app"
  local e corner x y panel win where rect selected after try
  e="$(vm "d_addr '^org.gnome.TextEditor'")"
  [[ "$e" != null ]] || e="$(start_editor "" smoke-sample.txt | tail -1)"
  vm "d_focus $e; sleep 0.3; d_keys $e CTRL Z; sleep 0.3; select_all $e"
  win="$(vm d_active)"
  for corner in top-left bottom-right; do
    if [[ "$corner" == top-left ]]; then
      x="$(jq -r '.at[0] + 60' <<< "$win")" y="$(jq -r '.at[1] + 80' <<< "$win")"
    else
      x="$(jq -r '.at[0] + .size[0] - 40' <<< "$win")" y="$(jq -r '.at[1] + .size[1] - 40' <<< "$win")"
    fi
    vm "d_cursor_move $x $y"
    rect="$(vm "field $(jq -r .pid <<< "$win") | jq -c '.selection_rect // null'")"
    selected="$(vm "field $(jq -r .pid <<< "$win") | jq -c '.selection // null'")"
    key meta_l-alt-e
    vm 'wait_panel 6' > /dev/null || true
    sleep 0.5
    # As in review_and_apply: SuperEditr puts back a move the compositor lost while mapping the
    # panel, so it gets two seconds more to be in place.
    for try in 1 2 3 4 5 6 7 8; do
      panel="$(vm panel_placed)"
      where="$(placement "$panel" "$win")"
      has "$where" "^ok" && break
      sleep 0.25
    done
    check "pointer at the $corner: the panel is on screen, over the app" "$(ok has "$where" "^ok")" "pointer $x,$y; ${where#* } (look $try)"
    where="$(next_to "$panel" "$win" "${rect:-null}" "[$x,$y]")"
    check "pointer at the $corner: the panel is next to what was reviewed" "$(ok has "$where" "^ok")" "${where#* }"
    vm "shot 45-placement-$corner"
    key esc
    vm 'wait_closed 3' || true
    # The text may have been selected for something else: closing the panel leaves it selected.
    after="$(vm "sleep 0.5; field $(jq -r .pid <<< "$win") | jq -c '.selection // null'")"
    check "pointer at the $corner: Esc closes the panel and leaves the text selected" "$(ok both isnt "$selected" null is "$after" "$selected")" "selection $selected before, $after after"
  done
  # A notice has no selection to go by. It stays at the pointer after the panel takes focus, which
  # can move the pointer. Nothing is selected in a new terminal, so it gets one. It runs sh, as in
  # foot_case: the login shell's prompt can retitle the window before wait_for_window sees it.
  vm "d_exec \"foot -T smoke-notice -e sh\""
  local terminal
  terminal="$(vm 'wait_for_window "^foot \| smoke-notice" 10')"
  win="$(vm "d_focus $terminal; sleep 0.5; d_active")"
  x="$(jq -r '.at[0] + 60' <<< "$win")" y="$(jq -r '.at[1] + 80' <<< "$win")"
  vm "d_cursor_move $x $y"
  key meta_l-alt-e
  vm 'wait_panel 6' > /dev/null || true
  sleep 1
  panel="$(vm panel_placed)"
  where="$(next_to "$panel" "$win" null "[$x,$y]")"
  check "with nothing selected, the notice stays at the pointer" "$(ok has "$where" "^ok")" "${where#* }"
  vm 'shot 45-placement-notice'
  key esc
  vm 'wait_closed 3' || true
  # Closed by its command line, not by address: a terminal left open takes half the screen from
  # every case after this one. uwsm starts it through systemd-run, which gives foot's full path;
  # the ^ keeps the pattern off the shell running pgrep.
  vm 'for p in $(pgrep -f "^([^ ]*/)?foot -T smoke-notice "); do kill "$p"
    for _ in $(seq 30); do hyprctl clients -j | jq -e --argjson p "$p" "any(.pid == \$p)" > /dev/null || break; sleep 0.1; done
  done' || true
  end_case
}

# Settings' Try it now box, with Settings on the right of the screen: the box's position is inside
# the window, so a panel placed as if it were on screen opens far to the left of it.
try_it_case() {
  begin_case try-it "Try it now's panel opens at its box, with Settings on the right"
  local e win box panel where page
  e="$(vm "d_addr '^org.gnome.TextEditor'")"
  [[ "$e" != null ]] || e="$(start_editor "" smoke-sample.txt | tail -1)"
  vm "d_focus $e; sleep 0.3"
  vm 'app_start'
  vm 'wait_for_window "^supereditr \| SuperEditr Settings$" 10' > /dev/null
  win="$(vm 'sleep 1; d_windows' | jq -c '[.[] | select(.title == "SuperEditr Settings")][0] | {at, size, xwayland}')"
  check "Settings is on the right of the screen" "$(ok below 300 "$(jq -r '.at[0]' <<< "$win")")" "$win"
  page="$(vm 'for _ in $(seq 20); do python3 $SMOKE/probe.py press "SuperEditr Settings" "Review" | tee /tmp/smoke-press | grep -q pressed && break; python3 $SMOKE/probe.py press "SuperEditr Settings" "Get Started" > /dev/null; sleep 0.5; done; cat /tmp/smoke-press; rm -f /tmp/smoke-press')"
  check "Try it now's Review button can be pressed" "$(ok has "$page" pressed)" "$page"
  vm 'wait_panel_text "[0-9]+ changes?" 15' > /dev/null
  panel="$(vm panel_placed)"
  box="$(vm 'python3 $SMOKE/probe.py editable "SuperEditr Settings"' | jq -c '.rect // null')"
  where="$(next_to "$panel" "$win" "$box" "[-1,-1]")"
  check "the panel is next to the Try it now box" "$(ok has "$where" "^ok .*; selection at")" "box $box; ${where#* }"
  vm 'shot 46-try-it'
  key esc
  vm 'wait_closed 3' || true
  vm "a=\$(d_addr '^supereditr \\| SuperEditr Settings\$'); d_focus \$a; hyprctl dispatch \"hl.dsp.window.close({ window = \\\"address:\$a\\\" })\" > /dev/null"
  end_case
}

reload_case() {
  begin_case reload "hyprctl reload, then a restart of SuperEditr: binds come back, once"
  local mark e binds line
  mark="$(vm log_mark)"
  vm 'd_reload'
  line="$(vm "wait_log $mark 'reloaded its config' 5")"
  binds="$(vm 'sleep 1; d_binds')"
  check "after a reload, the binds are back, once" "$(ok is "$binds" 2)" "$binds binds; ${line#* }"
  e="$(vm "d_addr '^org.gnome.TextEditor'")"
  vm "d_focus $e; sleep 0.3; select_all $e"
  key meta_l-alt-e
  check "after a reload, the shortcut opens a review" "$(ok isnt "$(vm 'wait_panel 6')" none)"
  vm 'shot 50-after-reload'
  key esc
  vm 'wait_closed 3' || true

  vm 'app_quit'
  binds="$(vm 'sleep 0.5; d_binds')"
  check "quitting removes the binds" "$(ok is "$binds" 0)" "$binds binds"
  # SuperEditr's line saying it bound its keys is its decision; the binds are counted after it, and
  # no sooner than before.
  mark="$(vm log_mark)"
  vm 'app_start'
  line="$(vm "wait_log $mark 'Hyprland: bound [0-9]+ keys' 10")"
  binds="$(vm 'for _ in $(seq 50); do [ "$(d_binds)" -ge 2 ] && break; sleep 0.2; done; sleep 2; d_binds')"
  check "after a restart, the binds are there once" "$(ok both isnt "$line" "" is "$binds" 2)" "$binds binds; ${line#* }"
  vm "d_focus $e; sleep 0.3; select_all $e"
  key meta_l-alt-e
  check "after a restart, the shortcut opens a review" "$(ok isnt "$(vm 'wait_panel 6')" none)"
  key esc
  vm 'wait_closed 3' || true
  end_case
}

# settings_change JQ: quits SuperEditr, changes its settings with jq, and starts it again.
settings_change() {
  vm "app_quit; jq $(printf %q "$1") \"\$SETTINGS\" > \"\$SETTINGS.new\" && mv \"\$SETTINGS.new\" \"\$SETTINGS\" || exit 1
    app_start; for _ in \$(seq 40); do [ \"\$(d_binds)\" -ge 2 ] && break; sleep 0.2; done; sleep 3"
}

# stays_hidden MARK APP_ID DECISION: whether SuperEditr decided to show nothing for a selection made
# after MARK, and shows nothing. DECISION is the pattern of SuperEditr's line saying why, waited for
# for 5 s at most; the panel is looked at after it, and no sooner than 2.5 s after the call (more
# than a selection's settle and a read). Without that line it fails, since nothing shows SuperEditr
# decided anything. Prints the line, or the last automatic line since MARK.
stays_hidden() {
  local started panel line decided left
  started=$(now_ms)
  decided="$(vm "wait_log $1 '$3' 5")"
  left=$((2500 - ($(now_ms) - started)))
  ((left > 0)) && sleep "$(awk -v ms="$left" 'BEGIN { print ms / 1000 }')"
  panel="$(vm d_panel)"
  line="$(vm "log_since $1 | grep -E 'automatic' | tail -1")"
  if [[ -n "$decided" ]]; then echo "${decided#* }"; else echo "no line saying why within 5 s; last: ${line#* }"; fi
  [[ -n "$decided" ]] && has "$panel" '"shown":false' && lacks "$line" "automatic $2: after selection change, shown"
}

automatic_case() {
  begin_case automatic "automatic suggestions: a selection alone shows one, only where SuperEditr may read"
  check "turn automatic suggestions on" "$(ok settings_change '.auto_popup = true')"
  local e mark shown line text panel why

  # gnome-text-editor: select, and press nothing.
  e="$(start_editor "" smoke-automatic.txt | tail -1)"
  mark="$(vm log_mark)"
  vm "select_all $e" > /dev/null
  shown="$(vm 'wait_shown 6')"
  check "gnome-text-editor: a selection shows a suggestion, no shortcut pressed" "$(ok isnt "$shown" none)" "after $shown ms"
  line="$(vm "wait_log $mark 'automatic org.gnome.TextEditor: after selection change, ' 6")"
  check "gnome-text-editor: the log says it was shown" "$(ok has "$line" "automatic org.gnome.TextEditor: after selection change, shown")" "${line#* }"
  text="$(vm "wait_panel_text '[0-9]+ changes?' 15")"
  check "gnome-text-editor: the suggestion shows a fix" "$(ok has "$text" "[0-9]+ changes?")" "${text:0:120}"
  panel="$(vm d_panel)"
  check "gnome-text-editor: the suggestion leaves the keys with the app" "$(ok has "$panel" '"focused":false')" "$panel"
  vm "shot 70-automatic-editor"
  # A key the user types in the app moves its caret, which hides the suggestion.
  key right
  check "typing in the app hides the suggestion" "$(ok vm 'wait_closed 3')"
  vm "select_all $e" > /dev/null
  shown="$(vm 'wait_shown 6')"
  check "selecting again shows it again" "$(ok isnt "$shown" none)" "after $shown ms"
  key meta_l-alt-e
  shown="$(vm 'wait_panel 3')"
  check "the review shortcut gives the suggestion the keys" "$(ok isnt "$shown" none)" "after $shown ms"
  key esc
  check "then Esc closes it" "$(ok vm 'wait_closed 3')"
  vm editor_quit

  # Chromium, with its accessibility flag: read through AT-SPI.
  start_chromium 9222 chrome --force-renderer-accessibility
  vm "d_focus \$(d_addr '^chromium(-browser)? \\| SuperEditr smoke fields'); sleep 0.5" > /dev/null
  mark="$(vm log_mark)"
  vm "cdp_select plain" > /dev/null
  shown="$(vm 'wait_shown 6')"
  check "Chromium: a selection in a text field shows a suggestion, no shortcut pressed" "$(ok isnt "$shown" none)" "after $shown ms"
  line="$(vm "wait_log $mark 'automatic chromium: after selection change, ' 6")"
  check "Chromium: the log says it was shown" "$(ok has "$line" "automatic chromium: after selection change, shown")" "${line#* }"
  vm "shot 71-automatic-chromium"
  vm "cdp \"document.getElementById('plain').setSelectionRange(0, 0)\"" > /dev/null
  # Only a suggestion that showed can be hidden.
  local hidden=0
  [[ "$shown" != none ]] && vm 'wait_closed 3' && hidden=1
  check "Chromium: clearing the selection hides the suggestion" "$hidden" "$([[ "$shown" == none ]] && echo "none was showing")"

  # A password field shows nothing, and the log says its selection was seen and not read.
  mark="$(vm log_mark)"
  vm "cdp_select password" > /dev/null
  why="$(stays_hidden "$mark" chromium 'skipped: the selection couldn.t be read .SuperEditr doesn.t read password fields')"
  hidden=$((! $?))
  line="$(vm "wait_log $mark 'skipped: the selection couldn.t be read .SuperEditr doesn.t read password fields' 1")"
  check "Chromium: a password field shows nothing" "$hidden" "${why:-no automatic line}"
  check "Chromium: the log says the password field wasn't read" "$(ok isnt "$line" "")" "${line#* }"

  # An excluded app shows nothing.
  check "exclude Chromium" "$(ok settings_change '.excluded_apps += ["chromium"]')"
  vm "d_focus \$(d_addr '^chromium(-browser)? \\| SuperEditr smoke fields'); sleep 0.5" > /dev/null
  mark="$(vm log_mark)"
  vm "cdp_select rich" > /dev/null
  why="$(stays_hidden "$mark" chromium 'skipped: the app is excluded')"
  check "an excluded app shows nothing" "$(($? == 0))" "${why:-no automatic line}"
  line="$(vm "wait_log $mark 'skipped: the app is excluded' 1")"
  check "an excluded app: the selection is skipped" "$(ok has "$line" "skipped: the app is excluded")" "${line#* }"
  check "include Chromium again" "$(ok settings_change '.excluded_apps -= ["chromium"]')"

  # Chromium without its accessibility flag: AT-SPI can't read it, and nothing is ever copied.
  # This Chromium reports no selection, so SuperEditr hears of none and has nothing to decide. The
  # panel is looked at 2.5 s after the selection (more than a selection's settle and a read); then
  # the review shortcut's read is the sign SuperEditr was running and following the desktop all
  # along, and no suggestion may have shown before it.
  start_chromium 9223 chrome-plain "" /usr/lib/chromium/chromium
  vm "d_focus \$(d_addr '^chromium(-browser)? \\| SuperEditr smoke fields'); sleep 0.5" > /dev/null
  mark="$(vm log_mark)"
  vm "CDP_PORT=9223 cdp_select plain" > /dev/null
  sleep 2.5
  panel="$(vm d_panel)"
  key meta_l-alt-e
  line="$(vm "wait_log $mark 'shortcut chromium-browser: ' 6")"
  why="$(vm "log_since $mark | sed '/ shortcut chromium-browser: /q' | grep -E 'automatic' | tail -1")"
  hidden=0
  [[ -n "$line" ]] && has "$panel" '"shown":false' && lacks "$why" "automatic chromium-browser: after selection change, shown" && hidden=1
  check "a field AT-SPI can't read shows nothing" "$hidden" \
    "${why:+last automatic line: ${why#* }; }$(if [[ -n "$line" ]]; then echo "then ${line#* }"; else echo "the shortcut wrote no read line within 6 s"; fi)"
  key esc
  vm 'wait_closed 3' || true

  vm 'pkill -x chromium' || true
  check "turn automatic suggestions off again" "$(ok settings_change '.auto_popup = false')"
  end_case
}

# Hard cases ---------------------------------------------------------------------------------

source "$ROOT/tests/ui/linux/hard-cases.sh"

# Run ----------------------------------------------------------------------------------------

STARTED=$(now_ms)
log "SuperEditr Linux smoke tests, desktop $DESKTOP, $(date -u +%Y-%m-%dT%H:%MZ)" "package $PACKAGE"
[[ -n "$SNAPSHOT" ]] && boot
if [[ "$KEEP" == 1 ]]; then
  begin_case fixture "use the existing install with diagnostic logging"
  COPYFILE_DISABLE=1 tar --no-xattrs -C "$ROOT/tests/ui/linux" -cf - . -C "$ROOT/tests/ui/composers" composers.bundle.js |
    "${SSH[@]}" "$VM" 'mkdir -p ~/supereditr-smoke && tar -C ~/supereditr-smoke -xf -'
  check "enable diagnostic logging for smoke tests" "$(ok vm '
    if ! jq -e ".diagnostic_log == true" "$SETTINGS" > /dev/null; then
      app_quit
      jq ".diagnostic_log = true" "$SETTINGS" > "$SETTINGS.new" &&
        mv "$SETTINGS.new" "$SETTINGS" || exit 1
    fi
    app_running || app_start')"
  sleep 2
  end_case
else
  install
  first_run
fi
wants chromium && chromium_cases
wants chromium-plain && chromium_plain_case
wants foot && foot_case
wants editor && editor_cases
wants placement && placement_case
wants try-it && try_it_case
wants reload && reload_case
wants automatic && automatic_case
if [[ "$HARD" == 1 ]]; then hard_cases; fi

mkdir -p "$OUT/shots"
"${SSH[@]}" "$VM" 'tar -C ~/supereditr-smoke/out -cf - .' | tar -C "$OUT/shots" -xf -
# capture.old.log first: the log moves there when it grows past 256 KB.
vm 'cat "${LOG%.log}.old.log" "$LOG" 2> /dev/null' > "$OUT/capture.log" || true
# SuperEditr's watchdog logs each time its main thread goes 5 s without answering.
begin_case watchdog "SuperEditr's main thread kept answering"
check "the app wrote a diagnostic log after opt-in" "$(ok test -s "$OUT/capture.log")"
stalls="$(grep -F -e "main thread hasn’t answered" -e "main thread answered late" "$OUT/capture.log" || true)"
check "the main thread never went 5 s without answering" "$(ok [ -z "$stalls" ])" "${stalls:0:400}"
end_case
timings
log "" "$PASSED passed, $FAILED failed in $((($(now_ms) - STARTED) / 1000)) s"
((FAILED == 0))
