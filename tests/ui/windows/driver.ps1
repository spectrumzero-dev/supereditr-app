# The Windows smoke tests' driver. scripts/ui-smoke-windows.sh copies this folder to the test
# machine and runs it inside the desktop user's own session (admin.ps1 start registers it as a
# scheduled task there): a Windows service or an SSH session has no desktop to drive. It installs SuperEditr,
# then drives real reviews with SendInput key presses, reads windows through UI Automation and the
# browsers' pages through their DevTools ports, and reads what SuperEditr did from its capture.log.
#
#   driver.ps1 -Root C:\SmokeWin [-Only case,case]
#   driver.ps1 -Root C:\SmokeWin -Only warm-up     only opens the apps the tests use, once (--prepare)
#
# Root holds this folder's files, the composer page's bundle and setup.exe, the installer under
# test. Results go to Root\out: results.tsv (case, PASS, FAIL or SKIP, check, milliseconds into the
# case, detail; SKIP for a check whose own step failed before it), summary.txt, timings.tsv (case, seconds; slowest first, then the total), shots\*.png,
# capture.log, and done.txt last.
#
# No AI and no sign-ins: reviews use the built-in rule-based checker (Proofread on English), and the
# Claude Code that Settings finds is fake-claude.cs, which is signed out and can't sign in.
#
# Keep this file ASCII: Windows PowerShell reads a script without a byte-order mark as the system
# code page.
param([string]$Root = 'C:\SmokeWin', [string]$Only = '')
$ErrorActionPreference = 'Continue'
$Only = $Only -replace ',', ' '
$ProgressPreference = 'SilentlyContinue'
[Console]::OutputEncoding = [Text.Encoding]::UTF8
$Out = "$Root\out"
$Shots = "$Out\shots"
New-Item -ItemType Directory -Force $Shots | Out-Null
Add-Type -AssemblyName System.Windows.Forms, System.Drawing, UIAutomationClient, UIAutomationTypes
# The helper programs: kept compiled on a prepared test machine, or compiled now (helpers.ps1).
. "$Root\helpers.ps1"
# Wait-Until and Look-For, through which everything below waits.
. "$Root\waits.ps1"
Add-Type -Path (Helper-Path $Root 'desktop.cs')
# DPI-aware, so screenshots and window sizes are in physical pixels at any display scaling.
[Desk]::SetProcessDPIAware() | Out-Null
[Desk]::ReleaseModifiers()

$App = "$env:LOCALAPPDATA\SuperEditr\supereditr.exe"
$Trace = "$env:LOCALAPPDATA\SuperEditr\Logs\capture.log"
$Settings = "$env:APPDATA\app.supereditr\settings.json"
$Sample = "Their going to love this, and it work good. See you tomorow."
$Chrome = 'C:\Program Files\Google\Chrome\Application\chrome.exe'
$Edge = 'C:\Program Files (x86)\Microsoft\Edge\Application\msedge.exe'
$Arrow = [string][char]0x2192

# Values shared with the app, each pinned to the app's by tests/contracts/driver-constants.json.
# The panel's window, in logical pixels: its width, and the transparent room around the card for its
# shadow at the side and top; the card opens this far below the selection (overlay.rs).
$PanelWidth = 548
$PanelPadSide = 26
$PanelPadTop = 16
$PanelGap = 8
# The most time between the two presses of a double press (double_press.rs).
$DoublePressWindowMs = 300
# How often, at most, SuperEditr checks its keyboard hook while the user is active (key_hook.rs).
$HookProbeEveryMs = 5000

# Results ------------------------------------------------------------------------------------

$script:Case = ''
$script:CaseClock = [Diagnostics.Stopwatch]::StartNew()
$script:Step = 0
$script:Passed = 0
$script:Failed = 0
function Say($line) { $line | Add-Content "$Out\summary.txt" -Encoding UTF8 }
# Each finished case and its seconds, for Write-Timings; OpenCase while one is running.
$script:Timings = @()
$script:OpenCase = ''
function Begin-Case($name, $what) {
  $script:Case = $name
  $script:OpenCase = $name
  $script:CaseClock = [Diagnostics.Stopwatch]::StartNew()
  Say ''; Say "== ${name}: $what"
}
function End-Case {
  $s = $script:CaseClock.Elapsed.TotalSeconds
  $script:Timings += [pscustomobject]@{ Case = $script:Case; Seconds = $s }
  $script:OpenCase = ''
  Say "   ($script:Case took $([int]$s) s)"
}
# The seconds each case took, slowest first, then the whole run's, in summary.txt and timings.tsv.
# A case cut short is marked unfinished.
function Write-Timings($total) {
  $rows = @($script:Timings)
  if ($script:OpenCase) { $rows += [pscustomobject]@{ Case = "$script:OpenCase (unfinished)"; Seconds = $script:CaseClock.Elapsed.TotalSeconds } }
  $rows = @($rows | Sort-Object Seconds -Descending) + @([pscustomobject]@{ Case = 'total'; Seconds = $total })
  $inv = [Globalization.CultureInfo]::InvariantCulture
  Say ''; Say 'Seconds per case, slowest first:'
  foreach ($r in $rows) { Say ('  ' + $r.Seconds.ToString('F1', $inv).PadLeft(7) + ' s  ' + $r.Case) }
  # No byte-order mark and Unix line ends, for the shell that reads it.
  $lines = $rows | ForEach-Object { "$($_.Case)`t$($_.Seconds.ToString('F1', $inv))" }
  [IO.File]::WriteAllText("$Out\timings.tsv", (($lines -join "`n") + "`n"))
}
# One line, short, with no tabs or line breaks, for the results file.
function Flat($text, $max = 200) {
  $t = ("$text" -replace '[\t\r\n]+', ' ').Trim()
  if ($t.Length -gt $max) { $t = $t.Substring(0, $max) + '...' }
  $t
}
function Check($name, $ok, $detail = '') {
  $status = if ($ok) { 'PASS' } else { 'FAIL' }
  if ($ok) { $script:Passed++ } else { $script:Failed++ }
  $d = Flat $detail 300
  Say ("   $status $name" + $(if ($d) { " - $d" } else { '' }))
  "$script:Case`t$status`t$name`t$([int]$script:CaseClock.Elapsed.TotalMilliseconds)`t$d" | Add-Content "$Out\results.tsv" -Encoding UTF8
}
# A check that can't mean anything because a step before it failed: that step's check says so.
function Not-Run($name, $why) {
  $d = Flat $why 300
  Say "   NOT RUN $name - $d"
  "$script:Case`tSKIP`t$name`t$([int]$script:CaseClock.Elapsed.TotalMilliseconds)`t$d" | Add-Content "$Out\results.tsv" -Encoding UTF8
}
function Note($text) { Say "   NOTE $(Flat $text 400)" }
function Wants($name) { -not $Only -or (" $Only " -like "* $name *") }
function Shot($label) {
  $script:Step++
  $name = ('{0:D2}-' -f $script:Step) + ($label -replace '[^A-Za-z0-9]+', '-').Trim('-')
  try { [Desk]::Shot("$Shots\$name.png") } catch { Note "no screenshot ${name}: $_" }
}

# capture.log --------------------------------------------------------------------------------

function Log-Lines { if (Test-Path $Trace) { @(Get-Content $Trace -Encoding UTF8) } else { @() } }
function Log-Mark { (Log-Lines).Count }
function Log-Since($mark) { @(Log-Lines | Select-Object -Skip $mark) }
# The first line after MARK that matches PATTERN, usually within SECS; '' when none. -Plain waits SECS
# and no more, for a line that may not come.
function Wait-Log($mark, $pattern, $secs, [switch]$Plain) {
  $line = { Log-Since $mark | Where-Object { $_ -match $pattern } | Select-Object -First 1 }
  "$(if ($Plain) { Look-For $secs $line } else { Wait-Until "a capture.log line matching '$pattern'" $secs $line })"
}
# A log line without its timestamp.
function Bare($line) { "$line" -replace '^\d+\.\d+ ', '' }

# What waits look at ------------------------------------------------------------------------

# Windows' crash reporter at work on SuperEditr, whose process stays until it's done; '' when none.
function App-Crash {
  $app = @(Get-Process supereditr -ErrorAction SilentlyContinue | ForEach-Object Id)
  $report = Get-CimInstance Win32_Process -Filter "Name='WerFault.exe'" -ErrorAction SilentlyContinue |
    Where-Object { "$($_.CommandLine)" -match ' -p (\d+)' -and $app -contains [int]$Matches[1] } | Select-Object -First 1
  if ($report) { "Windows is reporting a crash of SuperEditr: $($report.CommandLine)" } else { '' }
}
function App-Alive { [bool](Get-Process supereditr -ErrorAction SilentlyContinue) -and -not (App-Crash) }
function Process-Alive($name) { [bool](Get-Process $name -ErrorAction SilentlyContinue) }
# A process's instances, its visible windows and the window in front, as lines for Wait-Until.
function Process-Saw($name) {
  $procs = @(Get-Process $name -ErrorAction SilentlyContinue | ForEach-Object {
    $since = try { $_.StartTime.ToString('HH:mm:ss') } catch { '?' }
    "$($_.Id) (started $since, $([int]$_.CPU) s of CPU, $(if ($_.Responding) { 'responding' } else { 'not responding' }))"
  })
  "${name}.exe: $(if ($procs.Count) { "running as $($procs -join ', ')" } else { "isn't running" })"
  $windows = @([Desk]::Windows($name, '') | ForEach-Object { "'$([Desk]::Title($_))' ($([Desk]::Class($_)))" })
  "its windows: $(if ($windows.Count) { $windows -join ', ' } else { 'none' }); in front: $(Describe-Foreground)"
}
# The same for SuperEditr, with its log's last lines.
function App-Saw {
  Process-Saw supereditr
  $crash = App-Crash
  if ($crash) { $crash }
  $log = @(Log-Lines)
  if ($log.Count) { $log | Select-Object -Last 6 | ForEach-Object { "capture.log: $_" } } else { 'capture.log: none, or empty (it is off until the first run ends)' }
}

# The clipboard ------------------------------------------------------------------------------

# Runs DO until it doesn't throw: another process can hold the clipboard open. Whether it worked.
function Clip-Try($do) {
  [bool](Wait-Until 'the clipboard to open' 2 { try { & $do; $true } catch { $false } } -waitCeiling 30 -waitAlive { $true } -waitSaw { })
}
function Clip-Set($text) {
  if (-not (Clip-Try { [Windows.Forms.Clipboard]::SetText($text) })) { Note "couldn't set the clipboard" }
}
function Clip-Text {
  if (Clip-Try { $script:ClipText = [Windows.Forms.Clipboard]::GetText() }) { $script:ClipText } else { '(clipboard unreadable)' }
}
# A copy with three formats, as a browser's or an editor's is: text, HTML Format (CF_HTML, its offsets
# counted in UTF-8 bytes) and a format of the copying app's own.
function Clip-SetRich($text) {
  $fragment = "<b>$([Net.WebUtility]::HtmlEncode($text))</b>"
  $head = 'Version:0.9{0}StartHTML:{1:D10}{0}EndHTML:{2:D10}{0}StartFragment:{3:D10}{0}EndFragment:{4:D10}{0}'
  $start = "<html><body><!--StartFragment-->"; $end = "<!--EndFragment--></body></html>"
  $length = ($head -f "`r`n", 0, 0, 0, 0).Length
  $utf8 = [Text.Encoding]::UTF8
  $from = $length + $start.Length; $to = $from + $utf8.GetByteCount($fragment)
  $html = ($head -f "`r`n", $length, ($to + $end.Length), $from, $to) + $start + $fragment + $end
  $data = New-Object Windows.Forms.DataObject
  $data.SetData([Windows.Forms.DataFormats]::UnicodeText, $text)
  $data.SetData('HTML Format', [IO.MemoryStream]::new($utf8.GetBytes($html + [char]0)))
  $data.SetData('SuperEditr smoke private', [IO.MemoryStream]::new($utf8.GetBytes("Kyndal's private data for $text")))
  if (-not (Clip-Try { [Windows.Forms.Clipboard]::SetDataObject($data, $true) })) { Note "couldn't set the clipboard" }
}
# The formats Clip-SetRich puts on the clipboard, each with a hash of its contents, for comparing a
# clipboard before and after. Formats Windows makes from others (CF_TEXT, CF_LOCALE) are left out.
function Clip-Digest {
  $read = Clip-Try {
    $data = [Windows.Forms.Clipboard]::GetDataObject()
    $script:ClipParts = foreach ($format in @('UnicodeText', 'HTML Format', 'SuperEditr smoke private')) {
      if (-not $data.GetDataPresent($format, $false)) { "$format absent"; continue }
      $value = $data.GetData($format, $false)
      $bytes = if ($value -is [IO.MemoryStream]) { $value.ToArray() } else { [Text.Encoding]::UTF8.GetBytes("$value") }
      "$format=$([BitConverter]::ToString([Security.Cryptography.SHA256]::Create().ComputeHash($bytes)).Substring(0, 11))"
    }
  }
  if ($read) { $script:ClipParts -join ' ' } else { '(clipboard unreadable)' }
}

