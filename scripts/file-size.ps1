# Fails when a Rust source file's non-test code grows past the limit.
#
#   pwsh -File scripts/file-size.ps1            # check (gates.ps1 step `size`, CI)
#   pwsh -File scripts/file-size.ps1 -Report    # list every file's non-test line count
#
# Non-test lines are the lines above a file's first top-level `#[cfg(test)]`
# (column 0). Files under tests/ or benches/ and test_support.rs are test-only
# and skipped. A file listed in scripts/file-size-allow.txt as `<path> <max>`
# may exceed the limit up to <max> but no further: shrink it and lower or drop
# its entry, never raise one to make a change fit. Split the file instead.
# Exit code: number of violations (0 = clean).

param([int]$Limit = 1200, [switch]$Report)

$root = Split-Path -Parent $PSScriptRoot
Set-Location $root

$allow = @{}
$allowFile = Join-Path $PSScriptRoot 'file-size-allow.txt'
if (Test-Path $allowFile) {
    foreach ($line in Get-Content $allowFile) {
        $t = $line.Trim()
        if (-not $t -or $t.StartsWith('#')) { continue }
        $parts = $t -split '\s+'
        $allow[$parts[0]] = [int]$parts[1]
    }
}

$bad = 0
$rows = @()
foreach ($f in (git ls-files '*.rs')) {
    if ($f -match '(^|/)(tests|benches)/' -or $f -match '(^|/)test_support\.rs$') { continue }
    $n = 0
    foreach ($line in [IO.File]::ReadLines((Join-Path $root $f))) {
        if ($line.StartsWith('#[cfg(test)]')) { break }
        $n++
    }
    $rows += [pscustomobject]@{ Lines = $n; File = $f }
    $max = if ($allow.ContainsKey($f)) { $allow[$f] } else { $Limit }
    if ($n -gt $max) {
        $why = if ($allow.ContainsKey($f)) { "allow-list ceiling $max" } else { "limit $Limit" }
        Write-Host "FAIL $f has $n non-test lines ($why); split it"
        $bad++
    }
}
foreach ($k in $allow.Keys) {
    $r = $rows | Where-Object File -eq $k
    if (-not $r) { Write-Host "stale allow-list entry (no such file): $k"; $bad++ }
    elseif ($r.Lines -le $Limit) { Write-Host "stale allow-list entry (now under $Limit, remove it): $k"; $bad++ }
}
if ($Report) { $rows | Sort-Object Lines -Descending | Format-Table -AutoSize | Out-Host }
if ($bad -eq 0) { Write-Host "file sizes OK (non-test limit $Limit)" }
exit $bad
