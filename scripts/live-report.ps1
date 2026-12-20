# Summarize a desktop live-run log per source, with no agent involved.
# Usage: powershell -File scripts/live-report.ps1 -Log <path-to-stdout-log> [-Out report.md]
# The log is the app's stdout with RUST_LOG=info (ingest lines carry origin=... or "gdelt").
# Every desktop source gets a row, including ones that never cycled. State is
# init-failed, off (built but not configured), failed (failures and no OK
# cycle), partial, ok, or no-cycle (not built, switched off, or never due).
# Exit code: the number of sources that are init-failed or failed; at least 1
# when the log has no ingest cycle line at all.
param(
    [Parameter(Mandatory = $true)][string]$Log,
    [string]$Out
)
$ErrorActionPreference = 'Stop'
# Open shared: a just-stopped (or still running) app can hold the log open.
$fs = [IO.File]::Open((Resolve-Path $Log), 'Open', 'Read', 'ReadWrite')
try { $reader = New-Object IO.StreamReader($fs); $text = $reader.ReadToEnd() }
finally { $fs.Dispose() }
# A redirected stdout can still carry ANSI colour codes; strip them first.
$lines = ($text -replace "\x1b\[[0-9;]*m", '') -split "`r?`n" | Where-Object { $_ }
$known = @('gdelt', 'noaa', 'ioda', 'wikipedia', 'crime', 'ucdp', 'bluesky', 'telegram')
# The init-failure log lines name sources in prose, not by origin.
$initNames = @{ 'noaa' = 'noaa'; 'ioda' = 'ioda'; 'bluesky' = 'bluesky'; 'telegram' = 'telegram';
    'ucdp' = 'ucdp'; 'city crime' = 'crime'; 'wikipedia' = 'wikipedia' }
$stats = @{}
function Get-Stat([string]$name) {
    if (-not $stats.ContainsKey($name)) {
        $stats[$name] = [ordered]@{ ok = 0; records = 0; failed = 0; partial = 0; last = $null
            error = $null; off = $false; initFailed = $false }
    }
    $stats[$name]
}
function Format-Err([string]$e) {
    if ($e.Length -gt 140) { $e = $e.Substring(0, 140) + '...' }
    $e
}
foreach ($k in $known) { $null = Get-Stat $k }
$cycleLines = 0
$first = '?'; $last = '?'
foreach ($line in $lines) {
    if ($line -match '^\d{4}-\d\d-\d\dT') {
        $last = $line.Substring(0, [Math]::Min(19, $line.Length))
        if ($first -eq '?') { $first = $last }
    }
    if ($line -match 'global_signal_desktop::ingest: (noaa|ioda|bluesky|telegram|ucdp|city crime|wikipedia) source init failed') {
        $s = Get-Stat $initNames[$matches[1]]
        $s.initFailed = $true
        if ($line -match 'error=(.*)$') { $s.error = Format-Err $matches[1] }
        continue
    }
    if ($line -match 'global_signal_desktop::ingest: live source off') {
        if ($line -match 'origin="([^"]+)"') {
            $s = Get-Stat $matches[1]
            $s.off = $true
            if (-not $s.error -and $line -match 'reason=(.*)$') { $s.error = Format-Err $matches[1] }
        }
        continue
    }
    if ($line -notmatch 'global_signal_desktop::ingest: (live|gdelt) (cycle ok|fetch failed)') { continue }
    $cycleLines++
    $kind = $matches[2]
    $src = 'gdelt'
    if ($line -match 'origin="([^"]+)"') { $src = $matches[1] }
    $s = Get-Stat $src
    $s.last = $line.Substring(0, 19)
    if ($kind -eq 'cycle ok') {
        $s.ok++
        if ($line -match 'records=(\d+)') { $s.records += [int]$matches[1] }
        # A cycle can succeed while part of it fails: GDELT's DOC leg
        # ("partial: DOC: ...") or some crime cities, Wikipedia days, or
        # Telegram channels ("partial: 1/4 cities failed"). Both log it at the
        # end of the line as detail=...
        if ($line -match 'partial: (.*)$') {
            $s.partial++
            $s.error = Format-Err $matches[1]
        }
    } else {
        $s.failed++
        if ($line -match '(error|detail)=(.*)$') { $s.error = Format-Err $matches[2] }
    }
}
function Get-State($s) {
    if ($s.initFailed) { return 'init-failed' }
    if ($s.ok -gt 0) { if ($s.partial -gt 0) { return 'partial' } else { return 'ok' } }
    if ($s.failed -gt 0) { return 'failed' }
    if ($s.off) { return 'off' }
    'no-cycle'
}
$md = @("# Live run summary", "", "Log: $Log", "Span: $first to $last UTC", "",
    "Records are fetched counts before storage dedup; a re-read dump counts again.", "",
    "| Source | State | OK cycles | Partial | Records fetched | Failures | Last seen | Last error |",
    "|---|---|---:|---:|---:|---:|---|---|")
$order = @($known) + @($stats.Keys | Where-Object { $known -notcontains $_ } | Sort-Object)
$bad = 0
foreach ($k in $order) {
    $s = $stats[$k]
    $state = Get-State $s
    if ($state -eq 'init-failed' -or $state -eq 'failed') { $bad++ }
    $err = if ($s.error) { $s.error -replace '\|', '/' } else { '' }
    $md += "| $k | $state | $($s.ok) | $($s.partial) | $($s.records) | $($s.failed) | $($s.last) | $err |"
}
if ($cycleLines -eq 0) {
    $md += @("", "No ingest cycle line found: was RUST_LOG=info set and the app online?")
    if ($bad -eq 0) { $bad = 1 }
}
$report = $md -join "`n"
$report
if ($Out) { [IO.File]::WriteAllText($Out, $report + "`n") }
exit $bad