# Windows and UI Automation ------------------------------------------------------------------

$Tree = [Windows.Automation.TreeScope]::Descendants
$Any = [Windows.Automation.Condition]::TrueCondition
function Ui-All($hwnd) {
  try { @([Windows.Automation.AutomationElement]::FromHandle($hwnd).FindAll($Tree, $Any)) } catch { @() }
}
# Every name in a window's UI Automation tree, joined: what the window shows.
function Ui-Text($hwnd) {
  if ($hwnd -eq [IntPtr]::Zero) { return '' }
  (Ui-All $hwnd | ForEach-Object { try { $_.Current.Name } catch { } } | Where-Object { $_ }) -join ' | '
}
function Ui-Find($hwnd, $pattern, $type) {
  Ui-All $hwnd | Where-Object { try { $_.Current.Name -like $pattern -and (-not $type -or $_.Current.ControlType -eq $type) } catch { $false } } | Select-Object -First 1
}
function Ui-Invoke($el) {
  try { $el.GetCurrentPattern([Windows.Automation.InvokePattern]::Pattern).Invoke(); $true } catch { Note "invoke failed: $_"; $false }
}
$ButtonType = [Windows.Automation.ControlType]::Button
$EditType = [Windows.Automation.ControlType]::Edit
$DocumentType = [Windows.Automation.ControlType]::Document

# The window in front, by its process and title, for messages.
function Describe-Foreground {
  $f = [Desk]::GetForegroundWindow()
  if ($f -eq [IntPtr]::Zero) { 'no window (the session may be locked or disconnected)' } else { "$([Desk]::Owner($f)).exe '$([Desk]::Title($f))'" }
}

# A notification on screen takes the foreground when the window in front goes away (as when a test
# closes an app by force), and then no other window can take it: SetForegroundWindow and the title
# bar both fail, and Esc doesn't dismiss it. When a notification has the foreground, this moves it
# to the notification centre and brings WINDOW to the front, says what it did, and is true.
function Clear-Notification($window) {
  $f = [Desk]::GetForegroundWindow()
  if ([Desk]::Owner($f) -ne 'ShellExperienceHost') { return $false }
  $what = Flat (Ui-Text $f) 160
  $close = Ui-All $f | Where-Object { try { $_.Current.ControlType -eq $ButtonType -and $_.Current.Name -match '^(Move this notification to Notification Center|Dismiss|Close)' } catch { $false } } | Select-Object -First 1
  # Read before the press: once the notification is gone, asking the button for its name throws.
  $closeName = if ($close) { try { $close.Current.Name } catch { '' } } else { '' }
  $how = if ($close -and (Ui-Invoke $close)) { "pressed '$closeName'" } else { 'found no button to put it away' }
  Start-Sleep -Milliseconds 300
  if (-not [Desk]::Front($window)) {
    # The shell's host keeps the foreground even with the notification gone; stopped, it starts
    # again at once without it.
    Get-Process ShellExperienceHost -ErrorAction SilentlyContinue | Stop-Process -Force
    Start-Sleep 1
    [Desk]::Front($window) | Out-Null
    $how += ', then stopped ShellExperienceHost, which still had the foreground'
  }
  Note "a notification had the foreground ($what): $how"
  $true
}

