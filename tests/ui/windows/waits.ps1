# How the Windows smoke tests wait. driver.ps1 dot-sources this file, and waits-test.ps1 tests it
# with a pretend clock. Keep it ASCII (see driver.ps1).
#
# A check must fail because SuperEditr did the wrong thing or stopped making progress, never because
# the test machine is slow. So a wait that decides a check goes through Wait-Until: it has a usual
# time, and goes on past it, up to $WaitsCeiling, for as long as what it waits for is alive. Look-For
# is for a look that may well find nothing (a retry, a wait for something to settle): it ends at its
# time and says nothing.
#
# Both run a PROBE until it gives something, and return that; nothing when it never does. A probe
# sees its caller's variables, so everything here is named $wait*, to hide none of them. A window's
# handle of zero counts as something in PowerShell: a probe compares it with [IntPtr]::Zero.

# The longest a wait goes on, in seconds: several times what the slowest has needed. A hung
# SuperEditr ends a wait here.
$WaitsCeiling = 120
# Once the run is this old, in seconds, waits end at their usual times, so a SuperEditr that fails
# everything still ends the run in time. A run usually takes under ten minutes; the driver's task is
# stopped at 45 (admin.ps1 start), and ui-smoke-windows.sh stops waiting for it after 40.
$WaitsExtendFor = 25 * 60

function Wait-Now { [Diagnostics.Stopwatch]::GetTimestamp() / [double][Diagnostics.Stopwatch]::Frequency }
function Wait-Pause($waitMs) { Start-Sleep -Milliseconds $waitMs }
$script:WaitsFrom = Wait-Now

function Look-For($waitSecs, [scriptblock]$waitProbe, $waitEvery = 100) {
  $waitStart = Wait-Now
  while ($true) {
    $waitGot = & $waitProbe
    if ($waitGot) { return $waitGot }
    if ((Wait-Now) - $waitStart -ge $waitSecs) { return }
    Wait-Pause $waitEvery
  }
}

# Waits for WHAT, as in "Notepad's window to show", by PROBE, usually within USUAL seconds. Past
# that it goes on while ALIVE says so, asking once a second and stopping at the second "no" in a
# row. A wait that succeeds past its usual time says so in a NOTE. One that gives up says why, and
# then each line SAW gives, what there was instead. A probe that throws ends the wait.
function Wait-Until($waitWhat, $waitUsual, [scriptblock]$waitProbe, $waitEvery = 100, $waitCeiling = 0,
  [scriptblock]$waitAlive = { App-Alive }, [scriptblock]$waitSaw = { App-Saw }) {
  if (-not $waitCeiling) { $waitCeiling = $WaitsCeiling }
  $waitCeiling = [Math]::Max($waitCeiling, $waitUsual)
  $waitStart = Wait-Now
  $waitAsked = 0
  $waitGone = 0
  while ($true) {
    $waitGot = & $waitProbe
    $waitTook = (Wait-Now) - $waitStart
    if ($waitGot) {
      if ($waitTook -gt $waitUsual) { Note "slow: waited $([int]$waitTook) s for $waitWhat, usually under $waitUsual s" }
      return $waitGot
    }
    if ($waitTook -ge $waitUsual) {
      $waitWhy = ''
      if ($waitTook -ge $waitCeiling) { $waitWhy = 'the longest wait' }
      elseif ((Wait-Now) - $script:WaitsFrom -ge $WaitsExtendFor) { $waitWhy = 'this run is too old to wait longer' }
      elseif (-not $waitAsked -or (Wait-Now) - $waitAsked -ge 1) {
        $waitAsked = Wait-Now
        if (& $waitAlive) { $waitGone = 0 } else { $waitGone++ }
        if ($waitGone -ge 2) { $waitWhy = 'what it waits for is no longer running' }
      }
      if ($waitWhy) {
        Note "gave up after $([int]$waitTook) s waiting for ${waitWhat}: $waitWhy"
        & $waitSaw | ForEach-Object { Note "  saw: $_" }
        return
      }
    }
    Wait-Pause $waitEvery
  }
}
