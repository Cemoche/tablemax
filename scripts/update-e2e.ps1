#Requires -Version 7.0
# End-to-end update test on Windows (.github/workflows/update-e2e.yml, job windows): an old
# debug build of TableMax, installed by its NSIS installer, finds, downloads, verifies and
# installs a new one from a local signed feed, then runs as the new version. The app side is
# the debug-only hook src-tauri/src/updates/e2e.rs (TABLEMAX_UPDATE_E2E=1: `started <version>`
# and every outcome in %APPDATA%\io.github.cemoche.tablemax\update-e2e.log). Linux and macOS:
# scripts/update-e2e.sh.
# Usage:
#   pwsh scripts/update-e2e.ps1 -Installer <TableMax_<old>_x64-setup.exe> -Feed <feed-dir>
#       -Expected <version> -TimeoutSeconds <n>
# Installs the old version silently for the current user (/S), serves <feed-dir> (made by
# `update-e2e.sh feed`) on http://127.0.0.1:8765, starts the installed executable with
# TABLEMAX_UPDATE_E2E=1 and waits, at most <n> seconds, for the update: the app runs the
# installer in passive mode (/P /UPDATE /R) and exits; the uninstall entry's DisplayVersion
# must become <Expected>. Then `started <Expected>` in the log, from the app the installer
# relaunched (/R); if that app did not get the variable, or the installer did not relaunch it,
# the script stops it and starts the installed executable itself, and says which. Then the
# new version's `up to date`. Prints the log and the app's output, and uninstalls silently
# at the end, also after a failure. One line
# per check, "ok   ...", "info ..." or "FAIL ...", then exit code 0 when every check passed,
# 1 otherwise, 2 for wrong arguments. Windows only.
# Nothing here waits without a bound (issue #876: a hung run kept the job alive for 45 minutes):
# the whole script has one deadline (TimeoutSeconds + 420 s, at most 780 s: under the workflow
# step's own 15 minutes), each wait has its own timeout inside it, every stage prints a
# timestamped line, and on a bound hit the script lists what is running, kills the TableMax and
# installer process trees and exits 1. The cleanup in `finally` has its own short bound.
# A transcript of the whole run goes to -TranscriptPath (the workflow uploads it on failure).
[CmdletBinding()]
param(
  [Parameter(Mandatory)] [string] $Installer,
  [Parameter(Mandatory)] [string] $Feed,
  [Parameter(Mandatory)] [string] $Expected,
  [Parameter(Mandatory)] [ValidateRange(10, 3600)] [int] $TimeoutSeconds,
  [string] $TranscriptPath
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'

$ProductName = 'TableMax'                   # productName in src-tauri/tauri.conf.json
$Identifier = 'io.github.cemoche.tablemax'  # identifier: names the data directory
$Var = 'TABLEMAX_UPDATE_E2E'                # src-tauri/src/updates/e2e.rs, VAR
$Port = 8765                                # the feed URL of update-e2e.sh (overlay)
$UninstallKey = "HKCU:\Software\Microsoft\Windows\CurrentVersion\Uninstall\$ProductName"
$InstallTimeout = 300
$UninstallTimeout = 60
$RelaunchTimeout = 60    # the installer's relaunch, after the new DisplayVersion

$ScriptStart = [DateTime]::UtcNow
$CleanupBudget = 90      # seconds, on top of the deadline, for the `finally` block
$ScriptDeadline = $ScriptStart.AddSeconds([Math]::Min($TimeoutSeconds + 420, 780))

function Stamp { '[' + [DateTime]::UtcNow.ToString('HH:mm:ss') + ' +' + [int]([DateTime]::UtcNow - $ScriptStart).TotalSeconds + 's]' }
function Ok([string] $Message) { Write-Output "ok   $(Stamp) $Message" }
function Info([string] $Message) { Write-Output "info $(Stamp) $Message" }
function Stage([string] $Message) { Write-Output "---- $(Stamp) $Message" }

# Seconds left before the script's deadline (at least 1).
function Get-Remaining { [Math]::Max(1, [int][Math]::Floor(($ScriptDeadline - [DateTime]::UtcNow).TotalSeconds)) }
function Test-Overdue { [DateTime]::UtcNow -ge $ScriptDeadline }

# Arguments first, on every system (scripts/test-release-scripts.sh runs these on Linux).
if ($Expected -notmatch '^[0-9]+\.[0-9]+\.[0-9]+(-[0-9A-Za-z.-]+)?$') {
  Write-Output "FAIL '$Expected' is not a version"
  exit 2
}
if (-not (Test-Path -LiteralPath $Installer -PathType Leaf)) { Write-Output "FAIL no such installer: $Installer"; exit 2 }
if (-not (Test-Path -LiteralPath (Join-Path $Feed 'latest.json') -PathType Leaf)) {
  Write-Output "FAIL $Feed has no latest.json (update-e2e.sh feed first)"
  exit 2
}
if (-not $IsWindows) { Write-Output 'FAIL this test runs on Windows only'; exit 1 }

function Get-RegValue($Item, [string] $Name) {
  $prop = $Item.PSObject.Properties[$Name]
  if ($prop) { [string] $prop.Value } else { $null }
}

function Get-DisplayVersion {
  if (-not (Test-Path -LiteralPath $UninstallKey)) { return $null }
  Get-RegValue (Get-ItemProperty -LiteralPath $UninstallKey) 'DisplayVersion'
}

# Starts a program and waits for it alone, up to $TimeoutSeconds; returns its exit code.
# The wait is also capped by the script's deadline; on a hit the program's tree is killed.
function Invoke-Program([string] $Path, [string[]] $Arguments, [int] $TimeoutSeconds, [switch] $Cleanup) {
  if (-not $Cleanup) { $TimeoutSeconds = [Math]::Min($TimeoutSeconds, (Get-Remaining)) }
  $p = Start-Process -FilePath $Path -ArgumentList $Arguments -PassThru
  $null = $p.Handle # keeps the handle open, or ExitCode stays empty
  if (-not $p.WaitForExit($TimeoutSeconds * 1000)) {
    try { $p.Kill($true) } catch { }
    throw "$(Split-Path -Leaf $Path) $($Arguments -join ' ') still running after ${TimeoutSeconds}s"
  }
  return $p.ExitCode   # no argument-less WaitForExit(): it would wait for the children's output too
}

# The processes that can keep the step alive: TableMax itself, its installer and uninstaller.
function Get-Leftovers {
  @(Get-Process -ErrorAction SilentlyContinue | Where-Object {
      $_.Id -ne $PID -and $_.ProcessName -match 'TableMax|tablemax|setup|uninstall'
    })
}

function Show-Running([string] $Why) {
  Info "${Why}: processes still running"
  foreach ($p in Get-Leftovers) {
    $path = try { $p.Path } catch { '?' }
    $start = try { $p.StartTime.ToString('HH:mm:ss') } catch { '?' }
    Write-Output "     pid $($p.Id) $($p.ProcessName) started $start path $path"
  }
}

# Kills the whole tree of every leftover, each kill bounded to a few seconds.
function Stop-Leftovers {
  foreach ($p in Get-Leftovers) {
    try { $p.Kill($true); $null = $p.WaitForExit(5000) } catch { Info "could not stop pid $($p.Id): $($_.Exception.Message)" }
  }
}

# The lines of a file another process may be writing, or none.
function Read-Lines([string] $Path) {
  if (-not (Test-Path -LiteralPath $Path -PathType Leaf)) { return @() }
  try {
    $stream = [IO.File]::Open($Path, [IO.FileMode]::Open, [IO.FileAccess]::Read, [IO.FileShare]::ReadWrite -bor [IO.FileShare]::Delete)
    try {
      $reader = [IO.StreamReader]::new($stream)
      return @($reader.ReadToEnd() -split "`r?`n" | Where-Object { $_ -ne '' })
    } finally { $stream.Dispose() }
  } catch { return @() }
}

function Test-Line([string] $Pattern) { [bool] (@(Read-Lines $script:Log) | Where-Object { $_ -match $Pattern }) }

# The running processes of the installed executable.
function Get-AppProcesses {
  @(Get-Process -ErrorAction SilentlyContinue | Where-Object {
      try { $_.Path -and [string]::Equals($_.Path, $script:Exe, [StringComparison]::OrdinalIgnoreCase) } catch { $false }
    })
}

function Stop-App {
  foreach ($p in Get-AppProcesses) {
    try { $p.Kill($true) } catch { Info "could not stop pid $($p.Id): $($_.Exception.Message)" }
  }
}

function Start-App([int] $Attempt) {
  $env:TABLEMAX_UPDATE_E2E = '1'
  try {
    $null = Start-Process -FilePath $script:Exe -PassThru `
      -RedirectStandardOutput (Join-Path $script:Work "app-$Attempt.out") -RedirectStandardError (Join-Path $script:Work "app-$Attempt.err")
  } finally { Remove-Item Env:\TABLEMAX_UPDATE_E2E -ErrorAction SilentlyContinue }
}

function Show-Report {
  Write-Output '--- update-e2e.log'
  $lines = @(Read-Lines $script:Log)
  if ($lines.Count -gt 0) { $lines } else { Write-Output '(none)' }
  foreach ($f in @(Get-ChildItem -LiteralPath $script:Work -File -ErrorAction SilentlyContinue | Sort-Object Name)) {
    Write-Output "--- $($f.Name) (last 40 lines)"
    @(Read-Lines $f.FullName) | Select-Object -Last 40
  }
}

$status = 0
$transcribing = $false
if ($TranscriptPath) {
  try { $null = Start-Transcript -LiteralPath $TranscriptPath -Force; $transcribing = $true } catch { Info "no transcript: $($_.Exception.Message)" }
}
$installed = $false
$feedServer = $null
$script:Exe = $null
$script:Work = Join-Path ([IO.Path]::GetTempPath()) "tablemax-update-e2e-$PID"
$script:Log = Join-Path (Join-Path $env:APPDATA $Identifier) 'update-e2e.log'
try {
  $Installer = (Resolve-Path -LiteralPath $Installer).Path
  $Feed = (Resolve-Path -LiteralPath $Feed).Path
  if (Test-Path -LiteralPath $UninstallKey) { throw "$ProductName is already installed for this user ($UninstallKey): uninstall it first" }
  New-Item -ItemType Directory -Force -Path $script:Work | Out-Null
  New-Item -ItemType Directory -Force -Path (Split-Path -Parent $script:Log) | Out-Null
  Remove-Item -LiteralPath $script:Log -Force -ErrorAction SilentlyContinue

  Stage "start: deadline in $([int]($ScriptDeadline - $ScriptStart).TotalSeconds)s"
  # The feed, on loopback only.
  $python = (Get-Command python -ErrorAction SilentlyContinue)
  if (-not $python) { throw 'python is needed to serve the feed' }
  $feedServer = Start-Process -FilePath $python.Source -PassThru `
    -ArgumentList @('-m', 'http.server', "$Port", '--bind', '127.0.0.1', '--directory', "`"$Feed`"") `
    -RedirectStandardOutput (Join-Path $script:Work 'feed.out') -RedirectStandardError (Join-Path $script:Work 'feed.err')
  $deadline = [DateTime]::UtcNow.AddSeconds(15)
  $up = $false
  while (-not $up -and [DateTime]::UtcNow -lt $deadline) {
    $client = [Net.Sockets.TcpClient]::new()
    try { $client.Connect('127.0.0.1', $Port); $up = $true } catch { Start-Sleep -Milliseconds 200 } finally { $client.Dispose() }
  }
  if (-not $up) { throw "the feed server did not start on 127.0.0.1:$Port" }
  Ok "feed served on http://127.0.0.1:$Port from $Feed"

  # The old version.
  Stage "installing the old version silently (bound ${InstallTimeout}s)"
  $installed = $true
  $code = Invoke-Program $Installer @('/S') $InstallTimeout
  if ($code -ne 0) { throw "$(Split-Path -Leaf $Installer) /S exited with $code" }
  $old = Get-DisplayVersion
  if (-not $old) { throw "no uninstall entry $UninstallKey after the installation" }
  if ($old -eq $Expected) { throw "the old installer is already $Expected" }
  $location = (Get-RegValue (Get-ItemProperty -LiteralPath $UninstallKey) 'InstallLocation').Trim('"').TrimEnd('\')
  $exes = @(Get-ChildItem -LiteralPath $location -Filter '*.exe' -File | Where-Object Name -ne 'uninstall.exe')
  if ($exes.Count -ne 1) { throw "expected one executable besides uninstall.exe in $location, found $($exes.Count)" }
  $script:Exe = $exes[0].FullName
  Ok "$old installed silently (/S) in $location"

  # The update: the app runs the installer and exits; the installer replaces the install.
  Stage "starting the old app; waiting for DisplayVersion $Expected (bound ${TimeoutSeconds}s)"
  Start-App 1
  $deadline = [DateTime]::UtcNow.AddSeconds($TimeoutSeconds)
  if ($deadline -gt $ScriptDeadline) { $deadline = $ScriptDeadline }
  while ((Get-DisplayVersion) -ne $Expected) {
    if (Test-Line '^error: ') { throw "the old version logged an error" }
    if ([DateTime]::UtcNow -ge $deadline) {
      if (-not (Test-Line "^started $([regex]::Escape($old))$")) { throw "the old version never logged 'started $old' (hook not run?)" }
      throw "DisplayVersion still '$(Get-DisplayVersion)', not $Expected, ${TimeoutSeconds}s after the launch"
    }
    Start-Sleep -Milliseconds 500
  }
  Ok "the old version installed ${Expected}: DisplayVersion $Expected"

  Stage "waiting for the new version's start (relaunch bound ${RelaunchTimeout}s)"
  # The new version's own start: relaunched by the installer (/R), with the variable or not.
  $started = "^started $([regex]::Escape($Expected))$"
  $relaunch = [DateTime]::UtcNow.AddSeconds($RelaunchTimeout)
  if ($relaunch -gt $deadline) { $relaunch = $deadline }
  while (-not (Test-Line $started) -and [DateTime]::UtcNow -lt $relaunch) { Start-Sleep -Milliseconds 500 }
  if (Test-Line $started) {
    Ok "the installer relaunched the app as $Expected"
  } else {
    $running = @(Get-AppProcesses)
    if ($running.Count -gt 0) {
      Info "the installer relaunched the app (pid $(($running | ForEach-Object Id) -join ', ')) without $Var in its environment: stopped, started by this script"
    } else {
      Info "the installer did not relaunch the app within ${RelaunchTimeout}s: started by this script"
    }
    Stop-App
    Start-Sleep -Seconds 2
    Start-App 2
    while (-not (Test-Line $started)) {
      if ([DateTime]::UtcNow -ge $deadline) { throw "the installed app did not log 'started $Expected' within ${TimeoutSeconds}s" }
      Start-Sleep -Milliseconds 500
    }
    Ok "the installed app starts as $Expected"
  }
  Stage "waiting for the new version's update check"
  while (-not (Test-Line '^up to date$')) {
    if (Test-Line '^error: ') { throw "the new version logged an error" }
    if ([DateTime]::UtcNow -ge $deadline) { throw "the new version did not finish its check within ${TimeoutSeconds}s" }
    Start-Sleep -Milliseconds 500
  }
  Ok "the new version $Expected finds no newer version"
  $shown = Get-DisplayVersion
  if ($shown -ne $Expected) { throw "DisplayVersion is '$shown' at the end, not $Expected" }
  Ok "installed version (DisplayVersion) is $Expected"
} catch {
  Write-Output "FAIL $(Stamp) $($_.Exception.Message)"
  Show-Running 'on failure'
  $status = 1
} finally {
  Stage "cleanup (bound ${CleanupBudget}s)"
  try { Stop-Leftovers } catch { Info "cleanup: $($_.Exception.Message)" }
  Show-Report
  if ($installed -and (Test-Path -LiteralPath $UninstallKey)) {
    try {
      $uninstaller = (Get-RegValue (Get-ItemProperty -LiteralPath $UninstallKey) 'UninstallString')
      if ($uninstaller) { $uninstaller = $uninstaller.Trim('"') }
      $null = Invoke-Program $uninstaller @('/S') $UninstallTimeout -Cleanup
      $deadline = [DateTime]::UtcNow.AddSeconds($UninstallTimeout)
      while ((Test-Path -LiteralPath $UninstallKey) -and [DateTime]::UtcNow -lt $deadline) { Start-Sleep -Milliseconds 250 }
      if (Test-Path -LiteralPath $UninstallKey) { Info "cleanup: $UninstallKey still there ${UninstallTimeout}s after the silent uninstall" }
      else { Info 'uninstalled silently' }
    } catch { Info "cleanup: the silent uninstall failed: $($_.Exception.Message)" }
  }
  if ($feedServer -and -not $feedServer.HasExited) { try { $feedServer.Kill($true) } catch { } }
  try { Stop-Leftovers } catch { }
  Stage "done, status $status"
  if ($transcribing) { try { $null = Stop-Transcript } catch { } }
}
exit $status