# One try at bringing WINDOW to the front, in each way there is; whether it got there.
function Take-Foreground($window, $label) {
  if ([Desk]::Front($window)) { return $true }
  if ((Clear-Notification $window) -and [Desk]::GetForegroundWindow() -eq $window) { return $true }
  if ([Desk]::ClickCaption($window) -and [Desk]::GetForegroundWindow() -eq $window) { Note "$label came to the front through its title bar"; return $true }
  $false
}
# The same, tried again while the window is there: a busy machine can take seconds over it.
function Wait-Foreground($window, $label) {
  [bool](Wait-Until "$label to come to the front" 5 { Take-Foreground $window $label } -waitEvery 500 -waitCeiling 30 `
    -waitAlive { [Desk]::IsWindowVisible($window) } -waitSaw { "in front: $(Describe-Foreground)" })
}

# Brings a fixture window to the front before a case drives it, putting away a notification that
# holds the foreground. When the window still can't come to the front, the case fails here, naming
# what has the foreground, and stops: every key it would send next would go to that window instead.
function Bring-Front($window, $label) {
  if ($window -ne [IntPtr]::Zero -and (Wait-Foreground $window $label)) { return }
  $why = if ($window -eq [IntPtr]::Zero) { 'there is no such window' } else { "the foreground is $(Describe-Foreground)" }
  Check "$label comes to the front" $false $why
  throw [InvalidOperationException]::new("Case stopped: $label can't come to the front; $why")
}

function Assert-FixtureForeground($window, $label) {
  $foreground = [Desk]::GetForegroundWindow()
  if ($window -eq [IntPtr]::Zero -or $foreground -ne $window) {
    throw [OperationCanceledException]::new("Fixture precondition failed for $label. Expected foreground HWND $window '$([Desk]::Title($window))', found $foreground $(Describe-Foreground).")
  }
}

# Only the fixture setup can restore focus. Once it sends a review key, focus belongs to the app.
function Focus-Fixture($window, $label) {
  if ($window -ne [IntPtr]::Zero -and [Desk]::GetForegroundWindow() -ne $window) {
    Wait-Foreground $window $label | Out-Null
  }
  Assert-FixtureForeground $window $label
}

function Set-FixtureSelection($window, $label, $select) {
  for ($attempt = 0; $attempt -lt 2; $attempt++) {
    try {
      Focus-Fixture $window $label
      & $select
      return
    } catch [OperationCanceledException] {
      if ($attempt -eq 1 -or $window -eq [IntPtr]::Zero) { throw }
      Note "retrying $label after focus loss. $_"
    }
  }
}

# The milliseconds until PROBE says the fixture's field is ready, usually within SECONDS.
function Wait-FixtureField($window, $label, $seconds, $probe, $sw = [Diagnostics.Stopwatch]::StartNew()) {
  $ready = Wait-Until "UI Automation to report a ready field for $label" $seconds {
    Assert-FixtureForeground $window $label
    $field = & $probe
    Assert-FixtureForeground $window $label
    $field
  } -waitAlive { [Desk]::IsWindowVisible($window) } -waitSaw { "in front: $(Describe-Foreground)" }
  if (-not $ready) { throw "Fixture precondition failed for $label. UI Automation did not report a ready field; it usually does within $seconds seconds." }
  $sw.ElapsedMilliseconds
}

function Panel { [Desk]::Exact('supereditr', 'SuperEditr') }
function Panel-Text { Ui-Text (Panel) }
# Milliseconds until the panel shows while FRONT stays the foreground window, usually within SECS, or
# -1. The keyboard hook hands the panel its keys, so the reviewed window keeps the keyboard focus
# throughout.
function Wait-Panel($secs, $front = [Desk]::GetForegroundWindow()) {
  $sw = [Diagnostics.Stopwatch]::StartNew()
  $open = Wait-Until 'the panel to open with the reviewed window in front' $secs {
    $p = Panel
    $p -ne [IntPtr]::Zero -and [Desk]::IsWindowVisible($p) -and [Desk]::GetForegroundWindow() -eq $front
  } -waitEvery 30
  if ($open) { [int]$sw.Elapsed.TotalMilliseconds } else { -1 }
}
# The panel's text once it matches PATTERN, usually within SECS, or its last text. -Plain waits SECS
# and no more.
function Wait-PanelText($pattern, $secs, [switch]$Plain) {
  $script:PanelSaid = ''
  $says = { $script:PanelSaid = Panel-Text; $script:PanelSaid -match $pattern }
  if ($Plain) { Look-For $secs $says 200 | Out-Null } else { Wait-Until "the panel to show '$pattern'" $secs $says 200 | Out-Null }
  $script:PanelSaid
}
# Whether the panel closes, usually within SECS. -Plain waits SECS and no more.
function Wait-Closed($secs, [switch]$Plain) {
  $closed = { (Panel) -eq [IntPtr]::Zero }
  [bool]$(if ($Plain) { Look-For $secs $closed 50 } else { Wait-Until 'the panel to close' $secs $closed 50 })
}
# The first window of PROCESS whose title starts with PREFIX, usually there within SECS, or zero.
# -Plain waits SECS and no more.
function Wait-Window($process, $prefix, $secs, [switch]$Plain) {
  $shown = { [Desk]::Windows($process, $prefix) | Select-Object -First 1 }
  $w = if ($Plain) { Look-For $secs $shown 300 }
  else { Wait-Until "a window of $process to show" $secs $shown 300 -waitAlive { Process-Alive $process } -waitSaw { Process-Saw $process } }
  if ($w) { $w } else { [IntPtr]::Zero }
}
function Close-App($name) {
  Get-Process $name -ErrorAction SilentlyContinue | Stop-Process -Force
  Wait-Until "$name to end" 6 { -not (Process-Alive $name) } -waitEvery 200 -waitCeiling 60 -waitAlive { $true } -waitSaw { Process-Saw $name } | Out-Null
}
function Key($chord) { [Desk]::Press($chord); Start-Sleep -Milliseconds 150 }

# SuperEditr ---------------------------------------------------------------------------------

# Whether an error is Windows refusing to open a file its antivirus flagged (ERROR_VIRUS_INFECTED) or
# removed (ERROR_VIRUS_DELETED), by Windows' own words for them, in its own language.
function Virus-Error($problem) {
  foreach ($code in 225, 226) {
    if ("$problem".Contains(([ComponentModel.Win32Exception]$code).Message.TrimEnd('.'))) { return $true }
  }
  $false
}
# Windows' antivirus stopped SuperEditr: one failed check says so, and no other case runs, since each
# would fail for the same reason. The controller saves what the antivirus found (admin.ps1 detections).
$script:Blocked = $false
function App-Blocked($why) {
  if ($script:Blocked) { return }
  $script:Blocked = $true
  Check 'Windows lets SuperEditr run' $false $why
  Note "the remaining cases don't run; antivirus.txt has what the antivirus found"
}
# An installed SuperEditr whose program file is gone was removed by the antivirus: no test removes it.
function App-Present($when) {
  if (-not (Test-Path $App)) { App-Blocked "$App is gone $when" }
  -not $script:Blocked
}
function App-Start {
  if (-not (App-Present 'before a start')) { throw 'Case stopped: Windows blocked SuperEditr' }
  try { Start-Process $App -ErrorAction Stop | Out-Null }
  catch {
    if (-not (Virus-Error $_)) { throw }
    App-Blocked "$_"
    throw 'Case stopped: Windows blocked SuperEditr'
  }
}
function App-Quit { Close-App supereditr }
# Starts SuperEditr again, after App-Quit, and waits until it takes shortcuts: 5 s at least, then
# until its keyboard hook is installed, usually within 30 s more. On a busy test machine the hook
# was once installed about 20 s after the start, and a double press made before it never reached
# SuperEditr.
function App-Restart {
  $mark = Log-Mark
  App-Start
  Start-Sleep 5
  $line = Wait-Log $mark 'keyboard hook installed' 30
  if (-not $line) { Note "SuperEditr's keyboard hook wasn't installed after it started" }
}
function Settings-Window { [Desk]::Exact('supereditr', 'SuperEditr Settings') }
# Presses a button in Settings by its name, once the page shows it, usually within SECS.
function Settings-Press($pattern, $secs = 10) {
  $b = Wait-Until "Settings to show the button '$pattern'" $secs { Ui-Find (Settings-Window) $pattern $ButtonType } 500
  if ($b) { return (Ui-Invoke $b) }
  Note "no button '$pattern' in Settings"
  $false
}
# Settings' text once it is like PATTERN, usually within SECS, or its last text.
function Wait-SettingsText($pattern, $secs) {
  $script:SettingsSaid = ''
  Wait-Until "Settings to show '$pattern'" $secs { $script:SettingsSaid = Ui-Text (Settings-Window); $script:SettingsSaid -like $pattern } 500 | Out-Null
  $script:SettingsSaid
}

# review LABEL IMAGE SHOT [apply|copy]: presses the review shortcut over the selection in the window
# in front, waits for a fix in the panel, then presses Alt+Enter. In copy mode Alt+Enter must say
# nothing was replaced and leave the clipboard alone, and Ctrl+C copies the fix. Sets $script:Read
# (capture.log's line for reading the selection), $script:Shown (the panel's text with the fix) and
# $script:Result (capture.log's line for the replace).
# -applyKey is the key that applies in 'apply' mode.
function Review($label, $image, $shot, $mode = 'apply', $beforeApply = $null, $beforeReview = $null, $applyKey = 'alt+enter') {
  $script:Read = ''; $script:Result = ''; $script:Shown = ''
  $img = [regex]::Escape($image)
  $mark = Log-Mark
  if ($beforeReview) { & $beforeReview }
  $front = [Desk]::GetForegroundWindow()
  Key 'ctrl+shift+f2'
  $ms = Wait-Panel 6 $front
  Check "${label}: the review shortcut opens the panel and the reviewed window stays in front" ($ms -ge 0) "after $ms ms, front: '$([Desk]::Title([Desk]::GetForegroundWindow()))'"
  $script:Read = Bare (Wait-Log $mark " shortcut ${img}: " 4 -Plain:($ms -lt 0))
  if ($ms -lt 0) { Shot "$shot-no-panel"; return }
  $text = Wait-PanelText '\d+ changes?' 15
  $script:Shown = $text
  Check "${label}: the panel shows a fix" ($text -match '\d+ changes?') $text
  Shot "$shot-review"
  if ($mode -eq 'copy') {
    $before = Clip-Text
    Key 'alt+enter'
    $text = Wait-PanelText 'Nothing replaced' 3
    Check "${label}: Alt+Enter says nothing was replaced" ($text -match 'Nothing replaced') $text
    Shot "$shot-alt-enter"
    $after = Clip-Text
    Check "${label}: Alt+Enter leaves the clipboard alone" ($after -eq $before) "clipboard: $after"
    # The panel says Copied for 1.2 s, and on a slow test machine every look at it can fall outside
    # that. Copying again says it again. The clipboard's own check comes after the panel closes.
    foreach ($try in 1..3) {
      Key 'ctrl+c'
      $text = Wait-PanelText 'Copied' 3 -Plain
      if ($text -match 'Copied') { break }
      Note "the panel wasn't seen to say Copied after press $try of Ctrl+C"
    }
    Check "${label}: Ctrl+C in the panel copies the fix" ($text -match 'Copied') $text
    Key 'esc'
    $script:Result = 'copy'
  } else {
    if ($beforeApply) { & $beforeApply }
    Key $applyKey
    # A focus that didn't come back ends the apply before anything is replaced. A replace done
    # anyway says so between the app's name and the colon (log_lines.rs, Replaced).
    $script:Result = Bare (Wait-Log $mark " replace ${img}( anyway[^:]*)?: |^\d+\.\d+ focus not back" 6)
  }
  # An outcome that isn't applied leaves the panel open, so this is no check.
  Wait-Closed 3 -Plain | Out-Null
  Start-Sleep -Milliseconds 400
}

# Cases --------------------------------------------------------------------------------------

function Install-Case {
  Begin-Case install 'install SuperEditr per user, with a signed-out Claude Code to find'
  App-Quit
  $old = "$env:LOCALAPPDATA\SuperEditr\uninstall.exe"
  if (Test-Path $old) {
    Note 'SuperEditr was already installed: uninstalling it first'
    Start-Process $old -ArgumentList '/S' -Wait
    Start-Sleep 3
  }
  Remove-Item -Recurse -Force "$env:APPDATA\app.supereditr", "$env:LOCALAPPDATA\app.supereditr", "$env:LOCALAPPDATA\SuperEditr" -ErrorAction SilentlyContinue
  # The Claude desktop app's own copy of Claude Code lives here; the stand-in is signed out.
  $claude = "$env:APPDATA\Claude\claude-code\2.1.0"
  Remove-Item -Recurse -Force "$env:APPDATA\Claude" -ErrorAction SilentlyContinue
  New-Item -ItemType Directory -Force $claude | Out-Null
  try { Copy-Item (Helper-Path $Root 'fake-claude.cs') "$claude\claude.exe" -ErrorAction Stop }
  catch { Note "couldn't build the stand-in Claude Code: $_" }
  Check 'a signed-out Claude Code is where the Claude app keeps its own' (Test-Path "$claude\claude.exe") "$claude\claude.exe"
  $sw = [Diagnostics.Stopwatch]::StartNew()
  $p = Start-Process "$Root\setup.exe" -ArgumentList '/S' -Wait -PassThru
  $version = (Get-Item $App -ErrorAction SilentlyContinue).VersionInfo.ProductVersion
  $installed = $p.ExitCode -eq 0 -and (Test-Path $App)
  Check 'the installer installs per user without asking' $installed "exit $($p.ExitCode) in $([int]$sw.Elapsed.TotalSeconds) s, version $version"
  Check 'the install is recorded for this user only' ((Test-Path 'HKCU:\Software\Microsoft\Windows\CurrentVersion\Uninstall\SuperEditr') -and -not (Test-Path 'HKLM:\Software\Microsoft\Windows\CurrentVersion\Uninstall\SuperEditr'))
  Start-Sleep 2
  App-Quit
  # The antivirus can take a moment to remove a new program.
  if ($installed) { App-Present 'soon after the install' | Out-Null }
  End-Case
  Test-Path $App
}

function FirstRun-Case {
  Begin-Case first-run 'first launch, Settings with no AI, Find my AI accounts, and the next start'
  App-Start
  $sw = [Diagnostics.Stopwatch]::StartNew()
  Wait-Until 'the first launch to open Settings' 20 { (Settings-Window) -ne [IntPtr]::Zero } 300 | Out-Null
  $s = Settings-Window
  $done = $false
  Check 'the first launch opens Settings' ($s -ne [IntPtr]::Zero) "after $([int]$sw.Elapsed.TotalMilliseconds) ms"
  if ($s -ne [IntPtr]::Zero) {
    [Desk]::Front($s) | Out-Null
    Settings-Press 'Styles' 20 | Out-Null
    $t = Wait-SettingsText '*Styles other than Proofread need an AI*' 10
    # On a slow first launch the page's text can show a moment before its button.
    $setUp = Wait-Until 'Settings to show Set up AI' 5 { Ui-Find $s 'Set up AI' $ButtonType } 250
    Check 'with no AI, Styles says only Proofread works, and offers Set up AI' ($t -like '*Styles other than Proofread need an AI*' -and $setUp) $(if ($t -like '*need an AI*') { 'Styles other than Proofread need an AI.' } else { $t })
    Shot 'styles-no-ai'
    Settings-Press 'Get Started' | Out-Null
    $t = Wait-SettingsText '*No AI set up*' 10
    Check 'with no AI, Get Started says so and offers Set up AI' ($t -like '*No AI set up*' -and $t -like '*Set up AI*') $(if ($t -like '*No AI set up*') { ($t -split ' \| ' | Where-Object { $_ -like '*No AI set up*' } | Select-Object -First 1) } else { $t })
    Shot 'get-started-no-ai'
    # Find my AI accounts finds the stand-in. Its Use saves it and checks it, which asks Claude Code
    # whether it's signed in; it isn't, so the card offers to sign in instead of putting it in use.
    $found = Settings-Press 'Find my AI accounts*'
    Check "Get Started's Find my AI accounts can be pressed" $found
    $t = Wait-SettingsText '*Claude Code from the Claude app*' 20
    Check "Models finds the Claude app's own Claude Code" ($t -like '*Claude Code from the Claude app*') $(if ($t -like '*Claude Code from the Claude app*') { 'Claude Code from the Claude app' } else { $t })
    Settings-Press 'Use' | Out-Null
    $t = Wait-SettingsText '*signed in to your Claude account*' 20
    $signIn = Wait-Until 'Settings to show Sign in to Claude' 5 { Ui-Find $s 'Sign in to Claude' $ButtonType } 250
    Check "the found Claude Code's card says it isn't signed in" ($t -like '*signed in to your Claude account*') $(if ($t -like '*signed in to your Claude*') { ($t -split ' \| ' | Where-Object { $_ -like '*signed in to your Claude*' } | Select-Object -First 1) } else { $t })
    Check 'the card offers Sign in to Claude' ([bool]$signIn) $(if ($signIn) { "button '$($signIn.Current.Name)'" } else { '' })
    Shot 'models-claude-sign-in-card'
    $calls = @(Get-Content "$env:APPDATA\Claude\claude-code\2.1.0\calls.log" -ErrorAction SilentlyContinue)
    Check 'Claude Code was asked whether it is signed in, and nothing tried to sign in' (($calls -match 'auth status') -and -not ($calls -match 'login')) "the stand-in was run as: $(($calls | ForEach-Object { ($_ -split ' ', 2)[1] } | Sort-Object -Unique) -join '; ')"
    # Done on Get Started ends the first run.
    Settings-Press 'Get Started' | Out-Null
    Start-Sleep 1
    $done = Settings-Press 'Done'
    Check "Get Started's Done can be pressed" $done
    Start-Sleep 1
  }
  # The tests need Windows Terminal reviewed (copy-only) rather than skipped as an excluded app, and
  # capture.log on.
  App-Quit
  $j = if (Test-Path $Settings) { Get-Content -Raw $Settings -Encoding UTF8 | ConvertFrom-Json } else { New-Object PSObject }
  $j | Add-Member -Force NoteProperty diagnostic_log $true
  if ($j.PSObject.Properties['excluded_apps']) {
    $j.excluded_apps = @($j.excluded_apps | Where-Object { $_ -ne 'WindowsTerminal.exe' })
  } else {
    $defaults = @('1Password.exe', 'Bitwarden.exe', 'KeePassXC.exe', 'KeePass.exe', 'NordPass.exe', 'WindowsTerminal.exe', 'OpenConsole.exe',
      'conhost.exe', 'pwsh.exe', 'powershell.exe', 'cmd.exe', 'wezterm-gui.exe', 'alacritty.exe', 'mintty.exe', 'ProtonPass.exe', 'Hyper.exe', 'Tabby.exe')
    $j | Add-Member -Force NoteProperty excluded_apps @($defaults | Where-Object { $_ -ne 'WindowsTerminal.exe' })
    $j | Add-Member -Force NoteProperty offered_exclusions $defaults
  }
  New-Item -ItemType Directory -Force (Split-Path $Settings) | Out-Null
  [IO.File]::WriteAllText($Settings, ($j | ConvertTo-Json -Depth 50), (New-Object Text.UTF8Encoding $false))
  # Settings opens by itself until Done is pressed. SuperEditr's log says what it decided; a window
  # it opened anyway gets two seconds more to show.
  $mark = Log-Mark
  App-Restart
  $next = 'the next start doesn''t open Settings'
  if ($done) {
    Wait-Until 'SuperEditr to decide about Settings' 10 {
      (Settings-Window) -ne [IntPtr]::Zero -or (Log-Since $mark | Where-Object { $_ -match 'start: Settings ' })
    } | Out-Null
    Start-Sleep 2
    $decided = Bare (Log-Since $mark | Where-Object { $_ -match 'start: Settings ' } | Select-Object -First 1)
    Check $next ((Settings-Window) -eq [IntPtr]::Zero -and $decided -match 'start: Settings stays closed') $(if ($decided) { $decided } else { 'no line saying so' })
  } else {
    Not-Run $next 'the first run never got as far as Done, so Settings opens again'
  }
  $s = Settings-Window
  if ($s -ne [IntPtr]::Zero) { [Desk]::Close($s) }
  End-Case
}

function Notepad-Open($text) {
  Close-App notepad
  # Notepad reopens earlier tabs and their unsaved text unless its saved session is gone.
  Remove-Item "$env:LOCALAPPDATA\Packages\Microsoft.WindowsNotepad_8wekyb3d8bbwe\LocalState\TabState\*", "$env:LOCALAPPDATA\Packages\Microsoft.WindowsNotepad_8wekyb3d8bbwe\LocalState\WindowState\*" -Force -ErrorAction SilentlyContinue
  [IO.File]::WriteAllText("$Root\smoke-sample.txt", $text, (New-Object Text.UTF8Encoding $false))
  # Notepad's first start after the machine was rolled back took over 15 s once. Twice in 16 full
  # runs a start showed no window for 40 s, while Notepad opened at once in every case before and
  # after it: Notepad not starting, not SuperEditr. Notepad is started once more then, saying what
  # there was, and the case stops if that shows nothing either.
  $sw = [Diagnostics.Stopwatch]::StartNew()
  Start-Process notepad -ArgumentList "$Root\smoke-sample.txt"
  $w = Wait-Window notepad 'smoke-sample' 25 -Plain
  if ($w -eq [IntPtr]::Zero) {
    Note "Notepad's window didn't show in 25 s; starting it again. $(Describe-Notepad)"
    Shot 'notepad-missing'
    Close-App notepad
    Start-Process notepad -ArgumentList "$Root\smoke-sample.txt"
    $w = Wait-Window notepad 'smoke-sample' 40
    $how = if ($w -eq [IntPtr]::Zero) { "still no window. $(Describe-Notepad)" } else { 'its window showed' }
    Note "Notepad started again: $how"
  }
  if ($sw.Elapsed.TotalSeconds -gt 5) { Note "Notepad's window took $([int]$sw.Elapsed.TotalSeconds) s to show" }
  Start-Sleep 1
  Bring-Front $w 'Notepad'
  # Its document answers UI Automation once it has loaded: until then a review's read times out.
  Wait-Until "Notepad's document to load" 10 { (Notepad-Text $w) -eq $text } 250 -waitAlive { [Desk]::IsWindowVisible($w) } -waitSaw { "its text: $(Notepad-Text $w)" } | Out-Null
  $w
}

# Every Notepad process, with its parent, start, whether it answers and its main window, and every
# visible Notepad window's title: what there was when Notepad's window didn't show.
function Describe-Notepad {
  $procs = @(Get-CimInstance Win32_Process -Filter "Name='Notepad.exe'" | ForEach-Object {
    $p = Get-Process -Id $_.ProcessId -ErrorAction SilentlyContinue
    "$($_.ProcessId)<$($_.ParentProcessId) started $($_.CreationDate.ToString('HH:mm:ss.fff')) $($_.ExecutablePath) responding=$($p.Responding) main='$($p.MainWindowTitle)'"
  })
  $windows = @([Desk]::Windows('notepad', '') | ForEach-Object { "'$([Desk]::Title($_))' ($([Desk]::Class($_)))" })
  "processes: $(if ($procs.Count) { $procs -join '; ' } else { 'none' }); visible windows: $(if ($windows.Count) { $windows -join '; ' } else { 'none' }); front: $(Describe-Foreground)"
}

function Notepad-Document($w) {
  $c = New-Object Windows.Automation.PropertyCondition ([Windows.Automation.AutomationElement]::ClassNameProperty), 'RichEditD2DPT'
  [Windows.Automation.AutomationElement]::FromHandle($w).FindFirst($Tree, $c)
}

# Notepad's document text, through UI Automation.
function Notepad-Text($w) {
  try {
    $doc = Notepad-Document $w
    $doc.GetCurrentPattern([Windows.Automation.TextPattern]::Pattern).DocumentRange.GetText(-1).TrimEnd("`r", "`n")
  } catch { "(unreadable: $_)" }
}

function Notepad-FieldReady($w, [switch]$Selected) {
  try {
    $focused = [Windows.Automation.AutomationElement]::FocusedElement
    if ($focused.Current.ClassName -ne 'RichEditD2DPT') { return $false }
    if (-not [Windows.Automation.Automation]::Compare($focused, (Notepad-Document $w))) { return $false }
    $pattern = $focused.GetCurrentPattern([Windows.Automation.TextPattern]::Pattern)
    if (-not $pattern) { return $false }
    if (-not $Selected) { return $true }
    $selectedText = $pattern.GetSelection()[0].GetText(-1).TrimEnd("`r", "`n")
    return $selectedText.Length -gt 0 -and $selectedText -ceq $pattern.DocumentRange.GetText(-1).TrimEnd("`r", "`n")
  } catch { $false }
}

function Select-NotepadAll($w) {
  Set-FixtureSelection $w 'Notepad selection' {
    Wait-FixtureField $w 'Notepad document' 3 { Notepad-FieldReady $w } | Out-Null
    Key 'ctrl+a'
    Wait-FixtureField $w 'Notepad selection' 3 { Notepad-FieldReady $w -Selected } | Out-Null
  }
}

function Notepad-Case {
  Begin-Case notepad 'Notepad: applied, verified, the clipboard put back, one Ctrl+Z undoes it'
  $w = Notepad-Open $Sample
  Check 'Notepad opens with the text' ((Notepad-Text $w) -eq $Sample) (Notepad-Text $w)
  Clip-Set 'Brynlee copied this earlier.'
  Review 'Notepad' 'Notepad.exe' 'notepad' -beforeReview { Select-NotepadAll $w }
  Check 'Notepad: read through UI Automation, known safe' ($script:Read -match 'via UI Automation.*KnownSafe') $script:Read
  Check 'Notepad: Alt+Enter applies, verified' ($script:Result -match ': applied') $script:Result
  $t = Notepad-Text $w
  Check 'Notepad: the document holds the fix' ($t -like "*They're going*" -and $t -like '*tomorrow*') $t
  Check 'Notepad: the clipboard is put back' ((Clip-Text) -eq 'Brynlee copied this earlier.') (Clip-Text)
  Shot 'notepad-applied'
  Bring-Front $w 'Notepad'
  Key 'ctrl+z'
  Start-Sleep -Milliseconds 500
  # A slow undo is waited for; a second Ctrl+Z is never pressed.
  Wait-Until 'Notepad to undo the fix' 3 { (Notepad-Text $w) -eq $Sample } 250 | Out-Null
  $t = Notepad-Text $w
  Check 'Notepad: one Ctrl+Z puts the original back' ($t -eq $Sample) $t
  Shot 'notepad-undone'
  # The footer's replace key is a button: a click on it does what Alt+Enter does.
  Select-NotepadAll $w
  Key 'ctrl+shift+f2'
  Wait-Panel 6 | Out-Null
  Wait-PanelText '\d+ changes?' 15 | Out-Null
  $replace = Ui-Find (Panel) '*replace*' $ButtonType
  Check "the footer's replace key is a button" ([bool]$replace) (Panel-Text)
  if ($replace) {
    $box = $replace.Current.BoundingRectangle
    [Desk]::Click([int]($box.X + $box.Width / 2), [int]($box.Y + $box.Height / 2))
    Wait-Until 'Notepad to hold the fix' 5 { (Notepad-Text $w) -like "*They're going*" } 250 | Out-Null
    $t = Notepad-Text $w
    Check 'clicking the replace key: the document holds the fix' ($t -like "*They're going*" -and $t -like '*tomorrow*') $t
    Check 'clicking the replace key closes the panel' (Wait-Closed 3)
    Shot 'notepad-replace-key'
    Bring-Front $w 'Notepad'
    Key 'ctrl+z'
    Start-Sleep -Milliseconds 500
  }
  Panel-Close
  End-Case
}

# Where the panel opened against where the selection is, in physical pixels at the screen's scale:
# the card (inside the window's transparent margin) starts at the selection's left edge, just below it.
function Placement-Check($w) {
  $p = Panel
  $scale = [Desk]::GetDpiForWindow($p) / 96.0
  try {
    $sel = (Notepad-Pattern $w).GetSelection()[0].GetBoundingRectangles()[0]
  } catch { $sel = $null }
  $r = New-Object Desk+RECT
  [Desk]::GetWindowRect($p, [ref]$r) | Out-Null
  $card = @{ X = $r.Left + [Math]::Round($PanelPadSide * $scale); Y = $r.Top + [Math]::Round($PanelPadTop * $scale) }
  $detail = "scale $scale; window $($r.Right - $r.Left)x$($r.Bottom - $r.Top) at $($r.Left),$($r.Top); card at $($card.X),$($card.Y); selection $(if ($sel) { "$($sel.Left),$($sel.Top) to $($sel.Right),$($sel.Bottom)" })"
  Note "placement: $detail"
  Check "the panel is $PanelWidth logical pixels wide at the screen's scale" ([Math]::Abs(($r.Right - $r.Left) - [Math]::Round($PanelWidth * $scale)) -le 1) $detail
  Check 'the card opens at the selection''s left edge, just below it' ($sel -and [Math]::Abs($card.X - $sel.Left) -le 2 -and [Math]::Abs($card.Y - ($sel.Bottom + $PanelGap * $scale)) -le 2) $detail
}

function Keys-Case {
  Begin-Case keys "the panel's keys: Tab, Space, digits, / and Esc while typing an instruction"
  $w = Notepad-Open $Sample
  Select-NotepadAll $w
  Key 'ctrl+shift+f2'
  $ms = Wait-Panel 6 $w
  Check 'the review shortcut opens the panel and Notepad stays in front' ($ms -ge 0) "after $ms ms, front: '$([Desk]::Title([Desk]::GetForegroundWindow()))'"
  $text = Wait-PanelText '\d+ changes?' 15
  Check 'the panel shows a fix' ($text -match '\d+ changes?') $text
  Placement-Check $w
  # A change shows as the old and new text side by side ("TheirThey're" in the tree); stepping to it
  # with Tab adds a line that describes it, and Space keeps the original ("Their" alone).
  Key 'tab'
  $text = Wait-PanelText "Did you mean|$Arrow" 3
  Check 'Tab steps to a change and describes it' ($text -match "Did you mean|$Arrow") $text
  Shot 'keys-tab'
  Key 'space'
  $text = Wait-PanelText '\| Their \|' 3
  Check 'Space keeps the original for that change' ($text -match '\| Their \|' -and $text -notmatch "TheirThey're") $text
  Shot 'keys-space'
  Key 'space'
  $text = Wait-PanelText "TheirThey're" 3
  Check 'Space again takes the suggestion back' ($text -match "TheirThey're") $text
  Key '2'
  Start-Sleep 2
  Note "with no AI, 2 (Polish) shows: $(Panel-Text)"
  Shot 'keys-digit-2'
  Key '1'
  Start-Sleep 1
  $text = Wait-PanelText '\d+ changes?' 15
  Check '1 runs Proofread again and shows a fix' ($text -match '\d+ changes?') $text
  Shot 'keys-digit-1'
  Key 'slash'
  $edit = Wait-Until 'the instruction box to open' 3 { Ui-Find (Panel) '*' $EditType }
  Check '/ opens the instruction box' ([bool]$edit) $(if ($edit) { $edit.Current.Name })
  [Desk]::Type('make it shorter')
  $script:Typed = ''
  Wait-Until 'the instruction box to hold what was typed' 3 {
    $script:Typed = try { $edit.GetCurrentPattern([Windows.Automation.ValuePattern]::Pattern).Current.Value } catch { '' }
    $script:Typed -eq 'make it shorter'
  } | Out-Null
  $typed = $script:Typed
  Check 'typing goes into the instruction box' ($typed -eq 'make it shorter') "box holds '$typed'"
  Shot 'keys-typing-instruction'
  # The instruction box going away is SuperEditr's answer to Esc. The panel is looked at after it,
  # and no sooner than 600 ms after the key, time enough for the panel to have closed had Esc closed it.
  Key 'esc'
  $sw = [Diagnostics.Stopwatch]::StartNew()
  Wait-Until 'the instruction box to go away' 3 {
    $panel = Panel
    $panel -eq [IntPtr]::Zero -or -not (Ui-Find $panel '*' $EditType)
  } | Out-Null
  $left = 600 - 150 - $sw.ElapsedMilliseconds
  if ($left -gt 0) { Start-Sleep -Milliseconds $left }
  $panel = Panel
  $edit = if ($panel -ne [IntPtr]::Zero) { Ui-Find $panel '*' $EditType }
  Check 'Esc while typing an instruction cancels it' ($panel -ne [IntPtr]::Zero -and -not $edit) $(if ($edit) { 'the box is still there' })
  Check "Esc while typing an instruction doesn't close the panel" ($panel -ne [IntPtr]::Zero -and [Desk]::IsWindowVisible($panel)) (Panel-Text)
  Shot 'keys-esc-cancelled-instruction'
  Key 'esc'
  Check 'Esc again closes the panel' (Wait-Closed 3)
  $t = Notepad-Text $w
  Check 'nothing reached Notepad' ($t -eq $Sample) $t
  # The text may have been selected for something else: closing the panel leaves it selected.
  Start-Sleep -Milliseconds 500
  $still = try { (Notepad-Pattern $w).GetSelection()[0].GetText(-1).TrimEnd("`r", "`n") } catch { "(unreadable: $_)" }
  Check 'Esc leaves the text selected in Notepad' ($still -eq $Sample) "selected: '$still'"
  Shot 'keys-closed'
  Close-App notepad
  End-Case
}

# Settings-Edit SCRIPT: quits SuperEditr, runs SCRIPT on settings.json's object, saves it and starts
# SuperEditr again. Returns the file's text from before, for Settings-Restore.
function Settings-Edit($script) {
  App-Quit
  $before = Get-Content -Raw $Settings -Encoding UTF8
  $j = $before | ConvertFrom-Json
  & $script $j
  [IO.File]::WriteAllText($Settings, ($j | ConvertTo-Json -Depth 50), (New-Object Text.UTF8Encoding $false))
  App-Restart
  $before
}
function Settings-Restore($before) {
  App-Quit
  [IO.File]::WriteAllText($Settings, $before, (New-Object Text.UTF8Encoding $false))
  App-Restart
}

# A double press is the string Settings records for Ctrl+E pressed twice (accelerators.json).
function Double-Case {
  Begin-Case double-press 'a double press (Ctrl+E E) as the review shortcut opens the panel, and Notepad keeps the keyboard'
  $before = Settings-Edit {
    param($j)
    $keys = if ($j.PSObject.Properties['windows_hotkeys']) { $j.windows_hotkeys } else { New-Object PSObject }
    $keys | Add-Member -Force NoteProperty review 'Control+E Control+E'
    $j | Add-Member -Force NoteProperty windows_hotkeys $keys
  }
  # A case that stops early must not leave the double press as the review shortcut for the cases
  # after it.
  try {
    $w = Notepad-Open $Sample
    # A single press is handed on to the app (key_hook.rs's tests): Notepad's Ctrl+E searches the
    # web, so the driver doesn't press it once. A slow test machine can put the two presses further
    # apart than a double press allows. SuperEditr then rightly leaves both to Notepad, so the
    # driver closes the browser Notepad opened and presses again. Presses close enough together get
    # no second try.
    foreach ($try in 1..3) {
      Select-NotepadAll $w
      $mark = Log-Mark
      $sw = [Diagnostics.Stopwatch]::StartNew()
      [Desk]::Press('ctrl+e')
      Start-Sleep -Milliseconds ($DoublePressWindowMs / 6)
      $gap = [int]$sw.Elapsed.TotalMilliseconds
      Key 'ctrl+e'
      Note "the two presses came $gap ms apart; a double press allows $DoublePressWindowMs ms"
      if ($gap -le $DoublePressWindowMs -or $try -eq 3) { break }
      Start-Sleep 3
      Close-App msedge
      Bring-Front $w 'Notepad'
    }
    $ms = Wait-Panel 6 $w
    Check 'Ctrl+E pressed twice opens the panel and Notepad stays in front' ($ms -ge 0) "after $ms ms, front: '$([Desk]::Title([Desk]::GetForegroundWindow()))'"
    Note "capture.log: $(Bare (Wait-Log $mark ' shortcut ' 4 -Plain))"
    $text = Wait-PanelText '\d+ changes?' 15
    Check 'the panel shows a fix' ($text -match '\d+ changes?') $text
    Shot 'double-press-review'
    Key 'esc'
    Check 'Esc closes the panel' (Wait-Closed 3)
    $t = Notepad-Text $w
    Check 'nothing reached Notepad' ($t -eq $Sample) $t
  } finally {
    Close-App notepad
    Settings-Restore $before
  }
  End-Case
}

# SUPEREDITR_TEST_DROP_HOOK_ON_F24 makes the keyboard hook remove itself on F24, as Windows removes a
# hook, without telling the rest of SuperEditr. Windows doesn't remove a hook the first time it is
# slow, so a stalling hook can't stand in for it. SuperEditr notices other input the hook missed,
# checks by sending itself a key, and installs the hook again.
function Hook-Case {
  Begin-Case hook 'Windows removes the keyboard hook: SuperEditr notices, installs it again, and reviews still work'
  App-Quit
  $env:SUPEREDITR_TEST_DROP_HOOK_ON_F24 = '1'
  App-Restart
  Remove-Item Env:SUPEREDITR_TEST_DROP_HOOK_ON_F24
  # A case that stops early must not leave the dropping hook running under the cases after it.
  try {
    $w = Notepad-Open $Sample
    $mark = Log-Mark
    Key 'f24'
    # Input the removed hook doesn't see, as a person's typing would be, until SuperEditr says it
    # installed the hook again. It checks at most once per $HookProbeEveryMs ms, so this usually
    # takes no more than three of those and some more.
    $line = Wait-Until 'SuperEditr to install its keyboard hook again' (3 * $HookProbeEveryMs / 1000 + 10) {
      Key 'shift'
      Wait-Log $mark 'keyboard hook installed again' 0 -Plain
    } 350
    Check 'the removed hook is noticed and installed again' ([bool]$line) $(if ($line) { Bare $line } else { (Log-Since $mark | ForEach-Object { Bare $_ }) -join '; ' })
    # Notepad is known safe, so Enter applies. Plain Enter reaches the panel only through the hook,
    # unlike Alt+Enter, which is also a registered shortcut while the panel shows; without the hook
    # it would reach Notepad and replace the selection with a new line.
    Review 'after the hook came back' 'Notepad.exe' 'hook' -beforeReview { Select-NotepadAll $w } -applyKey 'enter'
    Check 'after the hook came back: Enter applies' ((Outcome $script:Result) -eq 'applied') $script:Result
    $t = Notepad-Text $w
    Check 'after the hook came back: Notepad holds the fix' ($t -like "*They're going*" -and $t -like '*tomorrow*') $t
  } finally {
    Close-App notepad
    App-Quit
    App-Restart
  }
  End-Case
}

# Browsers -----------------------------------------------------------------------------------

$script:Port = 9222
function Cdp($expression) {
  try {
    # Windows PowerShell passes a JSON array on as one object: unroll it before filtering.
    $page = Invoke-RestMethod "http://127.0.0.1:$script:Port/json/list" -TimeoutSec 5 | ForEach-Object { $_ } | Where-Object { $_.type -eq 'page' -and $_.url -like '*fields.html*' } | Select-Object -First 1
    if (-not $page) { return '(no page)' }
    $answer = [Desk]::Evaluate($page.webSocketDebuggerUrl, $expression, 15000) | ConvertFrom-Json
    $answer.result.result.value
  } catch {
    $e = $_.Exception
    while ($e.InnerException) { $e = $e.InnerException }
    "(cdp failed: $($e.Message))"
  }
}
function Cdp-Select($id) {
  Cdp "(() => { const f = document.getElementById('$id'); f.scrollIntoView({block: 'center'}); f.focus();
    let selected;
    if ('select' in f && f.tagName !== 'DIV') {
      f.select();
      selected = f.selectionStart === 0 && f.selectionEnd === f.value.length && f.selectionEnd > 0;
    } else {
      const whole = document.createRange(); whole.selectNodeContents(f);
      const s = getSelection(); s.removeAllRanges(); s.addRange(whole.cloneRange());
      selected = !s.isCollapsed && f.contains(s.anchorNode) && f.contains(s.focusNode)
        && s.getRangeAt(0).toString() === whole.toString();
    }
    return document.hasFocus() && (document.activeElement === f || f.contains(document.activeElement)) && selected; })()"
}
function Cdp-Value($id) { Cdp "(() => { const f = document.getElementById('$id'); return 'value' in f && f.tagName !== 'DIV' ? f.value : f.innerText; })()" }

function Select-BrowserField($w, $label, $id) {
  $sw = [Diagnostics.Stopwatch]::new()
  Set-FixtureSelection $w $label {
    $selected = Cdp-Select $id
    Assert-FixtureForeground $w $label
    if ($selected -isnot [bool] -or -not $selected) {
      throw "Fixture precondition failed for $label. The page did not focus and select its field ($selected)."
    }
    Start-Sleep -Milliseconds 500
    $sw.Start()
    Wait-FixtureField $w $label 15 { Browser-FieldReady $id } $sw
  }
}

# Selects a field like Select-BrowserField, then asks again until the browser answers within 250 ms,
# up to nine asks in all, and notes the answers when it took more than one. A browser busy with the
# page (after a paste, its accessibility tree catching up) answered the review's read past its
# limit, and the review fell back to a copy; these cases are about reading and applying, so they
# start once the browser answers as it does when idle. -asked is an answer already had.
function Select-BrowserFieldQuickly($w, $name, $id, $asked = -1) {
  $answers = @()
  $ms = $asked
  if ($ms -ge 0) { $answers += $ms } else { $ms = Select-BrowserField $w "$name $id" $id; $answers += $ms }
  while ($answers.Count -lt 9 -and $ms -ge 250) {
    Start-Sleep -Milliseconds 500
    $ms = Select-BrowserField $w "$name $id" $id
    $answers += $ms
  }
  if ($answers.Count -gt 1) {
    $how = if ($ms -lt 250) { 'answered quickly' } else { 'still answered slowly; going on' }
    Note "$name $id`: the browser $how after $($answers.Count) asks ($($answers -join ', ') ms)"
  }
  $ms
}

