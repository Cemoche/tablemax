#Requires -Version 7.0
# Smoke test for the Windows installer (used by .github/workflows/release.yml).
# Usage:
#   pwsh scripts/release-smoke-windows.ps1 -Installer <TableMax_<v>_x64-setup.exe> -Version <v>
#       [-Seconds 20] [-Screenshot <file.png>]
# Installs it silently for the current user; checks its uninstall entry
# (HKCU\...\Uninstall\TableMax: DisplayVersion = <v>, InstallLocation under %LOCALAPPDATA%,
# UninstallString = <InstallLocation>\uninstall.exe) and that no machine-wide (HKLM) entry
# exists; starts the executable found in InstallLocation; expects its main window "TableMax"
# within 30 s (the app builds it hidden and shows it when its page script starts, or after its
# 10 s fallback with the system title bar, #804: .NET's MainWindowHandle sees visible windows
# only); waits at most 60 s after the launch for its page script's stderr line and
# says how long it took (a warning past 20 s); expects the app still running <Seconds> later;
# saves a screenshot of the screen; asks the window to close as a user would and expects the
# app exited within 10 s and the window closed by its page's answer, not by close_gate's 2 s
# fallback, read from the app's own stderr lines (close_gate.rs), not from the time it took
# (#607; decisions in release-smoke-windows-verdict.ps1). A launch whose page script never
# started (a blank webview: nothing ran to answer) is tried once more on a fresh WebView2
# profile (a first launch again), with a GitHub annotation; its screenshot is kept as
# <file>.attempt1.png; a second one fails. Expects
# %APPDATA%\io.github.cemoche.tablemax\app.db; uninstalls silently and expects the
# executable and the uninstall entry gone and app.db kept. Prints the WebView2 Runtime
# version. One line per check, "ok   ..." or "FAIL ..." (as scripts/release-smoke.sh), then
# exit code 0 when every check passed, 1 otherwise. Windows only; refuses to run when
# TableMax is already installed. On a failure after the installation it uninstalls again;
# the data directory is always left in place.
[CmdletBinding()]
param(
  [Parameter(Mandatory)] [string] $Installer,
  [Parameter(Mandatory)] [string] $Version,
  [ValidateRange(1, 600)] [int] $Seconds = 20,
  [string] $Screenshot
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'

$ProductName = 'TableMax'                   # productName in src-tauri/tauri.conf.json
$Identifier = 'io.github.cemoche.tablemax'  # identifier: names the data directory
$UninstallKey = "HKCU:\Software\Microsoft\Windows\CurrentVersion\Uninstall\$ProductName"
$MachineUninstallKeys = @("HKLM:\Software\Microsoft\Windows\CurrentVersion\Uninstall\$ProductName",
  "HKLM:\Software\WOW6432Node\Microsoft\Windows\CurrentVersion\Uninstall\$ProductName")
$CloseFallback = 2       # seconds: CLOSE_FALLBACK in src-tauri/src/close_gate.rs
# How long after the launch the page script may take to start (its stderr line): the runners'
# first starts took 3.6 s (windows-2025) and 7.5 s (windows-2022); later than $ReadyWarnAfter is a
# warning, none within $ReadyTimeout is a blank window (#793).
$ReadyTimeout = 60
$ReadyWarnAfter = 20
# The decisions and the app's stderr patterns ($ReadyLine, $AnsweredLine, $FallbackLine).
. (Join-Path $PSScriptRoot 'release-smoke-windows-verdict.ps1')
# Who runs this, for the annotations.
$script:Where = if ($env:ImageOS) { "Windows ($env:ImageOS)" } else { 'Windows' }
$script:readyFound = @()
# Where the app's stdout and stderr go, one pair of files per launch.
$script:Work = Join-Path ([IO.Path]::GetTempPath()) "tablemax-smoke-$PID"
# The window shows when its page script starts, or at the app's fallback: SHOW_FALLBACK in
# src-tauri/src/window_show.rs, which prints $ShownByFallbackLine. $WindowTimeout stays above it.
$ShowFallback = 10
$ShownByFallbackLine = 'window shown by the fallback'
$WindowTimeout = 30
$ExitTimeout = 10
$InstallTimeout = 300    # the installer may download the WebView2 bootstrapper
$UninstallTimeout = 60

function Ok([string] $Message) { Write-Output "ok   $Message" }
function Info([string] $Message) { Write-Output "info $Message" }
# A failed check after which the next ones still mean something: reported, the run goes on.
$script:SoftFailures = 0
function Fail([string] $Message) { Write-Output "FAIL $Message"; $script:SoftFailures++ }

# A registry value, or $null when the key has no such value.
function Get-RegValue($Item, [string] $Name) {
  $prop = $Item.PSObject.Properties[$Name]
  if ($prop) { [string] $prop.Value } else { $null }
}

# Polls $Condition until it is true or $TimeoutSeconds elapsed; returns its last result.
function Wait-Until([scriptblock] $Condition, [int] $TimeoutSeconds) {
  $deadline = [DateTime]::UtcNow.AddSeconds($TimeoutSeconds)
  while ([DateTime]::UtcNow -lt $deadline) {
    if (& $Condition) { return $true }
    Start-Sleep -Milliseconds 250
  }
  return [bool] (& $Condition)
}

# Starts a program and waits for it alone (not for what it leaves running, such as the
# WebView2 updater), up to $TimeoutSeconds; returns its exit code.
function Invoke-Program([string] $Path, [string[]] $Arguments, [int] $TimeoutSeconds) {
  $p = Start-Process -FilePath $Path -ArgumentList $Arguments -PassThru
  $null = $p.Handle # keeps the handle open, or ExitCode stays empty
  if (-not $p.WaitForExit($TimeoutSeconds * 1000)) {
    throw "$(Split-Path -Leaf $Path) $($Arguments -join ' ') still running after ${TimeoutSeconds}s"
  }
  $p.WaitForExit()
  return $p.ExitCode
}

# The installed WebView2 Runtime (Evergreen) as "<version> (<registry key>)", or $null.
function Get-WebView2Version {
  $client = '{F3017226-FE2A-4295-8BDF-00C3A9A7E4C5}'
  foreach ($root in 'HKLM:\SOFTWARE\WOW6432Node\Microsoft\EdgeUpdate\Clients',
    'HKLM:\SOFTWARE\Microsoft\EdgeUpdate\Clients', 'HKCU:\Software\Microsoft\EdgeUpdate\Clients') {
    $key = "$root\$client"
    if (Test-Path -LiteralPath $key) {
      $pv = Get-RegValue (Get-ItemProperty -LiteralPath $key) 'pv'
      if ($pv -and $pv -ne '0.0.0.0') { return "$pv ($key)" }
    }
  }
  return $null
}

function Save-Screenshot([string] $Path) {
  Add-Type -AssemblyName System.Windows.Forms, System.Drawing
  $dir = Split-Path -Parent $Path
  if ($dir) { New-Item -ItemType Directory -Force -Path $dir | Out-Null }
  $bounds = [System.Windows.Forms.SystemInformation]::VirtualScreen
  $bitmap = [System.Drawing.Bitmap]::new($bounds.Width, $bounds.Height)
  try {
    $graphics = [System.Drawing.Graphics]::FromImage($bitmap)
    try { $graphics.CopyFromScreen($bounds.Location, [System.Drawing.Point]::Empty, $bounds.Size) }
    finally { $graphics.Dispose() }
    $bitmap.Save($Path, [System.Drawing.Imaging.ImageFormat]::Png)
  } finally { $bitmap.Dispose() }
  return "$($bounds.Width)x$($bounds.Height)"
}

# The lines the app wrote on stderr in launch $Attempt (close_gate.rs, commands.rs), also while
# it runs (Read-SharedLines).
function Get-AppErr([int] $Attempt) { Read-SharedLines (Join-Path $script:Work "app-$Attempt.err") }

# Prints lines of the verdict functions (release-smoke-windows-verdict.ps1); a FAIL line counts
# as a failed check.
function Write-Verdict([string[]] $Lines) {
  foreach ($line in $Lines) {
    Write-Output $line
    if ($line -like 'FAIL *') { $script:SoftFailures++ }
  }
}

# Prints the app's stderr of launch $Attempt (info lines: it holds no user data in a fresh
# profile), and what runs of WebView2, for a launch that went wrong.
function Show-AppDiagnostics([int] $Attempt) {
  $lines = @(Get-AppErr $Attempt)
  if ($lines.Count -eq 0) { Info 'app stderr: (empty)' }
  foreach ($line in $lines) { Info "app stderr: $line" }
  $webviews = @(Get-Process -Name 'msedgewebview2' -ErrorAction SilentlyContinue).Count
  $updaters = @(Get-Process -Name 'MicrosoftEdgeUpdate' -ErrorAction SilentlyContinue).Count
  $runtime = Get-WebView2Version
  Info "msedgewebview2 processes: $webviews, MicrosoftEdgeUpdate processes: $updaters, WebView2 Runtime now: $runtime"
}

# The WebView2 profile of the app is removed, so that the next launch starts as a first launch
# does (a new user's): Tauri gives WebView2 the app's local data directory
# (%LOCALAPPDATA%\<identifier>), where WebView2 keeps its profile in EBWebView. Waits for the
# WebView2 processes of the previous launch to let go of its files.
function Reset-WebViewProfile {
  $profileDir = Join-Path (Join-Path $env:LOCALAPPDATA $Identifier) 'EBWebView'
  if (-not (Test-Path -LiteralPath $profileDir)) {
    Info "retry: no WebView2 profile at $profileDir to remove"
    return
  }
  $removed = Wait-Until {
    Remove-Item -LiteralPath $profileDir -Recurse -Force -ErrorAction SilentlyContinue
    -not (Test-Path -LiteralPath $profileDir)
  } 30
  if ($removed) {
    Info "retry: removed the WebView2 profile $profileDir, the retry starts as a first launch"
  } else {
    Write-Output "::warning title=WebView2 profile kept::could not remove $profileDir within 30s: the retry runs on the first launch's profile"
    Info "retry: could not remove the WebView2 profile $profileDir within 30s: the retry runs on the first launch's profile"
  }
}

# One launch: start the app with its stdout and stderr in files; expect its main window within
# $WindowTimeout; wait (at most $ReadyTimeout after the launch) for its page script's line
# (commands.rs `window_ready`, sent before React mounts: the script runs and its calls arrive)
# and say how long it took; then the app still running $Seconds later, the screenshot, the
# close like a user (WM_CLOSE) and the app gone within $ExitTimeout. Once the app is gone, its
# whole stderr decides (Get-LaunchVerdict): which path closed the window is read from
# close_gate's line, never guessed from the time. Sets $script:LaunchOutcome to the verdict's
# kind ('blank': no page script started; the caller retries once); throws on a failure that
# stops the run. Its lines are printed, not returned: the caller does not capture its output.
function Invoke-Launch([string] $Exe, [int] $Attempt) {
  $err = Join-Path $script:Work "app-$Attempt.err"
  $out = Join-Path $script:Work "app-$Attempt.out"
  $clock = [Diagnostics.Stopwatch]::StartNew()
  $script:app = Start-Process -FilePath $Exe -PassThru -RedirectStandardError $err -RedirectStandardOutput $out
  $app = $script:app
  $null = $app.Handle
  $shown = Wait-Until {
    $app.Refresh()
    $app.HasExited -or ($app.MainWindowHandle -ne [IntPtr]::Zero -and $app.MainWindowTitle -eq $ProductName)
  } $WindowTimeout
  if ($app.HasExited) { Show-AppDiagnostics $Attempt; throw "the app exited with $($app.ExitCode) before showing its window" }
  if (-not $shown) {
    throw "no main window titled '$ProductName' within ${WindowTimeout}s (main window title: '$($app.MainWindowTitle)')"
  }
  Ok ("main window '$ProductName' shown after {0:N1}s" -f $clock.Elapsed.TotalSeconds)
  if (@(Get-AppErr $Attempt | Where-Object { $_ -match $ShownByFallbackLine }).Count -gt 0) {
    Info "page script not started within ${ShowFallback}s: the app's fallback showed the window, with the system title bar (#804)"
  }

  # The page script's line, before anything else is judged: a slow first start is told apart
  # from a page that never started.
  $startLine = $null
  $started = Wait-Until {
    $app.Refresh()
    $script:readyFound = @(Get-AppErr $Attempt | Where-Object { $_ -match $ReadyLine })
    $app.HasExited -or $script:readyFound.Count -gt 0 -or $clock.Elapsed.TotalSeconds -ge $ReadyTimeout
  } ($ReadyTimeout + 1)
  $readyAfter = -1
  if ($started -and $script:readyFound.Count -gt 0) {
    $readyAfter = $clock.Elapsed.TotalSeconds
    $startLine = $script:readyFound[0]
  }
  Write-Verdict (Get-ReadyReport $readyAfter $ReadyTimeout $ReadyWarnAfter $script:Where $startLine)

  Start-Sleep -Seconds $Seconds
  $app.Refresh()
  if ($app.HasExited) { Show-AppDiagnostics $Attempt; throw "the app exited with $($app.ExitCode) within ${Seconds}s of showing its window" }
  Ok "app still running ${Seconds}s after showing its window"

  if ($Screenshot) {
    $path = $ExecutionContext.SessionState.Path.GetUnresolvedProviderPathFromPSPath($Screenshot)
    $size = Save-Screenshot $path
    Ok "screenshot $path ($size)"
  }
  # Close like a user (WM_CLOSE). close_gate holds the window back until the page has saved
  # its session and answered (window_close_confirmed), or closes it itself after its 2 s
  # fallback when no page script runs (a blank window, nothing to save); it says which on
  # stderr. A page script that runs and does not answer is never closed unasked (#795: the app
  # asks its user natively after close_gate's UNRESPONSIVE_BOUND): the window stays and the
  # wait below fails.
  $app.Refresh()
  $hwnd = $app.MainWindowHandle
  if ($hwnd -eq [IntPtr]::Zero) { throw 'the main window is gone before the close request' }
  $clock.Restart()
  if (-not $app.CloseMainWindow()) { throw 'could not send the close message to the main window' }
  while ([TableMaxSmoke.User32]::IsWindow($hwnd) -and $clock.Elapsed.TotalSeconds -lt $ExitTimeout) {
    Start-Sleep -Milliseconds 10
  }
  $closedAfter = $clock.Elapsed.TotalSeconds
  if ([TableMaxSmoke.User32]::IsWindow($hwnd)) {
    Show-AppDiagnostics $Attempt
    throw "the main window was still open ${ExitTimeout}s after it was asked to close"
  }
  $left = [Math]::Max(0, $ExitTimeout * 1000 - [int] $clock.ElapsedMilliseconds)
  if (-not $app.WaitForExit($left)) {
    Show-AppDiagnostics $Attempt
    throw "the app was still running ${ExitTimeout}s after its window was asked to close"
  }
  $app.WaitForExit()
  $exited = $clock.Elapsed.TotalSeconds
  if ($app.ExitCode -ne 0) { Show-AppDiagnostics $Attempt; throw "the app exited with $($app.ExitCode) after its window was asked to close" }

  # The app is gone: its stderr is complete.
  $verdict = Get-LaunchVerdict @(Get-AppErr $Attempt) $closedAfter $CloseFallback $script:Where
  Write-Verdict $verdict.Output
  if ($verdict.Kind -notin 'answered', 'answered-slow') { Show-AppDiagnostics $Attempt }
  Ok ('app exited (code 0) {0:N2}s after the close request' -f $exited)
  $script:LaunchOutcome = $verdict.Kind
}

$status = 0
$installed = $false   # the installer ran: uninstall on the way out unless done
$uninstalled = $false
$script:app = $null
$script:LaunchOutcome = $null
$uninstaller = $null
try {
  if (-not $IsWindows) { throw 'this smoke test runs on Windows only' }
  if (-not (Test-Path -LiteralPath $Installer -PathType Leaf)) { throw "no such installer: $Installer" }
  $Installer = (Resolve-Path -LiteralPath $Installer).Path
  $name = Split-Path -Leaf $Installer
  if (Test-Path -LiteralPath $UninstallKey) {
    throw "$ProductName is already installed for this user ($UninstallKey): uninstall it first"
  }
  $machine = @($MachineUninstallKeys | Where-Object { Test-Path -LiteralPath $_ })
  if ($machine.Count -gt 0) { throw "$ProductName is already installed for all users ($($machine -join ', '))" }
  Add-Type -Namespace TableMaxSmoke -Name User32 -MemberDefinition `
    '[DllImport("user32.dll")] public static extern bool IsWindow(IntPtr hWnd);'
  New-Item -ItemType Directory -Force -Path $script:Work | Out-Null
  $data = Join-Path $env:APPDATA $Identifier
  if (Test-Path -LiteralPath $data) { Info "data directory $data existed before this run" }

  # Install.
  $installed = $true
  $code = Invoke-Program $Installer @('/S') $InstallTimeout
  if ($code -ne 0) { throw "$name /S exited with $code" }
  Ok "$name installed silently (/S)"

  # Uninstall entry: version and install location (per user, no administrator rights).
  if (-not (Test-Path -LiteralPath $UninstallKey)) { throw "no uninstall entry $UninstallKey after the installation" }
  $entry = Get-ItemProperty -LiteralPath $UninstallKey
  $uninstaller = (Get-RegValue $entry 'UninstallString')
  if ($uninstaller) { $uninstaller = $uninstaller.Trim('"') }
  $shownVersion = Get-RegValue $entry 'DisplayVersion'
  if ($shownVersion -ne $Version) { throw "uninstall entry DisplayVersion is '$shownVersion', expected '$Version'" }
  Ok "uninstall entry $UninstallKey, DisplayVersion $shownVersion"
  $location = Get-RegValue $entry 'InstallLocation'
  if (-not $location) { throw "uninstall entry $UninstallKey has no InstallLocation" }
  $location = $location.Trim('"').TrimEnd('\')
  $localAppData = $env:LOCALAPPDATA.TrimEnd('\') + '\'
  if (-not $location.StartsWith($localAppData, [StringComparison]::OrdinalIgnoreCase)) {
    throw "installed in $location, not under %LOCALAPPDATA% ($localAppData): not a per-user install"
  }
  $exes = @(Get-ChildItem -LiteralPath $location -Filter '*.exe' -File | Where-Object Name -ne 'uninstall.exe')
  if ($exes.Count -ne 1) {
    throw "expected one executable besides uninstall.exe in $location, found $($exes.Count): $(($exes | ForEach-Object Name) -join ', ')"
  }
  $exe = $exes[0].FullName
  Ok "installed per user in $location, executable $($exes[0].Name)"
  $expectedUninstaller = Join-Path $location 'uninstall.exe'
  if (-not [string]::Equals($uninstaller, $expectedUninstaller, [StringComparison]::OrdinalIgnoreCase)) {
    throw "uninstall entry UninstallString is '$uninstaller', expected '$expectedUninstaller'"
  }
  if (-not (Test-Path -LiteralPath $uninstaller -PathType Leaf)) { throw "no $uninstaller" }
  Ok 'UninstallString is <InstallLocation>\uninstall.exe'
  $machine = @($MachineUninstallKeys | Where-Object { Test-Path -LiteralPath $_ })
  if ($machine.Count -gt 0) { throw "machine-wide uninstall entry $($machine -join ', '): not a per-user install" }
  Ok 'no machine-wide (HKLM) uninstall entry'

  $webview = Get-WebView2Version
  if ($webview) { Info "WebView2 Runtime $webview" } else { Info 'WebView2 Runtime: no EdgeUpdate registry entry found' }

  # Start, wait, screenshot, close, exit: one launch (Invoke-Launch). A launch whose page script
  # never started (a blank WebView2, seen on windows-2022, #793) is tried once more, on a fresh
  # WebView2 profile so that the retry is a first launch too; a second one fails.
  Invoke-Launch $exe 1
  if ($script:LaunchOutcome -eq 'blank') {
    if ($Screenshot) {
      $shot = $ExecutionContext.SessionState.Path.GetUnresolvedProviderPathFromPSPath($Screenshot)
      if (Test-Path -LiteralPath $shot) {
        Move-Item -Force -LiteralPath $shot -Destination ([IO.Path]::ChangeExtension($shot, '.attempt1.png'))
        Info "retry: the first launch's screenshot is kept as $([IO.Path]::ChangeExtension($shot, '.attempt1.png'))"
      }
    }
    Reset-WebViewProfile
    Invoke-Launch $exe 2
    Write-Verdict (Get-RetryVerdict $script:LaunchOutcome $ReadyTimeout $script:Where)
  }

  $db = Join-Path $data 'app.db'
  if (-not (Test-Path -LiteralPath $db -PathType Leaf)) { throw "no $db after a run of the app" }
  Ok "data written: $db ($((Get-Item -LiteralPath $db).Length) bytes)"

  # Uninstall. The NSIS uninstaller copies itself to %TEMP% and returns at once: wait for
  # the files and the entry to go.
  $code = Invoke-Program $uninstaller @('/S') $UninstallTimeout
  if ($code -ne 0) { throw "$uninstaller /S exited with $code" }
  $gone = Wait-Until { -not (Test-Path -LiteralPath $exe) -and -not (Test-Path -LiteralPath $UninstallKey) } $UninstallTimeout
  $uninstalled = $true
  if (Test-Path -LiteralPath $exe) { throw "$exe still there ${UninstallTimeout}s after the silent uninstall" }
  if (-not $gone) { throw "uninstall entry $UninstallKey still there ${UninstallTimeout}s after the silent uninstall" }
  Ok 'uninstalled silently (/S): executable and uninstall entry gone'
  if (-not (Test-Path -LiteralPath $db -PathType Leaf)) { throw "the silent uninstall removed ${db}, user data that must stay" }
  Ok "user data kept by the uninstaller: $db"
  if ($script:SoftFailures -gt 0) { $status = 1 }
} catch {
  Write-Output "FAIL $($_.Exception.Message)"
  $status = 1
} finally {
  if ($script:app -and -not $script:app.HasExited) {
    try { $script:app.Kill($true); Info 'stopped the app' } catch { Info "could not stop the app: $($_.Exception.Message)" }
  }
  if ($installed -and -not $uninstalled -and $uninstaller -and (Test-Path -LiteralPath $uninstaller)) {
    try {
      $null = Invoke-Program $uninstaller @('/S') $UninstallTimeout
      if (Wait-Until { -not (Test-Path -LiteralPath $UninstallKey) } $UninstallTimeout) {
        Info 'cleanup: uninstalled silently'
      } else {
        Info "cleanup: $UninstallKey still there ${UninstallTimeout}s after the silent uninstall"
      }
    } catch { Info "cleanup: the silent uninstall failed: $($_.Exception.Message)" }
  }
}
exit $status
