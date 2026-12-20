# Prepares a release locally: bumps workspace.package.version, closes the
# CHANGELOG Unreleased section under the new heading, refreshes footer links,
# runs the quick gates, and makes a signed commit and signed tag. It never
# pushes -- it prints the push commands for you to run.
#
#   powershell -ExecutionPolicy Bypass -File scripts/release.ps1 -Version 1.0.0 -Title "Finished: live-data desktop, services, and sources"
#   powershell -ExecutionPolicy Bypass -File scripts/release.ps1 -Version 1.0.0 -Title "..." -DryRun
#   ... -Unsigned   plain commit and annotated tag, for a repo without signing
#                   (main's ruleset does not require signatures)
#
# Preconditions it checks: on main, clean tree, signing configured, tag unused,
# Unreleased section non-empty, version line and [Unreleased] footer link
# present. -DryRun prints the planned edits and changes nothing. Both edits
# are computed in memory before either file is written; after the first write,
# any failure prints the exact restore command. release.yml's validate-tag job
# re-checks the version and heading on the pushed tag.
#
# Native commands that write progress to stderr (cargo does even on success)
# must never have their stderr redirected with PowerShell's 2>: under
# $ErrorActionPreference = 'Stop' that turns the first stderr line into a
# terminating NativeCommandError. Redirect inside cmd /c instead.

param(
    [Parameter(Mandatory)][ValidatePattern('^\d+\.\d+\.\d+$')][string]$Version,
    [Parameter(Mandatory)][string]$Title,
    [switch]$DryRun,
    [switch]$Unsigned
)

$ErrorActionPreference = 'Stop'
$root = Split-Path -Parent $PSScriptRoot
Set-Location $root
$repo = 'https://github.com/arcTanMyAngle/global_unrest'
$tag = "v$Version"
$restore = 'git checkout HEAD -- Cargo.toml Cargo.lock CHANGELOG.md'
$cargoPath = Join-Path $root 'Cargo.toml'
$changelogPath = Join-Path $root 'CHANGELOG.md'

function Fail([string]$m) { Write-Host "release: $m"; exit 1 }
function FailRestore([string]$m) {
    Write-Host "release: $m"
    Write-Host "release: to undo the release edits run: $restore"
    exit 1
}

if ((git rev-parse --abbrev-ref HEAD) -ne 'main') { Fail 'not on main' }
if (git status --porcelain) { Fail 'working tree not clean; commit or stash first' }
if (-not $Unsigned -and (git config --get commit.gpgsign) -ne 'true') { Fail 'signing not configured; run scripts/setup-signing.ps1, or pass -Unsigned' }
$signFlag = if ($Unsigned) { @() } else { @('-S') }
$tagFlag = if ($Unsigned) { '-a' } else { '-s' }
if (git tag --list $tag) { Fail "tag $tag already exists" }

# Plan every edit in memory first.
$changelog = [IO.File]::ReadAllText($changelogPath)
$m = [regex]::Match($changelog, '(?s)## \[Unreleased\]\s*(.*?)\n## \[')
if (-not $m.Success -or -not $m.Groups[1].Value.Trim()) { Fail 'CHANGELOG Unreleased section is empty' }
$prev = [regex]::Match($changelog, '\n## \[(\d+\.\d+\.\d+)\]').Groups[1].Value
$date = Get-Date -Format 'yyyy-MM-dd'
$dash = [char]0x2014   # em dash, kept out of the source so PowerShell 5.1 parses this file

$cargo = [IO.File]::ReadAllText($cargoPath)
$versionRe = [regex]'(?m)^version = "(\d+\.\d+\.\d+)"'
$vm = $versionRe.Match($cargo)
if (-not $vm.Success) { Fail 'no `version = "x.y.z"` line found in Cargo.toml' }
if ($vm.Groups[1].Value -eq $Version) { Fail "Cargo.toml is already at $Version" }
$newVersionLine = "version = `"$Version`""
$newCargo = $versionRe.Replace($cargo, $newVersionLine, 1)

$footerRe = [regex]'(?m)^\[Unreleased\]: .*$'
if (-not $footerRe.IsMatch($changelog)) { Fail 'no "[Unreleased]: " footer link found in CHANGELOG.md' }
$heading = "## [$Version] $dash $date $dash $Title"
$footer = "[Unreleased]: $repo/compare/$tag...HEAD`n[$Version]: $repo/releases/tag/$tag"
$newChangelog = $changelog.Replace('## [Unreleased]', "## [Unreleased]`n`n$heading")
$newChangelog = $footerRe.Replace($newChangelog, $footer, 1)

Write-Host "release $tag ($date) -- previous heading $prev"
Write-Host "  Cargo.toml:   $($vm.Value) -> $newVersionLine"
Write-Host "  CHANGELOG.md: $heading"
foreach ($line in $footer -split "`n") { Write-Host "  footer:       $line" }
if ($DryRun) { Write-Host 'dry run: no changes'; exit 0 }

# 1. Version
[IO.File]::WriteAllText($cargoPath, $newCargo)
cmd /c "cargo update --workspace --offline 2>nul"
if ($LASTEXITCODE -ne 0) {
    Write-Host 'release: offline cargo update failed; retrying online'
    cmd /c "cargo update --workspace"
    if ($LASTEXITCODE -ne 0) { FailRestore 'cargo update failed' }
}

# 2. CHANGELOG heading + footer links
try { [IO.File]::WriteAllText($changelogPath, $newChangelog) }
catch { FailRestore "could not write CHANGELOG.md: $($_.Exception.Message)" }

# 3. Gates
powershell -ExecutionPolicy Bypass -File (Join-Path $PSScriptRoot 'gates.ps1') -Quick
if ($LASTEXITCODE -ne 0) { FailRestore 'gates failed; release edits left in the working tree for you to inspect' }

# 4. Signed commit + tag
git add Cargo.toml Cargo.lock CHANGELOG.md
if ($LASTEXITCODE -ne 0) { FailRestore 'git add failed' }
git commit @signFlag -m "Release $tag"
if ($LASTEXITCODE -ne 0) { FailRestore 'git commit failed; nothing was committed' }
git tag $tagFlag $tag -m "$tag $dash $Title"
if ($LASTEXITCODE -ne 0) { Fail "release commit made but tagging failed; retry with: git tag $tagFlag $tag -m `"$tag $dash $Title`"" }
Write-Host "Done locally. To publish:"
Write-Host "  git push origin main"
Write-Host "  git push origin $tag"
