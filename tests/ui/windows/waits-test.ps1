# Tests waits.ps1 with a pretend clock, which moves only while a wait pauses or a probe says it took
# time, and checks the driver's own source: that every script here parses and is ASCII, and that the
# driver has no timed loop of its own. Run by waits-test.sh.
$ErrorActionPreference = 'Stop'
$here = Split-Path -Parent $MyInvocation.MyCommand.Path
. "$here\waits.ps1".Replace('\', [IO.Path]::DirectorySeparatorChar)
$script:Now = 1000.0
function Wait-Now { $script:Now }
function Wait-Pause($waitMs) { $script:Now += $waitMs / 1000.0 }
$script:Notes = @()
function Note($text) { $script:Notes += "$text" }
$script:Alive = { $true }
function App-Alive { & $script:Alive }
function App-Saw { 'SuperEditr runs'; 'no windows' }
$script:Bad = 0
function Is($what, $got, $wanted) {
  if ("$got" -ceq "$wanted") { "ok   $what" } else { "FAIL ${what}: got '$got', wanted '$wanted'"; $script:Bad++ }
}
# A new case: the run AGE seconds old, the app alive by ALIVE.
function Reset($alive = { $true }, $age = 0) {
  $script:Now = 1000.0; $script:WaitsFrom = 1000.0 - $age; $script:Notes = @(); $script:Alive = $alive
}
function Took { [int]($script:Now - 1000) }

Reset
Is 'what the probe gives comes back' (Wait-Until 'it' 5 { if ((Took) -ge 2) { 'here' } }) 'here'
Is 'as soon as it does' (Took) 2
Is 'and within the usual time nothing is noted' $script:Notes.Count 0

Reset
Is 'a slow machine: a live app is waited for past the usual time' (Wait-Until 'Settings' 20 { if ((Took) -ge 70) { 'here' } }) 'here'
Is 'and the slowness is noted' ($script:Notes -join '/') 'slow: waited 70 s for Settings, usually under 20 s'

Reset { (Took) -lt 5 }
Is 'an app that stopped: the wait gives nothing' ([string](Wait-Until 'Settings' 20 { })) ''
Is 'and ends soon after the usual time' (Took) 21
Is 'saying why and what there was' ($script:Notes -join '/') 'gave up after 21 s waiting for Settings: what it waits for is no longer running/  saw: SuperEditr runs/  saw: no windows'

# Gone for one look only, as while it starts again.
Reset { $script:Looks++; $script:Looks -ne 3 }
$script:Looks = 0
Is 'one look that misses the app does not end the wait' (Wait-Until 'it' 5 { if ((Took) -ge 30) { 'here' } }) 'here'

Reset
Is 'a hung app: the wait gives nothing' ([string](Wait-Until 'it' 5 { })) ''
Is 'and ends at the ceiling' (Took) $WaitsCeiling
Is 'saying so' $script:Notes[0] "gave up after $WaitsCeiling s waiting for it: the longest wait"

Reset
Wait-Until 'it' 5 { } -waitCeiling 30
Is 'a wait with a ceiling of its own ends there' (Took) 30
Reset
Wait-Until 'it' 150 { }
Is 'a usual time past the ceiling is kept' (Took) 150

Reset -age $WaitsExtendFor
Wait-Until 'it' 5 { }
Is 'in an old run a wait ends at its usual time' (Took) 5
Reset -age ($WaitsExtendFor - 10)
Wait-Until 'it' 5 { }
Is 'and one under way ends when the run gets that old' (Took) 10

# Each look takes 50 s, as when UI Automation hardly answers: the last one still counts.
Reset
Is 'a look that ends past the ceiling still counts' (Wait-Until 'it' 5 { $script:Now += 50; if ((Took) -ge 130) { 'here' } }) 'here'

Reset
$said = try { Wait-Until 'it' 5 { throw [OperationCanceledException]::new('focus lost') } } catch [OperationCanceledException] { 'thrown' }
Is 'a probe that throws ends the wait, with its own type of error' $said 'thrown'

# A function's variables, as the driver's Wait-Log and the rest use them, whatever their names.
function Uses($what, $usual, $probe, $start, $got) { Wait-Until 'it' 5 { "$what $usual $probe $start $got" } }
Is 'a probe sees the variables of the function that waits' (Uses a b c d e) 'a b c d e'

Reset
Is 'a look finds what is there' (Look-For 5 { if ((Took) -ge 2) { 'here' } }) 'here'
Reset { $false }
Look-For 5 { }
Is 'a look ends at its time, whatever is alive' (Took) 5
Is 'and notes nothing' $script:Notes.Count 0
Reset
Is 'a look of no time looks once' (Look-For 0 { 'here' }) 'here'

foreach ($file in Get-ChildItem $here -Filter *.ps1) {
  $errors = $null
  $tree = [Management.Automation.Language.Parser]::ParseFile($file.FullName, [ref]$null, [ref]$errors)
  Is "$($file.Name) parses" ($errors -join '; ') ''
  Is "$($file.Name) is ASCII" ([regex]::Match([IO.File]::ReadAllText($file.FullName), '[^\x00-\x7f]').Value) ''
  if ($file.Name -eq 'admin.ps1') {
    # Load only the status reader. No task is registered or run by this test.
    $reader = $tree.Find({ param($n) $n -is [Management.Automation.Language.FunctionDefinitionAst] -and $n.Name -eq 'Get-SmokeTaskState' }, $true)
    . ([scriptblock]::Create($reader.Extent.Text))
    function Get-ScheduledTask($name) {
      $script:Asked++
      if ($name -eq 'denied') { Write-Error 'access denied' -Category PermissionDenied -ErrorAction Stop }
      if ($script:Asked -le $script:Misses) { Write-Error 'missing task' -Category ObjectNotFound -ErrorAction Stop }
      @{ State = 'Running' }
    }
    $script:Asked = 0
    $script:Misses = 1
    Is 'a missing first status does not mean the task stopped' (Get-SmokeTaskState 'test') 'Running'
    Is 'the reader asked again' $script:Asked 2
    $script:Asked = 0
    $script:Misses = 100
    $failure = try { Get-SmokeTaskState 'test' } catch { $_.CategoryInfo.Category }
    Is 'a task still missing fails the read' $failure 'ObjectNotFound'
    Is 'the reader stops after four asks' $script:Asked 4
    $script:Asked = 0
    $failure = try { Get-SmokeTaskState 'denied' } catch { $_.CategoryInfo.Category }
    Is 'other status errors are reported immediately' $failure 'PermissionDenied'
    Is 'no retry after access denied' $script:Asked 1
    # What names a file Defender took away, and the limit on asking it.
    foreach ($name in 'Run-Limited', 'Find-Quarantined') {
      $part = $tree.Find({ param($n) $n -is [Management.Automation.Language.FunctionDefinitionAst] -and $n.Name -eq $name }, $true)
      . ([scriptblock]::Create($part.Extent.Text))
    }
    $listed = 'The following items are quarantined:', '', 'ThreatName = Virus:Win32/QuillPoint.A',
      '      file:C:\Other\setup.exe quarantined at 1/1/2026 1:00:00 PM (UTC)', 'ThreatName = Virus:Win32/QuillPoint.B',
      '      file:C:\SmokeWin\setup.exe quarantined at 1/1/2026 2:00:00 PM (UTC)'
    Is 'a quarantined file is named by its own threat' (@(Find-Quarantined $listed 'C:\SmokeWin\setup.exe') -join '/') 'Threat Name: Virus:Win32/QuillPoint.B; file:C:\SmokeWin\setup.exe quarantined at 1/1/2026 2:00:00 PM (UTC)'
    Is 'a file not in quarantine is not' @(Find-Quarantined $listed 'C:\SmokeWin\setup').Count 0
    $shell = (Get-Process -Id $PID).Path
    $ran = Run-Limited $shell '-NoProfile -Command "''one''; ''two''; exit 2"' 60
    Is 'a limited run gives the exit code' $ran.Code 2
    Is 'and what was printed' (($ran.Lines | Where-Object { $_ }) -join '/') 'one/two'
    $clock = [Diagnostics.Stopwatch]::StartNew()
    $ran = Run-Limited $shell '-NoProfile -Command "Start-Sleep 60"' 1
    Is 'one past its limit gives no code' ($null -eq $ran.Code) 'True'
    Is 'and is ended' ($clock.Elapsed.TotalSeconds -lt 30) 'True'
  }
  if ($file.Name -ne 'driver.ps1') { continue }
  # Load only what tells an antivirus block from another error, and what each case's end does with one.
  foreach ($name in 'Virus-Error', 'App-Blocked', 'App-Present', 'App-Start', 'Run-Case') {
    $part = $tree.Find({ param($n) $n -is [Management.Automation.Language.FunctionDefinitionAst] -and $n.Name -eq $name }, $true)
    . ([scriptblock]::Create($part.Extent.Text))
  }
  function Check($name, $ok, $detail) { if (-not $ok) { $script:Fails += "$name" } }
  function Panel-Close { }
  function End-Case { $script:OpenCase = '' }
  function Start-Process { throw $script:StartError }
  # The helper Run-Case calls is compiled only on a test machine.
  if (-not ('Desk' -as [type])) { Add-Type 'public static class Desk { public static void ReleaseModifiers() {} }' }
  $virus = ([ComponentModel.Win32Exception]225).Message
  $App = $file.FullName
  $script:Blocked = $false; $script:Fails = @(); $script:Ran = 0
  $script:StartError = "This command cannot be run due to the error: $virus"
  Run-Case { $script:OpenCase = 'one'; App-Start }
  Run-Case { $script:Ran++ }
  Is 'a start blocked as a virus fails one check' ($script:Fails -join '/') 'Windows lets SuperEditr run'
  Is 'and closes its case' $script:OpenCase ''
  Is 'and no other case runs' $script:Ran 0
  $script:Blocked = $false; $script:Fails = @()
  $script:StartError = 'The system cannot find the file specified'
  Run-Case { App-Start }
  Run-Case { $script:Ran++ }
  Is 'another failure to start fails its own case' ($script:Fails -join '/') 'the case ran to the end'
  Is 'and the next case runs' $script:Ran 1
  $App = "$here\removed.exe"
  $script:Fails = @()
  Run-Case { $script:Case = 'two' }
  Run-Case { $script:Ran++ }
  Is 'a removed program fails one check' ($script:Fails -join '/') 'Windows lets SuperEditr run'
  Is 'and the rest do not run' $script:Ran 1
  $script:Blocked = $false; $script:Fails = @()
  Run-Case { App-Start }
  Is 'a program removed before a start fails only that check' ($script:Fails -join '/') 'Windows lets SuperEditr run'
  $script:Blocked = $false; $script:Fails = @()
  App-Present 'soon after the install' | Out-Null
  Is 'and so does one removed soon after the install' ($script:Fails -join '/') 'Windows lets SuperEditr run'
  # A loop that sleeps is a wait of its own, with a time limit a slow machine can miss. Pacing
  # the retry of a notification or a browser's answers isn't one; those functions are named here.
  $paced = 'Select-BrowserFieldQuickly'
  $loops = $tree.FindAll({ param($n) $n -is [Management.Automation.Language.LoopStatementAst] -and $n -isnot [Management.Automation.Language.ForEachStatementAst] }, $true)
  $own = foreach ($loop in $loops) {
    if ($loop.Extent.Text -notmatch 'Start-Sleep') { continue }
    $in = $loop.Parent
    while ($in -and $in -isnot [Management.Automation.Language.FunctionDefinitionAst]) { $in = $in.Parent }
    if ($in.Name -notin $paced) { "line $($loop.Extent.StartLineNumber) in $($in.Name)" }
  }
  Is 'every wait in the driver goes through waits.ps1' ($own -join '; ') ''
}
if ($script:Bad) { "waits-test: $script:Bad failed"; exit 1 }
'waits-test: all passed'
