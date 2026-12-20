# Configures SSH commit signing for this repository, which main's branch
# protection requires. Run it yourself; it changes git config (this repo only)
# and, with -Register, adds the public key to your GitHub account as a
# signing key through gh.
#
#   powershell -ExecutionPolicy Bypass -File scripts/setup-signing.ps1
#   powershell -ExecutionPolicy Bypass -File scripts/setup-signing.ps1 -KeyPath ~\.ssh\id_ed25519.pub -Register
#
# No key yet? Create one first (you choose the passphrase):
#   ssh-keygen -t ed25519 -C "git signing"

param(
    [string]$KeyPath = (Join-Path $HOME '.ssh\id_ed25519.pub'),
    [switch]$Register
)

$ErrorActionPreference = 'Stop'
Set-Location (Split-Path -Parent $PSScriptRoot)

if (-not (Test-Path $KeyPath)) {
    Write-Host "No public key at $KeyPath. Create one with: ssh-keygen -t ed25519 -C `"git signing`""
    exit 1
}
$KeyPath = (Resolve-Path $KeyPath).Path

git config --local gpg.format ssh
git config --local user.signingkey $KeyPath
git config --local commit.gpgsign true
git config --local tag.gpgsign true
Write-Host "Signing configured for this repo with $KeyPath"

if ($Register) {
    gh ssh-key add $KeyPath --type signing --title "les signing $(hostname)"
} else {
    Write-Host 'Register it on GitHub as a *signing* key (once):'
    Write-Host "  gh ssh-key add `"$KeyPath`" --type signing --title `"les signing`""
}
Write-Host 'After your next commit, check:  git log -1 --format=%G?   (G = good signature; GitHub shows Verified)'
