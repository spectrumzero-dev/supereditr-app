# The Windows smoke tests' steps that need an administrator, run over SSH by
# scripts/ui-smoke-windows.sh. Keep this file ASCII (see driver.ps1).
#
# Only for a disposable test machine: it turns Smart App Control off, connects a locked session to
# the console through a SYSTEM task without its password, and changes the display scale and restarts.
#
#   admin.ps1 smart-app-control-off       turns Smart App Control off, so an unsigned installer runs
#   admin.ps1 start ROOT USER [ONLY]      runs ROOT\driver.ps1 in USER's desktop session (ONLY: cases, comma-separated)
#   admin.ps1 state ROOT                  "done", "running", "asking <what>" (the driver waits for the
#                                         controller to do something) or "stopped (<task result>)"
#   admin.ps1 stop                        ends the driver's task and removes it
#   admin.ps1 detections ROOT USER        what Windows' antivirus found or blocked since ROOT was made,
#                                         its definitions' version, and what a scan of the installer
#                                         and of USER's SuperEditr finds now, or the quarantine's
#                                         name for one that is gone; removes nothing
#   admin.ps1 session ROOT USER           "yes" when USER is signed in at the console
#   admin.ps1 unlock ROOT USER            disconnects USER's locked console session and connects it to
#                                         the console again, which skips the password (test machines only)
#   admin.ps1 scale ROOT USER PERCENT     sets USER's display scale and restarts the machine; it takes
#                                         effect at the next sign-in (autologon)
#   admin.ps1 scale-is ROOT USER          USER's display scale, in percent
#   admin.ps1 boot-time                   when Windows last started
#   admin.ps1 helpers ROOT                compiles the helper programs from ROOT into the folder where
#                                         every run finds them (helpers.ps1), for a snapshot prepared
#                                         for the tests
#   admin.ps1 quiet ROOT USER             holds off the updaters and maintenance that a clock set forward
#                                         makes overdue, and USER's OneDrive and notifications, for a
#                                         machine rolled back after the run
#   admin.ps1 settle [-Seconds N]         waits up to N seconds (180) until the CPUs have been under 20 %
#                                         busy for 15 s, naming the busiest processes every 15 s
#   admin.ps1 clock -Seconds N            sets the clock to N seconds after 1970 (UTC): a snapshot taken
#                                         with its memory comes back with the clock it had then
param([string]$Action, [string]$Root = 'C:\SmokeWin', [string]$User = '', [string]$Only = '', [long]$Seconds = 0)
$ErrorActionPreference = 'Stop'
$Task = 'SuperEditrSmoke'

# Task Scheduler once reported a just-started task missing even though the desktop came back.
# Retry only the status query. Never start the task again on account of a missing answer.
function Get-SmokeTaskState($name) {
  for ($attempt = 1; $attempt -le 4; $attempt++) {
    try { return (Get-ScheduledTask $name -ErrorAction Stop).State }
    catch {
      if ($_.CategoryInfo.Category -ne 'ObjectNotFound' -or $attempt -eq 4) { throw }
      Start-Sleep -Milliseconds 250
    }
  }
}

# Runs EXE for SECS seconds at most: its exit code and the lines it printed, or no code when it was
# still running then and was ended.
function Run-Limited($exe, $arguments, $secs) {
  $start = New-Object Diagnostics.ProcessStartInfo $exe, $arguments
  $start.UseShellExecute = $false
  $start.RedirectStandardOutput = $true
  $process = [Diagnostics.Process]::Start($start)
  $reading = $process.StandardOutput.ReadToEndAsync()
  if (-not $process.WaitForExit($secs * 1000)) {
    $process.Kill()
    return @{ Code = $null; Lines = @() }
  }
  $said = if ($reading.Wait(5000)) { $reading.Result } else { '' }
  @{ Code = $process.ExitCode; Lines = @($said -split '\r?\n') }
}
# What Defender's list of quarantined files (MpCmdRun -Restore -ListAll) says about FILE: the name it
# was quarantined under, and when. A "ThreatName = NAME" line comes before its files' lines.
function Find-Quarantined($lines, $file) {
  $name = ''
  foreach ($line in $lines) {
    if ($line -match '^\s*ThreatName\s*=\s*(.+?)\s*$') { $name = $Matches[1] }
    elseif ($line -match ('(^|[:\s])' + [regex]::Escape($file) + '(\s|$)')) { "Threat Name: $name; $($line.Trim())" }
  }
}

