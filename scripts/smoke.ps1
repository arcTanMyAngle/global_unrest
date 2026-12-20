# Bounded live smoke run of the desktop app, then a per-source report.
# Builds the debug desktop, runs it for -Minutes against a throwaway data dir
# (never the real database), closes its window like a person would, and only
# force-stops it if it has not exited 15 s later. Then runs live-report.ps1.
#
#   powershell -ExecutionPolicy Bypass -File scripts/smoke.ps1              # 2 minutes
#   powershell -ExecutionPolicy Bypass -File scripts/smoke.ps1 -Minutes 1 -NoBuild
#
# Everything lands in -OutDir (default target/smoke/<UTC timestamp>):
# build.log, stdout.log, stderr.log, report.md, and data/ (the run's
# LES_DATA_DIR). Keys come from the environment, .env and .env.local in the
# repo root; keys saved through Settings live in the real data dir and are
# not seen.
#
# Output is a few status lines, a final shutdown line
# (shutdown: clean | forced | crashed(<code>)), and the report table.
# Exit code: live-report's count of failed sources, plus 100 if the app
# exited early or had to be force-stopped; 200 if the build or setup failed.
param(
    [ValidateRange(1, 3)][int]$Minutes = 2,
    [string]$OutDir,
    [switch]$NoBuild
)
$ErrorActionPreference = 'Stop'
$root = Split-Path -Parent $PSScriptRoot
Set-Location $root
if (-not $OutDir) {
    $OutDir = Join-Path $root ('target\smoke\' + (Get-Date).ToUniversalTime().ToString('yyyyMMdd-HHmmss'))
}
$OutDir = [IO.Path]::GetFullPath($OutDir)
$dataDir = Join-Path $OutDir 'data'
if ((Test-Path $dataDir) -and @(Get-ChildItem -Force $dataDir).Count -gt 0) {
    Write-Host "smoke: $dataDir is not empty; pick a fresh -OutDir (the data dir must be throwaway)"
    exit 200
}
New-Item -ItemType Directory -Force $dataDir | Out-Null
$outLog = Join-Path $OutDir 'stdout.log'
$errLog = Join-Path $OutDir 'stderr.log'

# Native tools write progress to stderr; keep that from becoming a terminating error.
$ErrorActionPreference = 'Continue'
if (-not $NoBuild) {
    $buildLog = Join-Path $OutDir 'build.log'
    $sw = [Diagnostics.Stopwatch]::StartNew()
    # Through cmd so the log holds cargo's plain text, not PowerShell error records.
    cmd /c "cargo build -p global-signal-desktop > `"$buildLog`" 2>&1"
    $code = $LASTEXITCODE
    if ($code -ne 0) {
        Write-Host "build: FAIL (exit $code), last lines of $buildLog"
        Get-Content $buildLog -Tail 15 | ForEach-Object { Write-Host "  $_" }
        exit 200
    }
    Write-Host ("build: ok ({0:N0}s)" -f $sw.Elapsed.TotalSeconds)
}
$meta = cargo metadata --format-version 1 --no-deps 2>$null
if ($LASTEXITCODE -ne 0) { Write-Host 'smoke: cargo metadata failed'; exit 200 }
$targetDir = ($meta | Out-String | ConvertFrom-Json).target_directory
$exe = Join-Path $targetDir 'debug\global-signal-desktop.exe'
if (-not (Test-Path $exe)) { Write-Host "smoke: $exe not found (drop -NoBuild?)"; exit 200 }
$ErrorActionPreference = 'Stop'

# The child inherits these; restore ours afterwards in case of dot-sourcing.
$saved = @{ LES_DATA_DIR = $env:LES_DATA_DIR; RUST_LOG = $env:RUST_LOG }
$env:LES_DATA_DIR = $dataDir
$env:RUST_LOG = 'info'
try {
    $proc = Start-Process -FilePath $exe -WorkingDirectory $root -PassThru -NoNewWindow `
        -RedirectStandardOutput $outLog -RedirectStandardError $errLog
} finally {
    $env:LES_DATA_DIR = $saved.LES_DATA_DIR
    $env:RUST_LOG = $saved.RUST_LOG
}
# Windows PowerShell only reports ExitCode if the handle was opened while running.
$null = $proc.Handle
Write-Host "run: pid $($proc.Id) for $Minutes min, logs and data in $OutDir"

$deadline = (Get-Date).AddMinutes($Minutes)
while (-not $proc.HasExited -and (Get-Date) -lt $deadline) { Start-Sleep -Seconds 1 }

$penalty = 0
if ($proc.HasExited) {
    $shutdown = "crashed($($proc.ExitCode))"
    $penalty = 100
} else {
    $proc.Refresh()
    $asked = $proc.CloseMainWindow()
    if ($asked -and $proc.WaitForExit(15000)) {
        $shutdown = 'clean'
        if ($proc.ExitCode -ne 0) { $shutdown = "clean, exit $($proc.ExitCode)"; $penalty = 100 }
    } else {
        Stop-Process -Id $proc.Id -Force -Confirm:$false -ErrorAction SilentlyContinue
        $null = $proc.WaitForExit(5000)
        $shutdown = if ($asked) { 'forced (no exit 15 s after close)' } else { 'forced (no window to close)' }
        $penalty = 100
    }
}
Write-Host "shutdown: $shutdown"
if ($shutdown -like 'crashed*') {
    Get-Content $errLog -Tail 8 -ErrorAction SilentlyContinue | ForEach-Object { Write-Host "  $_" }
}

$report = Join-Path $OutDir 'report.md'
& (Join-Path $PSScriptRoot 'live-report.ps1') -Log $outLog -Out $report
$bad = $LASTEXITCODE
exit ($bad + $penalty)
