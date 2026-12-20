# Builds the desktop app in release mode and creates "Live Earth Signals"
# shortcuts on the Desktop and in the Start Menu, so the app starts with a
# double-click and no terminal. Windows only.
#
#   powershell -ExecutionPolicy Bypass -File scripts/install-shortcut.ps1
#   powershell -ExecutionPolicy Bypass -File scripts/install-shortcut.ps1 -NoBuild
#   powershell -ExecutionPolicy Bypass -File scripts/install-shortcut.ps1 -Uninstall
#
# The shortcuts point at the release exe inside this checkout's cargo target
# directory, so a later `cargo build --release -p global-signal-desktop` is
# picked up automatically. Their working directory is the repository root,
# which is where the app reads `.env`, `.env.local` and `telegram.session`.
# Logs go to %LOCALAPPDATA%\LiveEarthSignals\live-earth-signals\data\logs\desktop.log
# (or $LES_DATA_DIR\logs) when the app runs without a console.

param(
    [switch]$NoBuild,
    [switch]$Uninstall
)

$ErrorActionPreference = 'Stop'
$root = Split-Path -Parent $PSScriptRoot
$name = 'Live Earth Signals'
$links = @(
    (Join-Path ([Environment]::GetFolderPath('Desktop')) "$name.lnk"),
    (Join-Path ([Environment]::GetFolderPath('Programs')) "$name.lnk")
)

if ($Uninstall) {
    foreach ($link in $links) {
        if (Test-Path $link) { Remove-Item $link; Write-Host "removed $link" }
    }
    return
}

Push-Location $root
try {
    if (-not $NoBuild) {
        cargo build --release -p global-signal-desktop
        if ($LASTEXITCODE -ne 0) { throw "cargo build failed (exit $LASTEXITCODE)" }
    }
    # Respect CARGO_TARGET_DIR / .cargo/config.toml instead of assuming .\target.
    $targetDir = (cargo metadata --format-version 1 --no-deps | ConvertFrom-Json).target_directory
} finally {
    Pop-Location
}

$exe = Join-Path $targetDir 'release\global-signal-desktop.exe'
if (-not (Test-Path $exe)) { throw "$exe not found; run without -NoBuild" }

$shell = New-Object -ComObject WScript.Shell
foreach ($link in $links) {
    $lnk = $shell.CreateShortcut($link)
    $lnk.TargetPath = $exe
    $lnk.WorkingDirectory = $root
    $lnk.IconLocation = "$exe,0"
    $lnk.Description = 'Live Earth Signals - media attention, events, alerts, and chatter on one map'
    $lnk.Save()
    Write-Host "created $link"
}
