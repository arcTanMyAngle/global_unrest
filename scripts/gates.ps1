# Runs the CLAUDE.md quality gates and prints a compact PASS/FAIL table.
# Full output of each step goes to target/gates/<step>.log; only the last
# lines of a failing step are echoed, so an agent reading the result spends
# a few hundred tokens instead of tens of thousands.
#
#   powershell -ExecutionPolicy Bypass -File scripts/gates.ps1            # full set
#   powershell -ExecutionPolicy Bypass -File scripts/gates.ps1 -Quick     # size, fmt, clippy, workspace tests
#   powershell -ExecutionPolicy Bypass -File scripts/gates.ps1 -Only clippy,test
#   powershell -ExecutionPolicy Bypass -File scripts/gates.ps1 -Matrix    # adds the no-default-features union
#   powershell -ExecutionPolicy Bypass -File scripts/gates.ps1 -Strict    # one cargo run per source crate, as CI does
#   powershell -ExecutionPolicy Bypass -File scripts/gates.ps1 -List      # print the commands, run nothing
#   powershell -ExecutionPolicy Bypass -File scripts/gates.ps1 -Doc       # also run doc tests (slow; none exist today)
#
# Speed (see scripts/install-build-tools.ps1):
# - cargo-nextest, when installed, runs the tests (per-test parallel across
#   binaries). nextest skips doc tests; the workspace has none today and a
#   `cargo test --doc` pass rebuilds everything (~9 min), so it is opt-in: -Doc.
# - The nine source `--features live` suites run as ONE cargo invocation by
#   default (one build, one link pass). Feature unification across those crates
#   can hide a crate that only compiles alongside another; CI runs them one by
#   one, and -Strict does too.
# - cargo-deny needs no compile, so it runs in a background job alongside.
# - fmt runs first; if it fails the run stops (-NoFailFast to continue).
#
# Exit code is the number of failed steps (0 = green).

param(
    [switch]$Quick,
    [switch]$Matrix,
    [switch]$Strict,
    [switch]$List,
    [switch]$NoFailFast,
    [switch]$Doc,
    [string[]]$Only,
    [int]$TailLines = 25
)

$ErrorActionPreference = 'Continue'
$root = Split-Path -Parent $PSScriptRoot
Set-Location $root
$logDir = Join-Path $root 'target\gates'
New-Item -ItemType Directory -Force $logDir | Out-Null

$nextest = [bool](Get-Command cargo-nextest -ErrorAction SilentlyContinue)
function TestCmd([string]$sel) {
    if ($nextest) { "cargo nextest run $sel --no-fail-fast --status-level fail --final-status-level fail" }
    else { "cargo test $sel" }
}

$union = 'workers/acled-live,ucdp-live,crime-live,global-signal-desktop/wikipedia-live,noaa-live,ioda-live,bluesky-live,telegram-live,gkg-live,global-signal-desktop/gdelt-doc-live,global-signal-desktop/gemini-live,global-signal-desktop/media-live,global-signal-desktop/video-embed,global-signal-desktop/tiles-live'
$liveCrates = [ordered]@{
    'acled' = 'source-acled'; 'ucdp' = 'source-ucdp'; 'crime' = 'source-crime'
    'wikipedia' = 'source-wikipedia'; 'noaa' = 'source-noaa'; 'ioda' = 'source-ioda'
    'bluesky' = 'source-bluesky'; 'digest' = 'daily-digest'; 'media' = 'media-search'
}

$steps = [ordered]@{
    'size'   = 'powershell -NoProfile -ExecutionPolicy Bypass -File scripts/file-size.ps1'
    'fmt'    = 'cargo fmt --all --check'
    'clippy' = 'cargo clippy --workspace --all-targets -- -D warnings'
    'test'   = TestCmd '--workspace'
}
if ($nextest -and $Doc) { $steps['doctest'] = 'cargo test --workspace --doc' }
if ($Strict) {
    foreach ($k in $liveCrates.Keys) { $steps[$k] = TestCmd "-p $($liveCrates[$k]) --features live" }
} else {
    $pkgs = ($liveCrates.Values | ForEach-Object { "-p $_" }) -join ' '
    $feats = ($liveCrates.Values | ForEach-Object { "$_/live" }) -join ','
    $steps['sources'] = TestCmd "$pkgs --features $feats"
}
$steps['deny'] = 'cargo deny --all-features check'
if ($Matrix) {
    $steps['matrix'] = TestCmd "-p global-signal-desktop -p workers --no-default-features --features `"$union`""
}

if ($Quick) { $Only = @('size', 'fmt', 'clippy', 'test', 'doctest') }
if ($Only) {
    $Only = @($Only | ForEach-Object { $_ -split ',' } | ForEach-Object { $_.Trim() } | Where-Object { $_ })
    # Old per-source names map onto the combined step unless -Strict.
    if (-not $Strict) { $Only = @($Only | ForEach-Object { if ($liveCrates.Contains($_)) { 'sources' } else { $_ } } | Select-Object -Unique) }
    $keep = [ordered]@{}
    foreach ($k in $Only) {
        if ($steps.Contains($k)) { $keep[$k] = $steps[$k] }
        elseif ($k -ne 'doctest') { Write-Host "unknown step: $k" }
    }
    $steps = $keep
    if ($steps.Count -eq 0) { Write-Host 'no valid steps selected'; exit 1 }
}

if ($List) { foreach ($k in $steps.Keys) { Write-Host ("{0,-10} {1}" -f $k, $steps[$k]) }; exit 0 }

function Get-TestCounts([string]$log) {
    $p = 0; $f = 0
    foreach ($m in (Select-String -Path $log -Pattern 'test result: \w+\. (\d+) passed; (\d+) failed')) {
        $p += [int]$m.Matches[0].Groups[1].Value; $f += [int]$m.Matches[0].Groups[2].Value
    }
    foreach ($m in (Select-String -Path $log -Pattern 'Summary \[.*?\]\s+(\d+) tests? run: (\d+) passed(?:.*?(\d+) failed)?')) {
        $p += [int]$m.Matches[0].Groups[2].Value
        if ($m.Matches[0].Groups[3].Success) { $f += [int]$m.Matches[0].Groups[3].Value }
    }
    "$p passed, $f failed"
}

# The tree a result was produced from: HEAD plus, when the working tree is
# dirty, a fingerprint of `git diff HEAD` and the untracked files, so a later
# edit to an already-dirty tree still reads as a different tree. status.ps1
# keeps an identical copy of this function; change both together.
function Get-TreeState {
    $head = git rev-parse --short HEAD 2>$null
    if (-not $head) { return @{ Head = 'unknown'; Tree = '' } }
    if (@(git status --porcelain).Count -eq 0) { return @{ Head = "$head"; Tree = '' } }
    $diff = cmd /c 'git diff HEAD --binary 2>nul | git hash-object --stdin'
    $untracked = @(git -c core.quotepath=off ls-files -o --exclude-standard)
    $hashes = if ($untracked.Count) { @($untracked | git hash-object --stdin-paths 2>$null) } else { @() }
    $text = "$diff`n$($untracked -join "`n")`n$($hashes -join "`n")"
    $sha = [Security.Cryptography.SHA1]::Create().ComputeHash([Text.Encoding]::UTF8.GetBytes($text))
    @{ Head = "$head+dirty"; Tree = (-join ($sha[0..3] | ForEach-Object { $_.ToString('x2') })).Substring(0, 7) }
}
# Taken once, before any step runs: it names the tree the builds saw.
$tree = Get-TreeState

