#Requires -Version 7.0
# Smoke test for the Windows installer (used by .github/workflows/release.yml).
# Usage:
#   pwsh scripts/release-smoke-windows.ps1 -Installer <TableMax_<v>_x64-setup.exe> -Version <v>
#       [-Seconds 20] [-Screenshot <file.png>]
# Installs it silently for the current user; checks its uninstall entry
# (HKCU\...\Uninstall\TableMax: DisplayVersion = <v>, InstallLocation under %LOCALAPPDATA%);
# starts the executable found in InstallLocation; expects its main window "TableMax" within
# 30 s and the app still running <Seconds> later; saves a screenshot of the screen; asks the
# window to close as a user would (the app's close handshake, close_gate) and expects the app
# to exit within 10 s; expects %APPDATA%\io.github.cemoche.tablemax\app.db; uninstalls
# silently and expects the executable and the uninstall entry gone. Prints the WebView2
# Runtime version. One line per check, "ok   ..." or "FAIL ..." (as scripts/release-smoke.sh),
# then exit code 0 when every check passed, 1 otherwise. Windows only; refuses to run when
# TableMax is already installed for this user. The data directory is left in place.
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
$WindowTimeout = 30
$ExitTimeout = 10
$InstallTimeout = 300    # the installer may download the WebView2 bootstrapper
$UninstallTimeout = 60

function Ok([string] $Message) { Write-Output "ok   $Message" }
function Info([string] $Message) { Write-Output "info $Message" }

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

$status = 0
$installed = $false   # the installer ran: uninstall on the way out unless done
$uninstalled = $false
$app = $null
$uninstaller = $null
try {
  if (-not $IsWindows) { throw 'this smoke test runs on Windows only' }
  if (-not (Test-Path -LiteralPath $Installer -PathType Leaf)) { throw "no such installer: $Installer" }
  $Installer = (Resolve-Path -LiteralPath $Installer).Path
  $name = Split-Path -Leaf $Installer
  if (Test-Path -LiteralPath $UninstallKey) {
    throw "$ProductName is already installed for this user ($UninstallKey): uninstall it first"
  }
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
  if (-not $uninstaller) { throw "uninstall entry $UninstallKey has no UninstallString" }

  $webview = Get-WebView2Version
  if ($webview) { Info "WebView2 Runtime $webview" } else { Info 'WebView2 Runtime: no EdgeUpdate registry entry found' }

  # Start: main window, still running after $Seconds.
  $clock = [Diagnostics.Stopwatch]::StartNew()
  $app = Start-Process -FilePath $exe -PassThru
  $null = $app.Handle
  $shown = Wait-Until {
    $app.Refresh()
    $app.HasExited -or ($app.MainWindowHandle -ne [IntPtr]::Zero -and $app.MainWindowTitle -eq $ProductName)
  } $WindowTimeout
  if ($app.HasExited) { throw "the app exited with $($app.ExitCode) before showing its window" }
  if (-not $shown) {
    throw "no main window titled '$ProductName' within ${WindowTimeout}s (main window title: '$($app.MainWindowTitle)')"
  }
  Ok ("main window '$ProductName' shown after {0:N1}s" -f $clock.Elapsed.TotalSeconds)
  Start-Sleep -Seconds $Seconds
  $app.Refresh()
  if ($app.HasExited) { throw "the app exited with $($app.ExitCode) within ${Seconds}s of showing its window" }
  Ok "app still running ${Seconds}s after showing its window"

  if ($Screenshot) {
    $path = $ExecutionContext.SessionState.Path.GetUnresolvedProviderPathFromPSPath($Screenshot)
    $size = Save-Screenshot $path
    Ok "screenshot $path ($size)"
  }

  # Close like a user (WM_CLOSE): the close handshake runs, then the app exits.
  $clock.Restart()
  if (-not $app.CloseMainWindow()) { throw 'could not send the close message to the main window' }
  if (-not $app.WaitForExit($ExitTimeout * 1000)) {
    throw "the app was still running ${ExitTimeout}s after its window was asked to close"
  }
  $app.WaitForExit()
  if ($app.ExitCode -ne 0) { throw "the app exited with $($app.ExitCode) after its window was asked to close" }
  Ok ("app exited (code 0) {0:N1}s after its window was asked to close" -f $clock.Elapsed.TotalSeconds)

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
} catch {
  Write-Output "FAIL $($_.Exception.Message)"
  $status = 1
} finally {
  if ($app -and -not $app.HasExited) {
    try { $app.Kill($true); Info 'stopped the app' } catch { Info "could not stop the app: $($_.Exception.Message)" }
  }
  if ($installed -and -not $uninstalled -and $uninstaller -and (Test-Path -LiteralPath $uninstaller)) {
    try {
      $null = Invoke-Program $uninstaller @('/S') $UninstallTimeout
      Info 'cleanup: ran the silent uninstall'
    } catch { Info "cleanup: the silent uninstall failed: $($_.Exception.Message)" }
  }
}
exit $status
