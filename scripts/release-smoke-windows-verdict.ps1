#Requires -Version 7.0
# The decisions of scripts/release-smoke-windows.ps1 about a launch of the app, from the lines
# the app wrote on its stderr (src-tauri/src/close_gate.rs: page_script_notice, answer_notice,
# fallback_notice). Dot-sourced by that script and by scripts/test-release-smoke-windows.ps1
# (fixture logs); it only defines functions and the patterns, it runs nothing.
# Each function returns the lines to print: "ok   ...", "info ...", "FAIL ..." (the smoke script
# counts a FAIL line as a failed check) and GitHub annotations ("::warning ...::", "::error ...::").

# The app's stderr lines, matched as regular expressions.
$ReadyLine = 'page script of window "main" started'
$AnsweredLine = 'window "main" answered its close request'
$FallbackLine = 'closed by the fallback'

# The lines of a file another process still writes (the app holds its redirected stderr open:
# PowerShell's Start-Process opens it with FileShare.ReadWrite), or none when it cannot be read.
function Read-SharedLines([string] $Path) {
  try {
    $stream = [IO.File]::Open($Path, [IO.FileMode]::Open, [IO.FileAccess]::Read,
      [IO.FileShare]::ReadWrite -bor [IO.FileShare]::Delete)
    try { $text = [IO.StreamReader]::new($stream).ReadToEnd() } finally { $stream.Dispose() }
  } catch { return @() }
  return @($text -split "`r?`n" | Where-Object { $_ -ne '' })
}

# What to say about the page script's start: $Seconds after the launch, or -1 when its line did
# not come within $Timeout seconds. Later than $WarnAfter is a warning (a slow first start, #793).
function Get-ReadyReport([double] $Seconds, [int] $Timeout, [int] $WarnAfter, [string] $Where, [string] $Line) {
  if ($Seconds -lt 0) {
    return @("info page script did not start within ${Timeout}s of the launch (no '$ReadyLine' line on the app's stderr): a blank window so far")
  }
  $out = @('ok   page script started {0:N2}s after the launch: {1}' -f $Seconds, $Line)
  if ($Seconds -gt $WarnAfter) {
    $out += '::warning title=Slow page start::{0}: the page script started {1:N1}s after the launch, more than {2}s (#793)' -f $Where, $Seconds, $WarnAfter
  }
  return $out
}

# The verdict of one launch once the app is gone: $Lines its whole stderr, $ClosedAfter how long
# the window took to go after the close request. Kinds:
#   answered       the page answered (flushed its session, confirmed): ok
#   answered-slow  the same, the window gone at or past the fallback's delay: ok and a warning
#                  (the time measured the runner, not the page)
#   fallback       a page script started at some point, yet close_gate's fallback closed the
#                  window: FAIL. Since #795 the fallback closes only a window whose page script
#                  did not run at the close request (it started after it, or a new page load
#                  replaced it), never a page that runs: either way not a clean close
#   blank          no page script ever started and the fallback closed the window: nothing ran
#                  to answer, nothing was there to ask about (info; the caller retries once)
#   nolines        none of the close lines: FAIL at once (stderr not captured, an old build, or
#                  the texts changed), never mistaken for a blank window
function Get-LaunchVerdict([string[]] $Lines, [double] $ClosedAfter, [int] $FallbackSeconds, [string] $Where) {
  $Lines = @($Lines | Where-Object { $_ })
  $ready = @($Lines | Where-Object { $_ -match $ReadyLine })
  $answered = @($Lines | Where-Object { $_ -match $AnsweredLine })
  $fellBack = @($Lines | Where-Object { $_ -match $FallbackLine })
  $closed = 'main window closed {0:N2}s after the close request' -f $ClosedAfter
  if ($answered.Count -gt 0) {
    $out = @("ok   $closed; the page answered its session flush: $($answered[0])")
    if ($ClosedAfter -ge $FallbackSeconds) {
      $out += "info warning: the window closed ${FallbackSeconds}s or more after the request although its page answered: a slow runner"
      $out += '::warning title=Slow close::{0}: {1} although its page answered (close_gate line): a slow runner' -f $Where, $closed
      return [pscustomobject]@{ Kind = 'answered-slow'; Output = $out }
    }
    return [pscustomobject]@{ Kind = 'answered'; Output = $out }
  }
  if ($fellBack.Count -gt 0 -and $ready.Count -gt 0) {
    return [pscustomobject]@{ Kind = 'fallback'; Output = @(
        "FAIL $closed by close_gate's fallback: the page script had started but the page did not answer its session flush ($($fellBack[0]))") }
  }
  if ($fellBack.Count -gt 0) {
    return [pscustomobject]@{ Kind = 'blank'; Output = @(
        "info $closed by close_gate's fallback: no page script had started to answer it (blank window)") }
  }
  return [pscustomobject]@{ Kind = 'nolines'; Output = @(
      "FAIL $closed, and the app wrote none of the expected lines ('$AnsweredLine', '$FallbackLine'): its stderr was not captured or the texts changed") }
}

# After a blank first launch, the verdict of the retry, whose own launch verdict ($Second, a kind
# of Get-LaunchVerdict) was already printed. Says in the log, the job summary (lines "info retry"
# / "FAIL retry") and an annotation what the first launch was and what the retry showed.
function Get-RetryVerdict([string] $Second, [int] $Timeout, [string] $Where) {
  $first = "the first launch showed a blank window (no page script within ${Timeout}s, closed by close_gate's fallback, #793)"
  if ($Second -eq 'blank') {
    return @("FAIL retry: $first, and so did the retry on a fresh WebView2 profile",
      "::error title=Blank window twice::${Where}: $first, and so did the retry on a fresh WebView2 profile")
  }
  $how = switch ($Second) {
    'answered' { 'its page answered its close request' }
    'answered-slow' { 'its page answered its close request, slowly' }
    'fallback' { "its page script started but did not answer its close request (failed above)" }
    default { "it wrote none of the expected lines (failed above)" }
  }
  return @("info retry: $first; the retry on a fresh WebView2 profile: $how",
    "::warning title=Blank first launch::${Where}: $first; the retry on a fresh WebView2 profile: $how")
}
