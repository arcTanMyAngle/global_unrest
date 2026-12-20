# Installs prebuilt build-speed tools into ~/.cargo/bin from their official
# GitHub releases, verifying each archive's published SHA-256 first:
#   sccache       - compiler cache (dependency builds reused across feature sets)
#   cargo-nextest - faster, per-test-parallel test runner (used by gates.ps1)
# Needs gh (authenticated). Re-running is a no-op when versions match.
#
#   powershell -ExecutionPolicy Bypass -File scripts/install-build-tools.ps1
#   powershell -ExecutionPolicy Bypass -File scripts/install-build-tools.ps1 -Configure
#
# -Configure also writes ~/.cargo/config.toml (user-level, all projects on this
# machine; refuses to overwrite one it did not write):
#   build.rustc-wrapper = sccache   cc-rs uses it for C/C++ too, so bundled DuckDB
#                                   is compiled once and reused across worktrees
#   dev deps: debug = false         much smaller PDBs and faster links; workspace
#                                   crates keep full debug info
# The first build after configuring is a full rebuild (fingerprints change).

param(
    [string]$SccacheVersion = 'v0.21.0',
    [string]$NextestVersion = '0.9.154',
    [switch]$Configure
)

$ErrorActionPreference = 'Stop'
$bin = Join-Path $HOME '.cargo\bin'
$tmp = Join-Path ([IO.Path]::GetTempPath()) ("les-tools-" + [guid]::NewGuid())
New-Item -ItemType Directory -Force $tmp | Out-Null

function Install-Release([string]$repo, [string]$tag, [string]$asset, [string]$shaAsset, [string]$exe) {
    $have = Join-Path $bin $exe
    Write-Host "== $exe ($tag)"
    gh release download $tag --repo $repo --pattern $asset --pattern $shaAsset --dir $tmp --clobber
    if ($LASTEXITCODE -ne 0) { throw "download failed: $asset" }
    # A checksum file holds either one bare hash (sccache) or "<hash> *<file>"
    # lines for several archives (nextest): take the line naming this asset.
    $lines = @(Get-Content (Join-Path $tmp $shaAsset) | Where-Object { $_.Trim() })
    $line = $lines | Where-Object { $_ -match [regex]::Escape($asset) + '\s*$' } | Select-Object -First 1
    if (-not $line) { if ($lines.Count -eq 1) { $line = $lines[0] } else { throw "no checksum line for $asset" } }
    $expected = ($line.Trim() -split '\s+')[0].ToLower()
    $actual = (Get-FileHash (Join-Path $tmp $asset) -Algorithm SHA256).Hash.ToLower()
    if ($expected -ne $actual) { throw "checksum mismatch for $asset" }
    $out = Join-Path $tmp ($asset -replace '\.zip$', '')
    Expand-Archive (Join-Path $tmp $asset) -DestinationPath $out -Force
    $found = Get-ChildItem $out -Recurse -Filter $exe | Select-Object -First 1
    if (-not $found) { throw "$exe not found in $asset" }
    Copy-Item $found.FullName $have -Force
    Write-Host "   installed $have (sha256 ok)"
}

Install-Release 'mozilla/sccache' $SccacheVersion `
    "sccache-$SccacheVersion-x86_64-pc-windows-msvc.zip" `
    "sccache-$SccacheVersion-x86_64-pc-windows-msvc.zip.sha256" 'sccache.exe'

$nt = "cargo-nextest-$NextestVersion"
Install-Release 'nextest-rs/nextest' $nt `
    "$nt-x86_64-pc-windows-msvc.zip" `
    "$nt-x86_64-pc-windows-msvc.sha256" 'cargo-nextest.exe'

Remove-Item -Recurse -Force $tmp
& (Join-Path $bin 'sccache.exe') --version
& (Join-Path $bin 'cargo-nextest.exe') nextest --version

if ($Configure) {
    $cfgDir = Join-Path $HOME '.cargo'
    $cfg = Join-Path $cfgDir 'config.toml'
    $marker = '# written by live-earth-signals scripts/install-build-tools.ps1'
    if ((Test-Path $cfg) -and -not ((Get-Content $cfg -Raw) -like "*$marker*")) {
        Write-Host "$cfg exists and was not written by this script; leaving it alone."
    } else {
        $sc = (Join-Path $bin 'sccache.exe') -replace '\\', '/'
        @(
            $marker,
            '[build]',
            "rustc-wrapper = `"$sc`"",
            '',
            '[profile.dev.package."*"]',
            'debug = false'
        ) -join "`n" | Set-Content -Encoding ascii $cfg
        Write-Host "wrote $cfg"
        Get-Content $cfg
    }
}
