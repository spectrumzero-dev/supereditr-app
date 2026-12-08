# The test machine's lock, which keeps two smoke runs from using one test machine at once. Keep this
# file ASCII (see driver.ps1). tests/ui/windows/lock.sh sends it over SSH, with a first line that
# sets its inputs:
#
#   $Action  take     takes the lock: "taken", "took-over HOLDER SINCE SEEN" (the holder's lock was
#                     older than $Stale), "held HOLDER SINCE SEEN" or "error REASON" (it couldn't
#                     create the file)
#            refresh  marks the lock held now: "refreshed", "lost HOLDER SINCE SEEN" or "missing"
#            release  removes the lock if it is ours: "released", "not-mine HOLDER SINCE SEEN" or
#                     "missing"
#   $Path    the lock file
#   $Token   this run's random token
#   $Holder  who this run is, for the others' messages
#   $Now     the controller's clock, in seconds since 1970: the test machine's own clock is the
#            snapshot's until a run sets it
#   $Stale   seconds after the holder last marked the lock held when another run may take it over
#
# Fields are separated by tabs. "retry" means another run had the file open, or it vanished, just
# then. Every step that reads and changes the lock holds the file open with no sharing, so no other
# run can read or change it in between: creating it (CreateNew) and taking over a stale one are
# atomic.
$ErrorActionPreference = 'Stop'
function Say { [Console]::Out.WriteLine(([string[]]$args -join "`t")) }
function Open-Lock([IO.FileShare]$Share) {
  for ($i = 0; $i -lt 20; $i++) {
    if (-not (Test-Path -LiteralPath $Path)) { return 'missing' }
    try { return New-Object IO.FileStream($Path, [IO.FileMode]::Open, [IO.FileAccess]::ReadWrite, $Share) } catch { Start-Sleep -Milliseconds 100 }
  }
  return $null
}
# The holder's fields (token, since, seen, holder), or $null when the file holds none: its writer
# stopped between creating it and writing it, since a writer holds it open until it has written.
function Read-Lock($Stream) {
  $reader = New-Object IO.StreamReader($Stream, [Text.Encoding]::UTF8, $false, 4096, $true)
  $fields = $reader.ReadToEnd().Split("`t")
  $Stream.Position = 0
  if ($fields.Count -eq 4 -and $fields[1] -match '^\d+$' -and $fields[2] -match '^\d+$') { return $fields }
  return $null
}
function Write-Lock($Stream, [long]$Since) {
  $bytes = [Text.Encoding]::UTF8.GetBytes("$Token`t$Since`t$Now`t$Holder")
  $Stream.SetLength(0)
  $Stream.Write($bytes, 0, $bytes.Length)
  $Stream.Flush($true)
}

if ($Action -eq 'take') {
  # CreateNew fails when the file exists, the usual reason, but also when it can't create it at all
  # (no such folder, no permission). Only those fail again and again while the file stays absent:
  # "error" and the reason, so the run stops at once instead of waiting on a lock nobody holds.
  $stream = $null
  $why = ''
  for ($i = 0; $i -lt 20; $i++) {
    try { $stream = New-Object IO.FileStream($Path, [IO.FileMode]::CreateNew, [IO.FileAccess]::ReadWrite, [IO.FileShare]::None) } catch { $why = $_.Exception.Message -replace '\s+', ' ' }
    if ($stream -or (Test-Path -LiteralPath $Path)) { break }
    Start-Sleep -Milliseconds 100
  }
  if ($stream) {
    try { Write-Lock $stream $Now } finally { $stream.Close() }
    Say 'taken'
    exit 0
  }
  if (-not (Test-Path -LiteralPath $Path)) { Say 'error' $why; exit 0 }
  $stream = Open-Lock ([IO.FileShare]::None)
  if ($stream -isnot [IO.FileStream]) { Say 'retry'; exit 0 }
  try {
    $held = Read-Lock $stream
    if ($held -and $held[0] -eq $Token) {
      Write-Lock $stream $held[1]
      Say 'taken'
    } elseif ($held -and $Now - [long]$held[2] -le $Stale) {
      Say 'held' $held[3] $held[1] $held[2]
    } else {
      Write-Lock $stream $Now
      if ($held) { Say 'took-over' $held[3] $held[1] $held[2] } else { Say 'took-over' 'a run that stopped before writing its name' 0 0 }
    }
  } finally { $stream.Close() }
  exit 0
}

if ($Action -eq 'refresh' -or $Action -eq 'release') {
  # Release shares the file for deletion only, so it can delete the file while it holds it open: the
  # lock is gone the moment the file closes, with no moment when another run could change it.
  $share = if ($Action -eq 'release') { [IO.FileShare]::Delete } else { [IO.FileShare]::None }
  $stream = Open-Lock $share
  if ($stream -is [string]) { Say 'missing'; exit 0 }
  if ($stream -isnot [IO.FileStream]) { Say 'retry'; exit 0 }
  try {
    $held = Read-Lock $stream
    if ($held -and $held[0] -eq $Token) {
      if ($Action -eq 'release') { [IO.File]::Delete($Path); Say 'released' } else { Write-Lock $stream $held[1]; Say 'refreshed' }
    } elseif ($held) {
      Say $(if ($Action -eq 'release') { 'not-mine' } else { 'lost' }) $held[3] $held[1] $held[2]
    } else {
      Say $(if ($Action -eq 'release') { 'not-mine' } else { 'lost' }) 'nobody' 0 0
    }
  } finally { $stream.Close() }
  exit 0
}
Say "unknown action $Action"
exit 1