# cargo-deny reads metadata only, so it overlaps with the builds.
$denyJob = $null
if ($steps.Contains('deny')) {
    $denyLog = Join-Path $logDir 'deny.log'
    $denyJob = Start-Job -ScriptBlock {
        param($dir, $log)
        Set-Location $dir
        $sw = [Diagnostics.Stopwatch]::StartNew()
        cmd /c "cargo deny --all-features check > `"$log`" 2>&1"
        @{ Code = $LASTEXITCODE; Secs = [int]$sw.Elapsed.TotalSeconds }
    } -ArgumentList $root, $denyLog
}

$results = @()
function Add-Result($name, $code, $secs, $log) {
    $status = if ($code -eq 0) { 'PASS' } else { 'FAIL' }
    $summary = if ($name -in @('size', 'fmt', 'clippy', 'deny')) { '' } else { Get-TestCounts $log }
    $script:results += [pscustomobject]@{
        Step = $name; Status = $status; Secs = $secs; Tests = $summary
        At = (Get-Date).ToUniversalTime().ToString('yyyy-MM-ddTHH:mm:ssZ', [Globalization.CultureInfo]::InvariantCulture); Head = $tree.Head; Tree = $tree.Tree
    }
    Write-Host ("{0,-10} {1}  {2,5}s  {3}" -f $name, $status, $secs, $summary)
    if ($code -ne 0) {
        Write-Host "---- last $TailLines lines of $log"
        Get-Content $log -Tail $TailLines | ForEach-Object { Write-Host "    $_" }
    }
}

$stop = $false
foreach ($name in $steps.Keys) {
    if ($name -eq 'deny') { continue }
    if ($stop) { break }
    $log = Join-Path $logDir "$name.log"
    $sw = [System.Diagnostics.Stopwatch]::StartNew()
    cmd /c "$($steps[$name]) > `"$log`" 2>&1"
    $code = $LASTEXITCODE
    Add-Result $name $code ([int]$sw.Elapsed.TotalSeconds) $log
    if ($name -eq 'fmt' -and $code -ne 0 -and -not $NoFailFast) {
        Write-Host 'fmt failed: run `cargo fmt --all` and re-run (stopping early; -NoFailFast to continue)'
        $stop = $true
    }
}

if ($denyJob) {
    $d = Receive-Job $denyJob -Wait -AutoRemoveJob
    Add-Result 'deny' $d.Code $d.Secs (Join-Path $logDir 'deny.log')
}

$fails = @($results | Where-Object Status -eq 'FAIL').Count
# Merge into the last summary so a partial run (-Only/-Quick) updates just its steps.
$sumPath = Join-Path $logDir 'summary.json'
$merged = [ordered]@{}
# Assign first: Windows PowerShell 5.1's ConvertFrom-Json emits a JSON array as
# ONE pipeline object, so `@(... | ConvertFrom-Json)` nests it and each run
# wrapped the old file one level deeper. Entries without a string Step (that
# nesting, or a hand-edited file) are dropped, which also repairs an old file.
if (Test-Path $sumPath) {
    $prev = Get-Content $sumPath -Raw | ConvertFrom-Json
    foreach ($o in $prev) { if ($o.Step -is [string]) { $merged[$o.Step] = $o } }
}
foreach ($o in $results) { $merged[$o.Step] = $o }
ConvertTo-Json @($merged.Values) | Set-Content -Encoding utf8 $sumPath
Write-Host ("gates: {0}/{1} passed; logs in target\gates{2}" -f ($results.Count - $fails), $results.Count, $(if ($nextest) { ' (nextest)' } else { '' }))
exit $fails
