#Requires -Version 7.0
# Tests of the decisions of scripts/release-smoke-windows.ps1 (release-smoke-windows-verdict.ps1)
# on fixture stderr logs of the app: no Windows, no app needed. Run by
# scripts/test-release-scripts.sh when pwsh is present (always in CI's Hygiene job).
# Prints "ok   - ..." / "FAIL - ..." per check; exit code 1 when one failed.
Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
. (Join-Path $PSScriptRoot 'release-smoke-windows-verdict.ps1')

$script:failures = 0
function Check([string] $Name, [bool] $Condition, [string[]] $Output) {
  if ($Condition) {
    Write-Output "ok   - windows smoke verdict: $Name"
  } else {
    Write-Output "FAIL - windows smoke verdict: $Name"
    foreach ($line in $Output) { Write-Output "       | $line" }
    $script:failures++
  }
}
function Count-Like([string[]] $Lines, [string] $Like) { @($Lines | Where-Object { $_ -like $Like }).Count }

# What the app writes (close_gate.rs: page_script_notice, answer_notice, fallback_notice).
$started = 'tablemax: page script of window "main" started 3.56s after the app started'
$answered = 'tablemax: window "main" answered its close request after 0.00s'
$fellBack = 'tablemax: window "main" did not answer its close request within 2s, closed by the fallback after 2.01s'
$where = 'Windows (test)'

# 1. The page answered at once.
$v = Get-LaunchVerdict @($started, $answered) 0.05 2 $where
Check 'answered fast: ok, no warning, no failure' ($v.Kind -eq 'answered' -and (Count-Like $v.Output 'ok   main window closed 0.05s*answered*') -eq 1 `
    -and (Count-Like $v.Output 'FAIL *') -eq 0 -and (Count-Like $v.Output '::*') -eq 0) $v.Output

# 2. The page answered; the window took past the fallback's delay to go (a slow runner).
$v = Get-LaunchVerdict @($started, $answered) 2.30 2 $where
Check 'answered slow: ok with a warning annotation, no failure' ($v.Kind -eq 'answered-slow' -and (Count-Like $v.Output 'ok   *') -eq 1 `
    -and (Count-Like $v.Output '::warning title=Slow close::*') -eq 1 -and (Count-Like $v.Output 'FAIL *') -eq 0) $v.Output

# 3. The page script had started, the page did not answer: the product bug.
$v = Get-LaunchVerdict @($started, $fellBack) 2.04 2 $where
Check 'fallback with the page script started: FAIL' ($v.Kind -eq 'fallback' -and (Count-Like $v.Output "FAIL *by close_gate's fallback*did not answer*") -eq 1) $v.Output

# 4. No page script on the first launch, the retry is fine: passes, and says so (summary line
#    and annotation).
$first = Get-LaunchVerdict @($fellBack) 2.04 2 $where
$second = Get-LaunchVerdict @($started, $answered) 0.05 2 $where
$r = Get-RetryVerdict $second.Kind 60 $where
$all = @($first.Output) + @($second.Output) + @($r)
Check 'never ready, then fine on the retry: no failure, a retry line and a warning annotation' ($first.Kind -eq 'blank' `
    -and (Count-Like $first.Output 'FAIL *') -eq 0 -and (Count-Like $all 'FAIL *') -eq 0 `
    -and (Count-Like $r 'info retry: the first launch showed a blank window*fresh WebView2 profile: its page answered*') -eq 1 `
    -and (Count-Like $r '::warning title=Blank first launch::*') -eq 1) $all

# 5. No page script twice: fails, with an error annotation.
$second = Get-LaunchVerdict @($fellBack) 2.04 2 $where
$r = Get-RetryVerdict $second.Kind 60 $where
Check 'never ready twice: FAIL with an error annotation' ($second.Kind -eq 'blank' -and (Count-Like $r 'FAIL retry: *and so did the retry*') -eq 1 `
    -and (Count-Like $r '::error title=Blank window twice::*') -eq 1) $r

# 6. No close line at all (stderr not captured, an old build, changed texts): fails at once,
#    never taken for a blank window (no retry).
foreach ($case in @(@{ Name = 'empty stderr'; Lines = @() }, @{ Name = 'only the page script line'; Lines = @($started) })) {
  $v = Get-LaunchVerdict $case.Lines 2.04 2 $where
  Check "no close line ($($case.Name)): FAIL at once, not blank" ($v.Kind -eq 'nolines' `
      -and (Count-Like $v.Output 'FAIL *none of the expected lines*not captured or the texts changed*') -eq 1) $v.Output
}

# The page script's start: on time, late (warning), never (the blank verdict's first sign).
$o = @(Get-ReadyReport 3.56 60 20 $where $started)
Check 'page script on time: ok, no annotation' ((Count-Like $o 'ok   page script started 3.56s after the launch*') -eq 1 -and (Count-Like $o '::*') -eq 0) $o
$o = @(Get-ReadyReport 31.2 60 20 $where $started)
Check 'page script late: ok and a warning annotation' ((Count-Like $o 'ok   page script started 31.20s*') -eq 1 `
    -and (Count-Like $o '::warning title=Slow page start::*31.2s*more than 20s*') -eq 1) $o
$o = @(Get-ReadyReport -1 60 20 $where $null)
Check 'page script never: an info line, no failure yet' ((Count-Like $o 'info page script did not start within 60s*') -eq 1 -and (Count-Like $o 'FAIL *') -eq 0) $o

# A file another process holds open for writing, as Start-Process holds the app's stderr.
$tmp = [IO.Path]::GetTempFileName()
$writer = [IO.File]::Open($tmp, [IO.FileMode]::Create, [IO.FileAccess]::ReadWrite, [IO.FileShare]::ReadWrite)
try {
  $bytes = [Text.Encoding]::UTF8.GetBytes("$started`n")
  $writer.Write($bytes, 0, $bytes.Length); $writer.Flush()
  $read = @(Read-SharedLines $tmp)
  Check 'the stderr file is read while the app still writes it' ($read.Count -eq 1 -and $read[0] -eq $started) $read
} finally { $writer.Dispose(); Remove-Item -LiteralPath $tmp -Force }
Check 'a missing stderr file reads as no line' (@(Read-SharedLines (Join-Path $tmp 'nope')).Count -eq 0) @()

exit ([int] ($script:failures -gt 0))