switch ($Action) {
  'smart-app-control-off' {
    # Only on a machine rolled back afterwards: there's no turning it back on without a reinstall.
    Set-ItemProperty 'HKLM:\SYSTEM\CurrentControlSet\Control\CI\Policy' -Name VerifiedAndReputablePolicyState -Value 0 -Type DWord
    CiTool.exe --refresh --json | Out-Null
    # A native program's failure doesn't stop the script by itself.
    if ($LASTEXITCODE) { throw "CiTool --refresh failed ($LASTEXITCODE)" }
    $state = (Get-MpComputerStatus).SmartAppControlState
    if ($state -ne 'Off') { throw "Smart App Control is $state, not Off" }
    "Smart App Control: $state, policy state $((Get-ItemProperty 'HKLM:\SYSTEM\CurrentControlSet\Control\CI\Policy').VerifiedAndReputablePolicyState)"
  }
  'helpers' {
    . "$Root\helpers.ps1"
    # Only the current sources' programs: a folder for an older source is never used again.
    Remove-Item -Recurse -Force $HelperStore -ErrorAction SilentlyContinue
    foreach ($source in $HelperKinds.Keys | Sort-Object) { Helper-Build $Root $source $HelperStore }
  }
  'boot-time' {
    # When Windows last started, to tell that a restart happened.
    (Get-CimInstance Win32_OperatingSystem).LastBootUpTime.ToString('o')
  }
  'scale-is' {
    # The display scale USER's sessions use, in percent.
    $sid = (New-Object System.Security.Principal.NTAccount($User)).Translate([System.Security.Principal.SecurityIdentifier]).Value
    [int][math]::Round((Get-ItemProperty "Registry::HKEY_USERS\$sid\Control Panel\Desktop").LogPixels * 100 / 96)
  }
  'quiet' {
    # A snapshot resumes with the clock it was taken with. Once the clock is set to the present,
    # everything scheduled since then is overdue and starts at once: a Windows Update scan, a
    # Defender signature install, Store app updates, the Edge and Chrome updaters, missed
    # maintenance. On a machine a day past its snapshot that kept the CPUs and disk busy for
    # minutes, and freshly opened apps took seconds to answer. Run before the clock step, and only
    # on a machine rolled back afterwards: nothing here is undone. Real-time protection stays on.
    $held = New-Object System.Collections.Generic.List[string]
    $missed = New-Object System.Collections.Generic.List[string]
    function Hold($what, [scriptblock]$do) {
      try { & $do; $held.Add($what) } catch { $missed.Add("$what ($($_.Exception.Message.Trim()))") }
    }
    # New-Item -Force would empty a key that exists, so it only makes a missing one.
    function Set-Policy($key, $name, $value) {
      if (-not (Test-Path $key)) { New-Item -Force $key | Out-Null }
      Set-ItemProperty $key $name $value -Type DWord
    }
    Hold 'automatic updates' { Set-Policy 'HKLM:\SOFTWARE\Policies\Microsoft\Windows\WindowsUpdate\AU' NoAutoUpdate 1 }
    Hold 'Store updates' { Set-Policy 'HKLM:\SOFTWARE\Policies\Microsoft\WindowsStore' AutoDownload 2 }
    Hold 'automatic maintenance' {
      Set-ItemProperty 'HKLM:\SOFTWARE\Microsoft\Windows NT\CurrentVersion\Schedule\Maintenance' MaintenanceDisabled 1 -Type DWord
    }
    Hold 'Defender scheduled scans and updates' {
      Set-MpPreference -ScanScheduleDay 8 -SignatureScheduleDay 8 -DisableCatchupQuickScan $true -DisableCatchupFullScan $true `
        -SignatureUpdateCatchupInterval 0 -SignatureUpdateInterval 0
    }
    # Windows protects its Update Orchestrator tasks; with their service stopped they do nothing.
    $tasks = @()
    Hold 'listing the updater tasks' {
      $script:tasks = @(Get-ScheduledTask | Where-Object {
          $_.State -ne 'Disabled' -and (
            ($_.TaskPath -eq '\Microsoft\Windows\WindowsUpdate\' -and $_.TaskName -in 'Scheduled Start', 'sih', 'sihboot', 'sihpostreboot') -or
            $_.TaskName -like '*WinGet*' -or $_.TaskName -like '*AppInstaller*' -or
            ($_.TaskPath -eq '\Microsoft\Windows\WaaSMedic\') -or
            ($_.TaskPath -eq '\Microsoft\Windows\Servicing\' -and $_.TaskName -eq 'StartComponentCleanup') -or
            $_.TaskPath -eq '\Microsoft\Windows\PushToInstall\' -or
            $_.TaskPath -in '\Microsoft\Windows\InstallService\', '\Microsoft\Windows\Windows Defender\' -or
            $_.TaskPath -like '\GoogleSystem\*' -or $_.TaskName -like 'MicrosoftEdgeUpdate*') })
    }
    foreach ($t in $tasks) { Hold "task $($t.TaskName)" { $t | Disable-ScheduledTask | Out-Null } }
    # TrustedInstaller runs TiWorker, which services Windows components; nothing the tests do needs
    # it. WaaSMedicSvc repairs Windows Update and starts its SIH client; Windows may refuse to change
    # it, which the output then says.
    $services = @('wuauserv', 'UsoSvc', 'BITS', 'InstallService', 'edgeupdate', 'edgeupdatem', 'WSearch', 'TrustedInstaller', 'WaaSMedicSvc') +
      @(Get-Service 'GoogleUpdater*' -ErrorAction SilentlyContinue | ForEach-Object Name)
    foreach ($s in $services) {
      if (-not (Get-Service $s -ErrorAction SilentlyContinue)) { continue }
      # -NoWait: a service slow to stop doesn't hold up the run; disabled, it can't start again.
      Hold "service $s" { Set-Service $s -StartupType Disabled; Stop-Service $s -Force -NoWait }
    }
    # The desktop user's own background work. OneDrive updates itself and, once it has, can show a
    # notification that stays until it's answered; a notification on screen as a window closes can
    # take the foreground from the app the tests drive. So OneDrive is stopped and its tasks
    # turned off, and so are the desktop user's notifications (Settings' Notifications switch and
    # the policy that turns toasts off), which apply once the notification service starts again.
    if ($User) {
      $sid = (New-Object System.Security.Principal.NTAccount($User)).Translate([System.Security.Principal.SecurityIdentifier]).Value
      Hold "$User's notifications" {
        Set-Policy "Registry::HKEY_USERS\$sid\Software\Microsoft\Windows\CurrentVersion\PushNotifications" ToastEnabled 0
        Set-Policy "Registry::HKEY_USERS\$sid\Software\Policies\Microsoft\Windows\CurrentVersion\PushNotifications" NoToastApplicationNotification 1
        Get-Service 'WpnUserService_*' | Restart-Service -Force
      }
      Hold "$User's OneDrive tasks" {
        Get-ScheduledTask -TaskPath '\' | Where-Object { $_.TaskName -like 'OneDrive *' -and $_.State -ne 'Disabled' } |
          Disable-ScheduledTask | Out-Null
      }
    }
    # Processes that are already running: OneDrive, its setup and updater, the Windows Package
    # Manager's server (winget, which App Installer starts with no scheduled task of its own) and the
    # Windows Update health and servicing workers.
    Hold 'OneDrive, winget and update workers' {
      Get-Process OneDrive, OneDriveSetup, OneDriveStandaloneUpdater, FileCoAuth, WindowsPackageManagerServer, winget, sihclient, MoUsoCoreWorker, TiWorker -ErrorAction SilentlyContinue |
        Stop-Process -Force -ErrorAction SilentlyContinue
    }
    # The network stays open: with outbound traffic blocked, Defender's cloud lookup of the
    # installer and SuperEditr's first start waited out connection timeouts (40 s against 4 s).
    $line = "held off $($held.Count) updaters and maintenance jobs"
    if ($missed.Count) { $line += "; couldn't hold: $($missed -join '; ')" }
    $line
  }
  'settle' {
    # Waits until the machine has settled: the CPUs under 20 % busy for 15 s in a row, up to
    # -Seconds (default 180), then says how long that took. Every 15 s it names the busiest
    # processes, so a run that starts on a busy machine says what kept it busy. Never fails: past
    # the bound the run goes on, and says so.
    $limit = if ($Seconds -gt 0) { $Seconds } else { 180 }
    $under = 20; $needed = 15
    $cores = [Environment]::ProcessorCount
    # One sample a second of the whole machine, and every fifth second of every process as well, so
    # a process that lived only a few seconds is likely counted too; sampling every process costs
    # CPU of its own. A process's share is of all the CPUs, like the total's.
    $total = '\Processor(_Total)\% Processor Time'
    $counters = $total, '\Process(*)\% Processor Time', '\Process(*)\ID Process'
    $looks = 0
    $services = @{}
    foreach ($s in Get-CimInstance Win32_Service -Filter 'ProcessId > 0') { $services[[int]$s.ProcessId] += @($s.Name) }
    $sw = [Diagnostics.Stopwatch]::StartNew()
    $calm = 0; $loads = @(); $used = @{}; $from = 0.0; $load = 0
    $settled = $false
    function Busiest {
      $top = @($used.GetEnumerator() | Sort-Object Value -Descending | Select-Object -First 6 |
          ForEach-Object { $share = [int]($_.Value / [Math]::Max(1, $looks) / $cores); if ($share -ge 2) { "$($_.Key) $share%" } })
      if ($top.Count) { $top -join ', ' } else { 'nothing over 2%' }
    }
    while ($sw.Elapsed.TotalSeconds -lt $limit) {
      $every = ($loads.Count % 5) -eq 0
      $set = (Get-Counter $(if ($every) { $counters } else { $total }) -SampleInterval 1 -MaxSamples 1 -ErrorAction SilentlyContinue).CounterSamples
      if ($every) { $looks++ }
      $ids = @{}; $times = @{}
      foreach ($c in $set) {
        if ($c.Path -like '*\processor(_total)\*') { $load = [int]$c.CookedValue }
        elseif ($c.InstanceName -in '_total', 'idle') { }
        elseif ($c.Path -like '*\id process') { $ids[$c.InstanceName] = [int]$c.CookedValue }
        else { $times[$c.InstanceName] = $c.CookedValue }
      }
      foreach ($i in $times.Keys) {
        if ($times[$i] -le 0) { continue }
        $name = $i -replace '#\d+$', ''
        $id = $ids[$i]
        # A shared service host is named by its services.
        if ($name -eq 'svchost' -and $id -and $services.ContainsKey($id)) { $name = "svchost($(($services[$id] | Select-Object -First 2) -join ','))" }
        $used[$name] += $times[$i]
      }
      $loads += $load
      if ($load -lt $under) { $calm++ } else { $calm = 0 }
      if ($calm -ge $needed) { $settled = $true; break }
      $at = $sw.Elapsed.TotalSeconds
      if ($at - $from -ge 15) {
        "  at $([int]$at) s: CPU $([int](($loads | Measure-Object -Average).Average))% over the last $([int]($at - $from)) s; busiest: $(Busiest)"
        $from = $at; $loads = @(); $used = @{}; $looks = 0
      }
    }
    $secs = [int]$sw.Elapsed.TotalSeconds
    if ($settled) { "settled after $secs s: CPU under $under% for $needed s in a row" }
    else { "not settled after $secs s (CPU $load% at the end); going on. Busiest lately: $(Busiest)" }
  }
  'clock' {
    Set-Date ([DateTimeOffset]::FromUnixTimeSeconds($Seconds).LocalDateTime) | Out-Null
    "clock set to $(Get-Date -Format 'yyyy-MM-dd HH:mm:ss')"
  }
  'detections' {
    # Read from Defender's event log and its history, which keep each detection's name even once the
    # file is gone. Only these fields are printed. Defender can refuse a file and record nothing for
    # minutes, so the files still there are scanned too, which names what it refuses.
    $status = Get-MpComputerStatus
    "Defender: real-time protection $(if ($status.RealTimeProtectionEnabled) { 'on' } else { 'off' }), definitions $($status.AntivirusSignatureVersion), engine $($status.AMEngineVersion)"
    # 1006 a scan found, 1007 acted, 1008 couldn't act, 1015 suspicious behavior, 1116 found,
    # 1117 acted, 1118 and 1119 couldn't act, 1121 an attack surface reduction rule blocked, 1160 a
    # potentially unwanted app.
    $wanted = @{ LogName = 'Microsoft-Windows-Windows Defender/Operational'; Id = 1006, 1007, 1008, 1015, 1116, 1117, 1118, 1119, 1121, 1160; StartTime = (Get-Item $Root).CreationTime }
    try { $events = @(Get-WinEvent -FilterHashtable $wanted -ErrorAction Stop) }
    catch {
      if ($_.FullyQualifiedErrorId -notlike 'NoMatchingEventsFound*') { throw }
      $events = @()
    }
    $history = @(Get-MpThreatDetection | Where-Object { $_.InitialDetectionTime -ge $wanted.StartTime })
    if (-not $events.Count -and -not $history.Count) { 'no detections recorded' }
    foreach ($e in $events | Sort-Object TimeCreated) {
      $fields = foreach ($d in ([xml]$e.ToXml()).Event.EventData.Data) {
        if ($d.Name -in 'Threat Name', 'Severity Name', 'Category Name', 'Path', 'Source Name', 'Process Name', 'Action Name', 'Error Description', 'ID') { "$($d.Name): $($d.'#text')" }
      }
      "$($e.TimeCreated.ToString('yyyy-MM-dd HH:mm:ss')) event $($e.Id); $($fields -join '; ')"
    }
    foreach ($d in $history) {
      $name = (Get-MpThreat -ThreatID $d.ThreatID -ErrorAction SilentlyContinue).ThreatName
      "$($d.InitialDetectionTime.ToString('yyyy-MM-dd HH:mm:ss')) history; Threat Name: $name; ID: $($d.ThreatID); Path: $($d.Resources -join ', ')"
    }
    # Each step here has its own limit, well inside the controller's for all of them.
    $tool = "$env:ProgramFiles\Windows Defender\MpCmdRun.exe"
    $sid = (New-Object System.Security.Principal.NTAccount($User)).Translate([System.Security.Principal.SecurityIdentifier]).Value
    $profilePath = (Get-ItemProperty "HKLM:\SOFTWARE\Microsoft\Windows NT\CurrentVersion\ProfileList\$sid").ProfileImagePath
    foreach ($file in "$Root\setup.exe", "$profilePath\AppData\Local\SuperEditr\supereditr.exe") {
      if (-not (Test-Path $file)) {
        # Defender may have quarantined it and not recorded that yet.
        $list = Run-Limited $tool '-Restore -ListAll' 30
        $found = @(Find-Quarantined $list.Lines $file)
        if ($found.Count) { $found | ForEach-Object { "quarantined: $_" } }
        elseif ($list.Code -eq 0) { "scan: $file isn't there, nor in quarantine" }
        else { "scan: $file isn't there, and the quarantine couldn't be read ($(if ($null -eq $list.Code) { 'no answer in 30 s' } else { "exit $($list.Code)" }))" }
        continue
      }
      $scan = Run-Limited $tool "-Scan -ScanType 3 -File `"$file`" -DisableRemediation" 90
      $threats = @($scan.Lines | Where-Object { $_ -match '^\s*Threat\s*:' } | ForEach-Object { ($_ -split ':', 2)[1].Trim() })
      "scan: $file $(if ($null -eq $scan.Code) { "wasn't scanned: no result in 90 s" } elseif ($scan.Code -eq 0) { 'is clean' } elseif ($threats.Count) { "is flagged as $($threats -join ', ')" } else { "wasn't scanned (exit $($scan.Code))" })"
    }
  }
  'session' {
    $who = (Get-CimInstance Win32_ComputerSystem).UserName
    if ($who -and $who -like "*\$User") { 'yes' } else { "no ($who)" }
  }
  'start' {
    New-Item -ItemType Directory -Force "$Root\out" | Out-Null
    icacls $Root /grant '*S-1-5-32-545:(OI)(CI)M' | Out-Null   # Users: the driver writes results there
    Remove-Item "$Root\out\done.txt" -ErrorAction SilentlyContinue
    # conhost --headless keeps the task's console out of sight; otherwise Windows Terminal hosts it
    # in a window that takes the foreground.
    $argv = "--headless powershell.exe -NoProfile -ExecutionPolicy Bypass -File $Root\driver.ps1 -Root $Root"
    if ($Only) { $argv += " -Only $Only" }
    $a = New-ScheduledTaskAction -Execute 'conhost.exe' -Argument $argv
    $p = New-ScheduledTaskPrincipal -UserId "$env:COMPUTERNAME\$User" -LogonType Interactive -RunLevel Limited
    $s = New-ScheduledTaskSettingsSet -ExecutionTimeLimit (New-TimeSpan -Minutes 45) -AllowStartIfOnBatteries
    Register-ScheduledTask -TaskName $Task -Action $a -Principal $p -Settings $s -Force | Out-Null
    Start-ScheduledTask $Task
    'started'
  }
  'state' {
    if (Test-Path "$Root\out\done.txt") { 'done'; break }
    if ((Test-Path "$Root\out\ask.txt") -and -not (Test-Path "$Root\out\answer.txt")) { "asking $((Get-Content "$Root\out\ask.txt" -Raw).Trim())"; break }
    $t = Get-ScheduledTask $Task -ErrorAction SilentlyContinue
    if (-not $t) { 'stopped (no task)'; break }
    # Not running: the driver may have written done.txt and ended since the first look.
    if ($t.State -eq 'Running') { 'running' }
    elseif (Test-Path "$Root\out\done.txt") { 'done' }
    else { "stopped ($((Get-ScheduledTaskInfo $Task).LastTaskResult))" }
  }
  'stop' {
    Stop-ScheduledTask $Task -ErrorAction SilentlyContinue
    Unregister-ScheduledTask $Task -Confirm:$false -ErrorAction SilentlyContinue
    'stopped'
  }
  'unlock' {
    # tscon run as SYSTEM connects a disconnected session to the console without its password.
    # The session takes a moment to become disconnected, and tscon fails until it has, so tscon
    # is tried up to three times until the session is active.
    function Session-State { (query session $User | Select-Object -Skip 1) -split '\s+' | Where-Object { $_ -in 'Active', 'Disc' } | Select-Object -First 1 }
    function As-System($exe, $arguments) {
      $a = New-ScheduledTaskAction -Execute $exe -Argument $arguments
      $p = New-ScheduledTaskPrincipal -UserId 'SYSTEM' -LogonType ServiceAccount -RunLevel Highest
      Register-ScheduledTask -TaskName "$Task-Unlock" -Action $a -Principal $p -Force | Out-Null
      Start-ScheduledTask "$Task-Unlock"
      for ($i = 0; $i -lt 120 -and (Get-SmokeTaskState "$Task-Unlock") -eq 'Running'; $i++) { Start-Sleep -Milliseconds 250 }
      Start-Sleep 1
      $result = (Get-ScheduledTaskInfo "$Task-Unlock").LastTaskResult
      Unregister-ScheduledTask "$Task-Unlock" -Confirm:$false
      $result
    }
    $id = ((query session $User | Select-Object -Skip 1) -split '\s+' | Where-Object { $_ -match '^\d+$' } | Select-Object -First 1)
    $notes = @()
    $result = As-System 'tsdiscon.exe' "$id"
    if ($result -ne 0) { $notes += "tsdiscon.exe failed ($result)" }
    for ($i = 0; $i -lt 40 -and (Session-State) -ne 'Disc'; $i++) { Start-Sleep -Milliseconds 500 }
    for ($try = 1; $try -le 3; $try++) {
      $result = As-System 'tscon.exe' "$id /dest:console"
      for ($i = 0; $i -lt 40 -and (Session-State) -ne 'Active'; $i++) { Start-Sleep -Milliseconds 500 }
      if ((Session-State) -eq 'Active') { break }
      $notes += "tscon.exe failed ($result)"
      Start-Sleep 2
    }
    $state = Session-State
    "$(($notes + "session $id $state") -join '; ')"
  }
  'scale' {
    # A custom scale for every display, which Windows applies at the next sign-in.
    $percent = [int]$Only
    $sid = (New-Object System.Security.Principal.NTAccount($User)).Translate([System.Security.Principal.SecurityIdentifier]).Value
    $desktop = "Registry::HKEY_USERS\$sid\Control Panel\Desktop"
    Set-ItemProperty $desktop -Name LogPixels -Value ([int](96 * $percent / 100)) -Type DWord
    Set-ItemProperty $desktop -Name Win8DpiScaling -Value 1 -Type DWord
    "scale $percent% for $User; restarting"
    Restart-Computer -Force
  }
  default { throw "unknown action '$Action'" }
}