function Browser-FieldReady($id) {
  try {
    $element = [Windows.Automation.AutomationElement]::FocusedElement
    $walker = [Windows.Automation.TreeWalker]::RawViewWalker
    $selected = $false
    # Chromium can still report the previous field while the page's accessibility tree updates.
    for ($i = 0; $element -and $i -lt 16; $i++) {
      if ($element.Current.ControlType -eq $DocumentType) { return $selected }
      if ($element.Current.AutomationId -ceq $id) {
        if ($id -eq 'password') { $selected = $element.Current.IsPassword }
        else {
          $pattern = $element.GetCurrentPattern([Windows.Automation.TextPattern]::Pattern)
          $ranges = $pattern.GetSelection()
          if ($ranges.Length -eq 1) {
            $selectedText = $ranges[0].GetText(-1).TrimEnd("`r", "`n")
            $selected = $selectedText.Length -gt 0 -and $selectedText -ceq $pattern.DocumentRange.GetText(-1).TrimEnd("`r", "`n")
          }
        }
      }
      $element = $walker.GetParent($element)
    }
  } catch {}
  $false
}

# Opens the composers page in a browser with a fresh profile and its DevTools port, and builds its
# accessibility tree; its window.
function Browser-Open($name, $exe, $process, $port) {
  Close-App $process
  $script:Port = $port
  $prof = "$env:TEMP\smoke-$name-profile"
  Remove-Item -Recurse -Force $prof -ErrorAction SilentlyContinue
  $url = 'file:///' + ($Root -replace '\\', '/') + '/fields.html'
  Start-Process $exe -ArgumentList "--remote-debugging-port=$port", "--user-data-dir=$prof", '--no-first-run', '--no-default-browser-check', '--disable-sync', '--remote-allow-origins=*', $url
  $script:Ready = ''
  Wait-Until "$name to load the test page" 30 { $script:Ready = Cdp 'document.readyState'; $script:Ready -eq 'complete' } 500 `
    -waitAlive { Process-Alive $process } -waitSaw { "the page: $script:Ready"; Process-Saw $process } | Out-Null
  $ready = $script:Ready
  $w = Wait-Window $process 'SuperEditr smoke fields' 15
  Check "$name opens the test page" ($ready -eq 'complete' -and $w -ne [IntPtr]::Zero) "page $ready; window $([Desk]::Title($w))"
  Start-Sleep 2
  # The browser builds its accessibility tree when a client first asks. On this machine, without a
  # GPU, that took up to 3 s, past the first review's read, which then fell back to a copy. These
  # cases are about applying fixes, so the tree is built first, as any accessibility client would.
  $ms = Select-BrowserField $w "$name plain" 'plain'
  Note "$name's accessibility answered with the focused field after $ms ms"
  # A first answer doesn't mean the browser has caught up: right after one that took 1.6 s, the
  # first review's read took as long and fell back to a copy.
  Select-BrowserFieldQuickly $w $name 'plain' -asked $ms | Out-Null
  $w
}
function Browser-Case($name, $exe, $process, $image, $port) {
  Begin-Case $name "the composers page in $name, read through UI Automation and pasted; a password field refused"
  # A case that stops early must not leave its browser open under the cases after it.
  try {
    $w = Browser-Open $name $exe $process $port
    Shot "$name-page"
    # Edge reviews every field; Chrome, on the same engine, the text box and the editable div with code.
    $fields = if ($name -eq 'Chrome') { @('plain', 'code') } else { @('plain', 'rich', 'code', 'markdown', 'tiptap', 'lexical') }
    foreach ($id in $fields) {
      $clip = "Kyndal's own copy before $id."
      Clip-Set $clip
      Review "$name $id" $image "$name-$id" -beforeReview {
        Select-BrowserFieldQuickly $w $name $id | Out-Null
      }
      Check "$name ${id}: read through UI Automation, known safe" ($script:Read -match 'via UI Automation.*KnownSafe') $script:Read
      Check "$name ${id}: Alt+Enter applies, verified" ($script:Result -match ': applied') $script:Result
      $value = Cdp-Value $id
      if ($id -in 'plain', 'rich') {
        Check "$name ${id}: the field holds the fix" ($value -like "*They're going*" -and $value -notlike '*Their going*') $value
      } else {
        Check "$name ${id}: both fixes land" ($value -like "*They're going to love*" -and $value -like '*really run*') $value
        $state = Cdp "document.getElementById('$id-state').textContent"
        Note "${id}: the page describes the field as $state"
        # A plain-text paste into ProseMirror or Lexical takes the inline code at the selection's start,
        # which turned the whole fix into code; the fix also goes on the clipboard as HTML to prevent it.
        $code = if ("$state" -match 'code=([^;]*)') { $Matches[1] } else { '' }
        Check "$name ${id}: the fix isn't turned into code" ("$state" -match 'code=' -and $code -notmatch 'love this|See you soon') "code: '$code'"
      }
      Check "$name ${id}: the clipboard is put back" ((Clip-Text) -eq $clip) (Clip-Text)
      Shot "$name-$id-applied"
    }
    if ($name -eq 'Edge') { Formats-Case $w $image }
    # Refused: a password field. Nothing is read, so the panel says why and the clipboard stays.
    Clip-Set 'Rhyan copied this.'
    $mark = Log-Mark
    Select-BrowserField $w "$name password" 'password' | Out-Null
    Key 'ctrl+shift+f2'
    $text = Wait-PanelText 'password' 5
    $line = Bare (Wait-Log $mark " shortcut $([regex]::Escape($image)): " 3)
    Shot "$name-password"
    Check "$name password: the review is refused" ($text -match 'password' -and $text -notmatch '\d+ changes?' -and $line -match 'password') "panel: $text; log: $line"
    Key 'esc'
    Wait-Closed 3 | Out-Null
    Check "$name password: the clipboard is untouched" ((Clip-Text) -eq 'Rhyan copied this.') (Clip-Text)
  } finally {
    Close-App $process
  }
  End-Case
}

# What shows although SuperEditr decided to show no suggestion for a selection made after MARK: '' when
# no panel shows and the log has no suggestion shown in the app IMG (a pattern), 2.5 s on (more than a
# selection's settle and a read). Called once SuperEditr's line saying why is in the log.
function Automatic-Shown($mark, $img) {
  Start-Sleep -Milliseconds 2500
  if ((Panel) -ne [IntPtr]::Zero) { return "a panel shows: $(Flat (Panel-Text) 120)" }
  $line = Log-Since $mark | Where-Object { $_ -match " automatic ${img}: after selection change, shown" } | Select-Object -First 1
  if ($line) { return Bare $line }
  ''
}
# Checks that nothing shows, by Automatic-Shown. Without SuperEditr's LINE saying why, whose own check
# has failed, nothing showing proves nothing, so the check is not run then.
function Automatic-Nothing($name, $mark, $img, $line) {
  $shown = Automatic-Shown $mark $img
  if ($line -or $shown) { Check $name ($shown -eq '') $shown }
  else { Not-Run $name 'SuperEditr never said it decided to show nothing' }
}
# The last automatic line since MARK, for a check's detail.
function Automatic-Last($mark) { Bare (Log-Since $mark | Where-Object { $_ -match ' automatic' } | Select-Object -Last 1) }
# Checks that SuperEditr, started again after MARK by Settings-Edit, has registered for selection
# reports: Settings-Edit waits for the keyboard hook, which comes first, and a selection made before
# this line is one SuperEditr never hears of. WHAT names the step.
function Automatic-Watching($mark, $what) {
  $line = Wait-Log $mark 'automatic: UI Automation reports selections' 20
  Check "${what}: SuperEditr watches selections again after starting" ([bool]$line) $(if ($line) { Bare $line } else { Automatic-Last $mark })
}

# Automatic suggestions: with the setting on, a selection alone shows a suggestion, read through UI
# Automation, while the app keeps the keyboard; a key typed in the app or a click elsewhere hides it.
# An excluded app and a password field show nothing, and the log says why.
function Automatic-Case {
  Begin-Case automatic 'automatic suggestions: a selection alone shows one, only where SuperEditr may read'
  $before = $null
  # A case that stops early must not leave automatic suggestions on, an app excluded, or its apps
  # open for the cases after it.
  try {
    # Opened, and its accessibility tree built, before suggestions are on: the warm-up's selections
    # would each show one.
    $chrome = Browser-Open 'Chrome' $Chrome 'chrome' 9222
    # The warm-up leaves the text box focused with all its text selected. Selecting that again
    # changes nothing, and Chrome reports no change that isn't one, so the Chrome step below would
    # make no selection at all. Put the caret back at the start and leave the field.
    $cleared = Cdp "(() => { const f = document.getElementById('plain'); f.setSelectionRange(0, 0); f.blur(); return document.activeElement !== f && f.selectionStart === f.selectionEnd; })()"
    if ($cleared -isnot [bool] -or -not $cleared) { throw "Fixture precondition failed for Chrome plain. The page did not clear its selection ($cleared)." }
    $mark = Log-Mark
    $before = Settings-Edit { param($j) $j | Add-Member -Force NoteProperty auto_popup $true }
    Automatic-Watching $mark 'automatic suggestions on'

    # Notepad: select all, and press nothing more.
    $w = Notepad-Open $Sample
    $img = 'Notepad\.exe'
    $mark = Log-Mark
    Select-NotepadAll $w
    $ms = Wait-Panel 8 $w
    Check 'Notepad: a selection shows a suggestion, no shortcut pressed, and Notepad keeps the keyboard' ($ms -ge 0) "after $ms ms, front: '$([Desk]::Title([Desk]::GetForegroundWindow()))'"
    $line = Wait-Log $mark " automatic ${img}: after selection change, shown" 6
    Check 'Notepad: the log says it was shown' ([bool]$line) $(if ($line) { Bare $line } else { Automatic-Last $mark })
    $text = Wait-PanelText '\d+ changes?' 15
    Check 'Notepad: the suggestion shows a fix' ($text -match '\d+ changes?') $text
    Shot 'automatic-notepad'
    # A key typed in the app goes to the app, and hides the suggestion.
    Key 'right'
    Check 'Notepad: a key typed in the app hides the suggestion' (Wait-Closed 3)
    $t = Notepad-Text $w
    Check 'Notepad: the text is as it was' ($t -eq $Sample) $t
    # A click elsewhere hides it too: in the document's far corner, away from the panel, which opens
    # by the selection on the first line.
    Select-NotepadAll $w
    $ms = Wait-Panel 8 $w
    Check 'Notepad: selecting again shows it again' ($ms -ge 0) "after $ms ms"
    $box = (Notepad-Document $w).Current.BoundingRectangle
    [Desk]::Click([int]($box.X + $box.Width - 40), [int]($box.Y + $box.Height - 30))
    Check 'Notepad: a click elsewhere hides the suggestion' (Wait-Closed 4)
    Shot 'automatic-notepad-clicked'
    # A suggestion that replaces a notice which took the panel's keys gives them back to the app.
    # The click left the caret alone, so the review shortcut opens a notice that takes the keys;
    # Ctrl+A, which the notice leaves to the app, then selects, and the suggestion replaces it. A
    # click would close the notice instead, so only a key makes this replacement. Ctrl+A comes
    # straight after the notice: the shortcut's read went through UI Automation and changed nothing
    # in Notepad, so Notepad's report of this selection isn't set aside as one of SuperEditr's own.
    Key 'ctrl+shift+f2'
    $ms = Wait-Panel 6 $w
    Check 'Notepad: the review shortcut with nothing selected opens a notice' ($ms -ge 0) "after $ms ms"
    $mark = Log-Mark
    Select-NotepadAll $w
    $line = Wait-Log $mark " automatic ${img}: after selection change, shown" 8
    Check 'Notepad: a selection made with the notice open shows a suggestion in its place' ([bool]$line) $(if ($line) { Bare $line } else { Automatic-Last $mark })
    $text = Wait-PanelText '\d+ changes?' 15
    Check 'Notepad: the suggestion that replaced the notice shows a fix' ($text -match '\d+ changes?') $text
    Key 'x'
    Check 'Notepad: a letter typed after the notice hides the suggestion' (Wait-Closed 3)
    $t = Notepad-Text $w
    Check 'Notepad: the letter reached Notepad, over the selection' ($t -eq 'x') $t
    Shot 'automatic-notepad-after-notice'
    Close-App notepad

    # Chrome: a page's text box, selected by the page.
    $img = 'chrome\.exe'
    $mark = Log-Mark
    Select-BrowserField $chrome 'Chrome plain' 'plain' | Out-Null
    $ms = Wait-Panel 8 $chrome
    Check 'Chrome: a selection in a text box shows a suggestion, no shortcut pressed' ($ms -ge 0) "after $ms ms, front: '$([Desk]::Title([Desk]::GetForegroundWindow()))'"
    $line = Wait-Log $mark " automatic ${img}: after selection change, shown" 6
    Check 'Chrome: the log says it was shown' ([bool]$line) $(if ($line) { Bare $line } else { Automatic-Last $mark })
    Shot 'automatic-chrome'
    Panel-Close

    # A password field shows nothing, and the log says its selection was seen and not read.
    $mark = Log-Mark
    Select-BrowserField $chrome 'Chrome password' 'password' | Out-Null
    $refused = 'skipped: the selection couldn.t be read .SuperEditr doesn.t read password fields'
    $silent = 'skipped: the selection couldn.t be read .Google Chrome isn.t responding'
    $line = Wait-Until 'SuperEditr to skip the password field' 5 { Log-Since $mark | Where-Object { $_ -match $refused -or $_ -match $silent } | Select-Object -First 1 }
    # On a busy test machine Chrome once took over 3 s to answer UI Automation for this field, so
    # SuperEditr couldn't tell it was a password field and read nothing: what this step checks
    # didn't happen. The field is then left and selected once more.
    if ("$line" -match $silent) {
      Note "Chrome didn't answer UI Automation for the password field in time; selecting it again"
      $left = Cdp "(() => { const f = document.getElementById('password'); f.setSelectionRange(0, 0); f.blur(); return document.activeElement !== f; })()"
      if ($left -isnot [bool] -or -not $left) { throw "Fixture precondition failed for Chrome password. The page did not leave the field ($left)." }
      Start-Sleep 1
      $mark = Log-Mark
      Select-BrowserField $chrome 'Chrome password' 'password' | Out-Null
      $line = Wait-Log $mark $refused 5
    }
    Check 'Chrome: the log says the password field was not read' ([bool]$line) $(if ($line) { Bare $line } else { Automatic-Last $mark })
    Automatic-Nothing 'Chrome: a password field shows nothing' $mark $img $line
    Shot 'automatic-chrome-password'
    Panel-Close

    # An excluded app shows nothing, and the log says it was skipped.
    $mark = Log-Mark
    Settings-Edit { param($j) $j.excluded_apps = @($j.excluded_apps) + 'chrome.exe' } | Out-Null
    Automatic-Watching $mark 'Chrome excluded'
    $mark = Log-Mark
    Select-BrowserField $chrome 'Chrome rich' 'rich' | Out-Null
    $line = Wait-Log $mark 'skipped: the app is excluded' 5
    Check 'an excluded app: the selection is skipped' ([bool]$line) $(if ($line) { Bare $line } else { Automatic-Last $mark })
    Automatic-Nothing 'an excluded app shows nothing' $mark $img $line
    Shot 'automatic-excluded'
  } finally {
    Panel-Close
    Close-App notepad
    Close-App chrome
    if ($before) { Settings-Restore $before }
  }
  End-Case
}

# The formats document: a heading, bold, italics, a link, code, lists, a quote, a code block and a
# line break, with typos (tests/ui/composers).
# - "steps": a proofread of five changes away from the edges of the link, bold and code, two of them
#   in the quote, is pasted change by change over only the words it fixes, so every editor keeps
#   every structure, whatever it does with pasted HTML.
# - "formats": one fix is a comma right after the link, where editors differ in whether pasted text
#   joins the link, so the fix replaces the whole selection, with its formatting as HTML.
# The clipboard holds text, HTML and a private format beforehand, and all three come back.
function Formats-Case($w, $image) {
  $img = [regex]::Escape($image)
  foreach ($id in @('steps-div', 'steps-tiptap', 'steps-lexical', 'formats-tiptap', 'formats-lexical')) {
    Clip-SetRich "Brynlee's copy before $id."
    $before = Clip-Digest
    $mark = Log-Mark
    Review "Edge $id" $image "edge-$id" -beforeReview {
      Select-BrowserFieldQuickly $w 'Edge' $id | Out-Null
      $script:Structure = (Cdp "document.getElementById('$id-state').textContent") -replace '; text=.*$', ''
    }
    $structure = $script:Structure
    Check "Edge ${id}: Alt+Enter applies, verified" ($script:Result -match ': applied') $script:Result
    $how = (Log-Since $mark | Where-Object { $_ -match " paste ${img}: " } | ForEach-Object { Bare $_ }) -join '; '
    if ($id -like 'steps-*') {
      Check "Edge ${id}: the proofread is applied in place" ($how -match 'applied in place: 5 changes in \d writes') $how
    } else {
      Check "Edge ${id}: the whole selection is replaced, with its formatting as HTML" ($how -match 'the whole selection: ' -and $how -match 'goes as HTML') $how
    }
    $state = Cdp "document.getElementById('$id-state').textContent"
    $fixed = if ($id -like 'steps-*') { 'fixed the .*Second step.*really good news for the team' } else { 'fixed the .*Second step.*really good news' }
    Check "Edge ${id}: the fixes land" ("$state" -match $fixed -and "$state" -notmatch 'you you') (Flat $state 520)
    Check "Edge ${id}: every structure is kept" ((("$state") -replace '; text=.*$', '') -eq $structure) "was $structure; is $(("$state") -replace '; text=.*$', '')"
    Start-Sleep -Milliseconds 300
    $after = Clip-Digest
    Check "Edge ${id}: the clipboard is put back with every format" ($after -eq $before -and $before -notmatch 'absent') "before: $before; after: $after"
    Shot "edge-$id-applied"
  }
}

# The text in a window's elements that hold text, such as a terminal's screen.
function Terminal-Text($w) {
  try {
    $c = New-Object Windows.Automation.PropertyCondition ([Windows.Automation.AutomationElement]::IsTextPatternAvailableProperty), $true
    ([Windows.Automation.AutomationElement]::FromHandle($w).FindAll($Tree, $c) | ForEach-Object {
      try { $_.GetCurrentPattern([Windows.Automation.TextPattern]::Pattern).DocumentRange.GetText(4000) } catch { }
    }) -join ' | '
  } catch { '' }
}
function Terminal-Case {
  Begin-Case terminal 'Windows Terminal: read with a guarded copy, copy-only'
  $before = @(Get-Process WindowsTerminal -ErrorAction SilentlyContinue | ForEach-Object Id)
  Start-Process wt.exe -ArgumentList '--title', 'SmokeTerminal', 'cmd.exe', '/k', 'echo Their going to love this, and it work good.'
  $w = Wait-Window WindowsTerminal '' 15
  Start-Sleep 3
  Bring-Front $w 'Windows Terminal'
  Check 'Windows Terminal opens' ($w -ne [IntPtr]::Zero -and [Desk]::GetForegroundWindow() -eq $w) "window '$([Desk]::Title($w))'"
  # The shell prints the sentence some time after the window shows.
  if (-not (Look-For 30 { (Terminal-Text $w) -like '*Their going to love this*' } 500)) { Note "Windows Terminal didn't show the sentence; going on" }
  # Windows Terminal's own Select all.
  Key 'ctrl+shift+a'
  Start-Sleep -Milliseconds 500
  Clip-Set 'Rhyan copied this before the terminal.'
  $mark = Log-Mark
  Review 'Windows Terminal' 'WindowsTerminal.exe' 'terminal' 'copy'
  Check 'Windows Terminal: read, copy-only' ($script:Read -match 'read \d+ characters' -and $script:Read -match 'copy-only|CopyOnly') $script:Read
  # The spaces that pad each line to the window's width aren't changes.
  $count = if ($script:Shown -match '(\d+) changes?') { [int]$Matches[1] } else { -1 }
  Check "Windows Terminal: only the sentence's fix counts as a change" ($count -eq 1) "$count changes"
  $clip = Clip-Text
  Check 'Windows Terminal: Ctrl+C copied the fix' ($clip -like "*They're going*") "clipboard: $clip"
  $replaced = @(Log-Since $mark | Where-Object { $_ -match ' replace WindowsTerminal\.exe' })
  Check 'Windows Terminal: nothing is pasted into the terminal' ($replaced.Count -eq 0) ($replaced -join '; ')
  Shot 'terminal-after'
  Get-Process WindowsTerminal -ErrorAction SilentlyContinue | Where-Object { $before -notcontains $_.Id } | Stop-Process -Force
  End-Case
}

# Races --------------------------------------------------------------------------------------

$script:PadExe = ''
# Starts racepad.cs's editor titled "RacePad NAME" holding TEXT, with EXTRA arguments; its window.
function Pad-Open($name, $text, [string[]]$extra = @()) {
  if (-not $script:PadExe) {
    try { $script:PadExe = Helper-Path $Root 'racepad.cs' }
    catch { Note "couldn't build the test editor: $_" }
  }
  $file = "$Root\pad-$name.txt"
  [IO.File]::WriteAllText($file, $text, (New-Object Text.UTF8Encoding $false))
  Remove-Item "$file.out" -ErrorAction SilentlyContinue
  Start-Process $PadExe -ArgumentList (@($name, $file) + $extra)
  $w = Wait-Window racepad "RacePad $name" 15
  Start-Sleep -Milliseconds 500
  Bring-Front $w "RacePad $name"
  $w
}
# What the editor holds, from the file it writes on every change: readable even while it hangs.
function Pad-Text($name) {
  try { [IO.File]::ReadAllText("$Root\pad-$name.txt.out", [Text.Encoding]::UTF8) } catch { '(unreadable)' }
}
function Pad-Close { Close-App racepad }
function Panel-Close {
  if ((Panel) -ne [IntPtr]::Zero) { Key 'esc'; Wait-Closed 10 -Plain | Out-Null }
}
function Notepad-Pattern($w) {
  $c = New-Object Windows.Automation.PropertyCondition ([Windows.Automation.AutomationElement]::ClassNameProperty), 'RichEditD2DPT'
  [Windows.Automation.AutomationElement]::FromHandle($w).FindFirst($Tree, $c).GetCurrentPattern([Windows.Automation.TextPattern]::Pattern)
}
# Selects the first or the last copy of TEXT in Notepad through UI Automation, as the user would with
# the mouse; returns the selection's text and where it starts, as "text@offset".
function Notepad-Select($w, $text, [switch]$Last) {
  try {
    $tp = Notepad-Pattern $w
    $r = $tp.DocumentRange.FindText($text, [bool]$Last, $false)
    $r.Select()
    Start-Sleep -Milliseconds 200
    $sel = $tp.GetSelection()[0]
    $before = $tp.DocumentRange.Clone()
    $before.MoveEndpointByRange([Windows.Automation.Text.TextPatternRangeEndpoint]::End, $sel, [Windows.Automation.Text.TextPatternRangeEndpoint]::Start)
    "$($sel.GetText(-1))@$($before.GetText(-1).Length)"
  } catch { "(couldn't select: $_)" }
}
# Whether TEXT is the sample with its fixes, once: a second paste would add another copy.
function Fixed-Once($text) {
  [regex]::Matches("$text", "They're going").Count -eq 1 -and "$text" -notmatch 'Their' -and "$text" -match 'tomorrow\.$'
}
# The outcome capture.log gave the latest apply: applied, uncertain, copy-only or clipboard kept.
function Outcome($line) {
  if ($line -match ': applied in ') { 'applied' }
  elseif ($line -match ': uncertain ') { 'uncertain' }
  elseif ($line -match ': clipboard kept ') { 'clipboard kept' }
  elseif ($line -match ': copy-only |focus not back') { 'copy-only' }
  else { "none ($line)" }
}

function Races-Case {
  Begin-Case races 'races while a fix is applied: duplicate text, the focus moving, a copy, a late paste, a hung app'

  # Duplicate text: the second of two identical sentences is fixed, and only it.
  $twice = 'Their going to love this. Their going to love this.'
  $w = Notepad-Open $twice
  $sel = Notepad-Select $w 'Their going to love this.' -Last
  Check 'duplicate: the second of two identical sentences is selected' ($sel -eq 'Their going to love this.@26') $sel
  Clip-Set 'Brynlee copied this before the duplicate.'
  Review 'duplicate' 'Notepad.exe' 'race-duplicate'
  Check 'duplicate: the fix is applied' ((Outcome $script:Result) -eq 'applied') $script:Result
  $t = Notepad-Text $w
  Check 'duplicate: only the selected sentence changed' ($t -eq "Their going to love this. They're going to love this.") $t
  Check 'duplicate: the clipboard is put back' ((Clip-Text) -eq 'Brynlee copied this before the duplicate.') (Clip-Text)
  # The same sentence, but the user selects the first copy while the panel is open: nothing is
  # written, and SuperEditr doesn't go looking for the text elsewhere.
  $w = Notepad-Open $twice
  Notepad-Select $w 'Their going to love this.' -Last | Out-Null
  Review 'duplicate moved' 'Notepad.exe' 'race-duplicate-moved' 'apply' {
    $script:Moved = Notepad-Select $w 'Their going to love this.'
  }
  Check 'duplicate moved: the first copy was selected while the panel was open' ($script:Moved -eq 'Their going to love this.@0') $script:Moved
  Check 'duplicate moved: nothing is replaced' ((Outcome $script:Result) -eq 'copy-only' -and $script:Result -match 'changed since') $script:Result
  $t = Notepad-Text $w
  Check 'duplicate moved: neither sentence changed' ($t -eq $twice) $t
  Panel-Close

  # The focus moves while the fix is applied. A decoy window comes to the front as the panel closes,
  # once, then again and again for 1.5 s. Whatever happens, the decoy never gets a paste, and Notepad
  # holds either the fix or its own text.
  $decoyText = 'Kyndal is typing here, and nothing should be pasted into it.'
  $decoy = Pad-Open 'decoy' $decoyText
  foreach ($steal in @(@{ Name = 'once'; Hold = 0 }, @{ Name = 'repeatedly'; Hold = 1500 })) {
    $label = "focus moved $($steal.Name)"
    $w = Notepad-Open $Sample
    Key 'ctrl+a'
    Clip-Set "Rhyan copied this before the focus moved $($steal.Name)."
    $hold = $steal.Hold
    Review $label 'Notepad.exe' "race-focus-$($steal.Name)" 'apply' {
      [Desk]::RaceAfterPanelHides((Panel), 0, $decoy, $hold, [NullString]::Value)
    }
    Start-Sleep -Milliseconds ([Math]::Max(0, $hold - 500))
    $outcome = Outcome $script:Result
    Note "${label}: $([Desk]::RaceReport()); outcome $outcome"
    Check "${label}: nothing is pasted into the window that took the focus" ((Pad-Text 'decoy') -eq $decoyText) (Pad-Text 'decoy')
    $t = Notepad-Text $w
    Check "${label}: Notepad holds the fix only if it was applied, and its own text otherwise" (($outcome -eq 'applied' -and (Fixed-Once $t)) -or ($outcome -eq 'copy-only' -and $t -eq $Sample)) "$outcome; $t"
    Shot "race-focus-$($steal.Name)-after"
    Panel-Close
  }
  Pad-Close

  # The user copies something while the fix is applied, at several moments. Their copy is never
  # pasted, and it's what the clipboard holds afterwards, whatever SuperEditr was doing then.
  foreach ($delay in 0, 20, 40, 70, 150) {
    $label = "copy after $delay ms"
    $w = Notepad-Open $Sample
    Key 'ctrl+a'
    Clip-Set 'Rhyan copied this before the fix.'
    $copy = "Brynlee copied this $delay ms into the fix."
    Review $label 'Notepad.exe' "race-copy-$delay" 'apply' {
      [Desk]::RaceAfterPanelHides((Panel), $delay, [IntPtr]::Zero, 0, $copy)
    }
    Start-Sleep -Milliseconds 500
    $outcome = Outcome $script:Result
    Note "${label}: $([Desk]::RaceReport()); outcome $outcome"
    $t = Notepad-Text $w
    Check "${label}: the copy isn't pasted, and Notepad holds the fix or its own text" ($t -notlike '*Brynlee*' -and (($outcome -eq 'applied' -and (Fixed-Once $t)) -or ($outcome -ne 'applied' -and $t -eq $Sample))) "$outcome; $t"
    Check "${label}: the clipboard keeps the user's copy" ((Clip-Text) -eq $copy) "$outcome; clipboard: $(Clip-Text)"
    Panel-Close
  }
  Close-App notepad

  # A paste the app acts on late: SuperEditr can't confirm it in time, says so, never tries again
  # and doesn't put the old clipboard back, so the late paste brings the fix, once.
  $late = Pad-Open 'late' $Sample @('--paste-delay', '2500')
  Key 'ctrl+a'
  Clip-Set 'Rhyan copied this before the late paste.'
  $lateMark = Log-Mark
  Review 'late paste' 'racepad.exe' 'race-late'
  Check 'late paste: the read is known safe' ($script:Read -match 'via UI Automation.*KnownSafe') $script:Read
  Check 'late paste: the outcome is uncertain' ((Outcome $script:Result) -eq 'uncertain') $script:Result
  $text = Wait-PanelText "couldn.t confirm" 3
  Check 'late paste: the panel says the change couldn''t be confirmed and offers the suggestion' ($text -match "couldn.t confirm" -and $text -match 'Copy suggestion') $text
  Shot 'race-late-uncertain'
  # The fix showing up in the field is the late paste landing; the clipboard and log are read after it.
  Wait-Until 'the late paste' 8 { Fixed-Once (Pad-Text 'late') } 200 | Out-Null
  Check 'late paste: the late paste brings the fix, once' (Fixed-Once (Pad-Text 'late')) (Pad-Text 'late')
  Check 'late paste: the clipboard still holds the fix, not the old clipboard' (Fixed-Once (Clip-Text)) (Clip-Text)
  $replaces = @(Log-Since $lateMark | Where-Object { $_ -match ' replace racepad\.exe' })
  Check 'late paste: the fix was pasted once and never again' ($replaces.Count -eq 1) (($replaces | ForEach-Object { Bare $_ }) -join '; ')
  Panel-Close
  Pad-Close

  # A window that stops responding, three times over: each review gives up within a bound and says
  # so, the keys it sent don't change the clipboard once the app wakes, and afterwards a review works.
  $hang = "$Root\hang-now.txt"
  $hung = Pad-Open 'hung' $Sample @('--hang-file', $hang)
  Key 'ctrl+a'
  Clip-Set 'Rhyan copied this before the app hung.'
  foreach ($i in 1, 2, 3) {
    Bring-Front $hung 'RacePad hung'
    '4000' | Set-Content $hang
    Start-Sleep -Milliseconds 400
    $mark = Log-Mark
    $sw = [Diagnostics.Stopwatch]::StartNew()
    Key 'ctrl+shift+f2'
    # A time limit of SuperEditr's own, so one this wait doesn't stretch.
    $text = Wait-PanelText 'responding' 6 -Plain
    $ms = [int]$sw.Elapsed.TotalMilliseconds
    Check "hung $($i): the review says the app isn't responding, within 3 s" ($text -match 'responding' -and $ms -lt 3000) "after $ms ms: $text"
    if ($i -eq 1) { Shot 'race-hung' }
    Panel-Close
    Start-Sleep 5
    Check "hung $($i): once the app answers again, the clipboard is still the user's" ((Clip-Text) -eq 'Rhyan copied this before the app hung.') (Clip-Text)
    Check "hung $($i): nothing changed in the app" ((Pad-Text 'hung') -eq $Sample) (Pad-Text 'hung')
  }
  Bring-Front $hung 'RacePad hung'
  Key 'ctrl+a'
  Review 'after the hangs' 'racepad.exe' 'race-hung-recovered'
  Check 'after the hangs: a review is read and applied' ($script:Read -match 'KnownSafe' -and (Outcome $script:Result) -eq 'applied') "$script:Read; $script:Result"
  Check 'after the hangs: the app holds the fix' (Fixed-Once (Pad-Text 'hung')) (Pad-Text 'hung')
  Pad-Close
  End-Case
}

# WebView2 -----------------------------------------------------------------------------------

# SuperEditr's WebView2 processes: its browser processes and everything they started.
function Wv2-Processes {
  $app = @(Get-Process supereditr -ErrorAction SilentlyContinue | ForEach-Object Id)
  $all = @(Get-CimInstance Win32_Process -Filter "Name='msedgewebview2.exe'")
  $browsers = @($all | Where-Object { $app -contains $_.ParentProcessId })
  @($browsers) + @($all | Where-Object { ($browsers.ProcessId -contains $_.ParentProcessId) })
}

function Webview-Case {
  Begin-Case webview "WebView2's processes stop under SuperEditr, as in a crash or an update: the panel and Settings come back"
  # The pages' renderers first: each page is loaded again.
  $mark = Log-Mark
  $renderers = @(Wv2-Processes | Where-Object { $_.CommandLine -match '--type=renderer' })
  $renderers | ForEach-Object { Stop-Process -Id $_.ProcessId -Force -ErrorAction SilentlyContinue }
  $line = Wait-Log $mark 'webview: the overlay window.s Renderer process stopped' 10
  Check "the panel's page is loaded again when its renderer stops" ([bool]$line) "$($renderers.Count) renderers stopped; $(Bare $line)"
  Start-Sleep 3
  $w = Notepad-Open $Sample
  Review 'after the renderers stopped' 'Notepad.exe' 'webview-renderer' -beforeReview { Select-NotepadAll $w }
  Check 'after the renderers stopped: a review applies' ((Outcome $script:Result) -eq 'applied') $script:Result
  # Then the browser process, with everything it started: each window is made again.
  $mark = Log-Mark
  $before = @(Wv2-Processes)
  $before | ForEach-Object { Stop-Process -Id $_.ProcessId -Force -ErrorAction SilentlyContinue }
  $made = Wait-Log $mark 'webview: made the overlay window again' 15
  Check 'the panel is made again when the browser process stops' ([bool]$made) "$($before.Count) processes stopped; $(Bare $made)"
  Start-Sleep 3
  $after = @(Wv2-Processes)
  Note "SuperEditr $(@(Get-Process supereditr -ErrorAction SilentlyContinue).Id -join ','); WebView2 processes: $((@(Get-CimInstance Win32_Process -Filter "Name='msedgewebview2.exe'") | ForEach-Object { "$($_.ProcessId)<$($_.ParentProcessId)" }) -join ' ')"
  Check 'a new WebView2 browser process runs' ($after.Count -gt 0 -and -not ($after | Where-Object { $before.ProcessId -contains $_.ProcessId })) "$($after.Count) processes"
  $w = Notepad-Open $Sample
  Review 'after the browser process stopped' 'Notepad.exe' 'webview-browser' -beforeReview { Select-NotepadAll $w }
  Check 'after the browser process stopped: a review applies' ((Outcome $script:Result) -eq 'applied') $script:Result
  $t = Notepad-Text $w
  Check 'after the browser process stopped: Notepad holds the fix' ($t -like "*They're going*") $t
  Close-App notepad
  # A second launch opens Settings, which shows its pages again.
  App-Start
  $t = Wait-SettingsText '*Get Started*' 15
  Check 'Settings shows its pages again' ($t -like '*Get Started*') $(if ($t -like '*Get Started*') { 'Get Started is there' } else { "'$t'" })
  Shot 'webview-settings'
  $s = Settings-Window
  if ($s -ne [IntPtr]::Zero) { [Desk]::Close($s) }
  End-Case
}

# Locking ------------------------------------------------------------------------------------

# Asks the controller (ui-smoke-windows.sh) to do WHAT outside this session, and waits for its answer.
function Ask($what, $secs) {
  Remove-Item "$Out\answer.txt" -ErrorAction SilentlyContinue
  $what | Set-Content "$Out\ask.txt"
  Wait-Until "the controller to $what" $secs { Test-Path "$Out\answer.txt" } 500 -waitCeiling (2 * $secs) -waitAlive { $true } -waitSaw { } | Out-Null
  $answer = if (Test-Path "$Out\answer.txt") { (Get-Content "$Out\answer.txt" -Raw).Trim() } else { '(no answer)' }
  Remove-Item "$Out\ask.txt", "$Out\answer.txt" -ErrorAction SilentlyContinue
  $answer
}
function Epoch { [DateTimeOffset]::UtcNow.ToUnixTimeMilliseconds() / 1000.0 }
function Log-Time($line) { if ("$line" -match '^(\d+\.\d+) ') { [double]$Matches[1] } else { 0 } }

function Lock-Case {
  Begin-Case lock 'the session locks with the panel open: nothing shows on the lock screen or is pasted, and unlocking finds it closed'
  $w = Notepad-Open $Sample
  Key 'ctrl+a'
  Clip-Set 'Rhyan copied this before locking.'
  Key 'ctrl+shift+f2'
  $ms = Wait-Panel 6
  $text = Wait-PanelText '\d+ changes?' 15
  Check 'the panel is open with a fix before locking' ($ms -ge 0 -and $text -match '\d+ changes?') "after $ms ms"
  Shot 'lock-panel-open'
  $mark = Log-Mark
  $locked = Epoch
  rundll32.exe user32.dll,LockWorkStation
  Start-Sleep 3
  Wait-Until 'the session to lock' 3 { [Desk]::GetForegroundWindow() -eq [IntPtr]::Zero } | Out-Null
  Check 'the session is locked: no window of it is in front' ([Desk]::GetForegroundWindow() -eq [IntPtr]::Zero) "front: $([Desk]::GetForegroundWindow())"
  # The controller photographs the console, presses the review shortcut there, and unlocks by
  # connecting the session to the console again.
  $answer = Ask 'lock' 150
  $unlocked = Epoch
  Check 'the controller pressed the shortcut at the lock screen and unlocked' ($answer -match 'unlocked') $answer
  # Time for anything SuperEditr did late to show; the log is read after the review below, which is
  # the sign it was running and logging all along.
  Start-Sleep 2
  $p = Panel
  Check 'after unlocking, the panel is closed' ($p -eq [IntPtr]::Zero) "panel $p"
  $t = Notepad-Text $w
  Check 'after unlocking, Notepad holds its own text' ($t -eq $Sample) $t
  Check 'after unlocking, the clipboard is the user''s' ((Clip-Text) -eq 'Rhyan copied this before locking.') (Clip-Text)
  Shot 'lock-unlocked'
  # Everything works as before. Notepad redraws when the session comes back, and once didn't answer
  # UI Automation in time right after; it is selected as in the other cases, once it answers.
  Bring-Front $w 'Notepad'
  Review 'after unlocking' 'Notepad.exe' 'lock-review' -beforeReview { Select-NotepadAll $w }
  Check 'after unlocking: a review applies' ((Outcome $script:Result) -eq 'applied') $script:Result
  $while = @(Log-Since $mark | Where-Object { $t = Log-Time $_; $t -ge $locked -and $t -le $unlocked })
  $reviews = @(Log-Since $mark | Where-Object { $_ -match ' shortcut 0x1' })
  Check 'no review started or text was replaced while locked' ($reviews.Count -eq 1 -and -not ($while | Where-Object { $_ -match ' shortcut 0x1| replace ' })) "$($reviews.Count) review shortcut lines since locking, 1 expected (the review after unlocking); while locked: $(($while | ForEach-Object { Bare $_ }) -join '; ')"
  Close-App notepad
  End-Case
}

# Prepares a test machine for a snapshot that runs start from (ui-smoke-windows.sh --prepare): opens
# each app the tests use once, as they do, so a run doesn't pay for their first start.
function WarmUp-Case {
  Begin-Case warm-up 'Notepad, Edge, Chrome and Windows Terminal opened once'
  $w = Notepad-Open $Sample
  Check 'Notepad opens with the text' ((Notepad-Text $w) -eq $Sample) (Notepad-Text $w)
  Close-App notepad
  foreach ($b in @('Edge', $Edge, 'msedge', 9223), @('Chrome', $Chrome, 'chrome', 9222)) {
    $w = Browser-Open @b
    Check "$($b[0]) answers UI Automation with the focused field" ([Windows.Automation.AutomationElement]::FocusedElement.Current.ControlType -eq $EditType)
    Close-App $b[2]
    Remove-Item -Recurse -Force "$env:TEMP\smoke-$($b[0])-profile" -ErrorAction SilentlyContinue
  }
  $before = @(Get-Process WindowsTerminal -ErrorAction SilentlyContinue | ForEach-Object Id)
  Start-Process wt.exe -ArgumentList '--title', 'SmokeTerminal', 'cmd.exe', '/k', 'echo ready'
  Check 'Windows Terminal opens' ((Wait-Window WindowsTerminal '' 15) -ne [IntPtr]::Zero)
  Start-Sleep 3
  Get-Process WindowsTerminal -ErrorAction SilentlyContinue | Where-Object { $before -notcontains $_.Id } | Stop-Process -Force
  End-Case
}

# Run ----------------------------------------------------------------------------------------

# Runs one case. A case that stops early fails, saying why, and the next case still runs: each
# starts its own apps. A case that couldn't bring its window to the front has already failed a check
# naming what had the foreground.
# Once Windows has blocked SuperEditr, or its program file is gone, no other case runs.
function Run-Case($case) {
  if ($script:Blocked) { return }
  try { & $case }
  catch {
    if ("$_" -like 'Case stopped:*') { Note "$_" }
    else { Check 'the case ran to the end' $false "$_ at $($_.InvocationInfo.PositionMessage)" }
    [Desk]::ReleaseModifiers()
    Panel-Close
    if ($script:OpenCase) { End-Case }
  }
  App-Present "after the $script:Case case" | Out-Null
}

Remove-Item "$Out\results.tsv", "$Out\summary.txt", "$Out\done.txt", "$Out\capture.log", "$Out\timings.tsv" -ErrorAction SilentlyContinue
Remove-Item "$Shots\*" -ErrorAction SilentlyContinue
$started = [Diagnostics.Stopwatch]::StartNew()
Say "SuperEditr Windows smoke tests, $([Environment]::OSVersion.VersionString), $(Get-Date -Format 'yyyy-MM-dd HH:mm')"
try {
  if ($Only -eq 'warm-up') { WarmUp-Case }
  elseif ((Install-Case | Select-Object -Last 1) -eq $true) {
    Run-Case { FirstRun-Case }
    if (Wants notepad) { Run-Case { Notepad-Case } }
    if (Wants keys) { Run-Case { Keys-Case } }
    if (Wants double-press) { Run-Case { Double-Case } }
    if (Wants hook) { Run-Case { Hook-Case } }
    if (Wants edge) { Run-Case { Browser-Case 'Edge' $Edge 'msedge' 'msedge.exe' 9223 } }
    if (Wants chrome) { Run-Case { Browser-Case 'Chrome' $Chrome 'chrome' 'chrome.exe' 9222 } }
    if (Wants automatic) { Run-Case { Automatic-Case } }
    if (Wants terminal) { Run-Case { Terminal-Case } }
    if (Wants races) { Run-Case { Races-Case } }
    if (Wants lock) { Run-Case { Lock-Case } }
    if (Wants webview) { Run-Case { Webview-Case } }
    if (-not $script:Blocked) {
      Begin-Case watchdog "SuperEditr kept running"
      Check 'SuperEditr is still running' ([bool](Get-Process supereditr -ErrorAction SilentlyContinue))
      End-Case
    }
  }
} catch {
  $script:Case = 'driver'
  Check 'the driver ran to the end' $false "$_ at $($_.InvocationInfo.PositionMessage)"
} finally {
  Copy-Item $Trace "$Out\capture.log" -ErrorAction SilentlyContinue
  try { Write-Timings $started.Elapsed.TotalSeconds } catch { Note "no timings: $_" }
  Say ''; Say "$script:Passed passed, $script:Failed failed in $([int]$started.Elapsed.TotalSeconds) s"
  [Desk]::ReleaseModifiers()
  "$script:Passed $script:Failed" | Set-Content "$Out\done.txt"
}
