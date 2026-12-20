# Removes leftovers that are safe to drop. Prints every action first.
#
#   powershell -ExecutionPolicy Bypass -File scripts/cleanup.ps1               # local only
#   powershell -ExecutionPolicy Bypass -File scripts/cleanup.ps1 -Remote       # also delete remote branches
#   powershell -ExecutionPolicy Bypass -File scripts/cleanup.ps1 -DryRun       # show, change nothing
#   powershell -ExecutionPolicy Bypass -File scripts/cleanup.ps1 -IncludeEmpty # also drop worktrees with no commits
#
# Local: agent worktrees under .claude/worktrees whose branch is fully merged
# into main (clean ones only, and not ones still sitting at main's tip, which
# are usually fresh and in use; -IncludeEmpty removes those too), and local
# branches fully merged into main that no remaining worktree has checked out.
# Remote (-Remote): origin/dependabot/* branches with no open pull request;
# skipped entirely if the fetch or the gh PR lookup fails.
# Nothing unmerged, dirty, or with an open PR is touched. -DryRun runs no
# command that changes state (no prune, fetch, remove, or delete).
# Exit code: the number of failed git/gh commands (0 = clean run).

param([switch]$Remote, [switch]$DryRun, [switch]$IncludeEmpty)

$ErrorActionPreference = 'Continue'
$root = Split-Path -Parent $PSScriptRoot
Set-Location $root
$repo = 'arcTanMyAngle/global_unrest'
$script:failed = 0

function Invoke-Step([string]$what, [scriptblock]$do) {
    Write-Host "-> $what"
    if ($DryRun) { return $true }
    $global:LASTEXITCODE = 0
    & $do | Out-Host
    if ($LASTEXITCODE -ne 0) {
        $script:failed++
        Write-Host "   FAILED ($LASTEXITCODE): $what"
        return $false
    }
    return $true
}

if ($DryRun) { git worktree prune --dry-run } else { git worktree prune }
if ($LASTEXITCODE -ne 0) { $script:failed++; Write-Host '   FAILED: git worktree prune' }

$mainTip = git rev-parse main
$merged = @(git branch --merged main --format '%(refname:short)') | Where-Object { $_ -ne 'main' }

# Worktrees: porcelain output is blocks of "worktree <path>" / "branch refs/heads/<b>".
# $busy collects every branch still checked out in a worktree that stays.
$busy = @{}
$wt = $null
foreach ($line in (git worktree list --porcelain)) {
    if ($line -like 'worktree *') { $wt = $line.Substring(9); continue }
    if ($line -notlike 'branch refs/heads/*' -or -not $wt) { continue }
    $b = $line.Substring(18)
    if ($wt -notmatch '\.claude/worktrees/') { $busy[$b] = $true; continue }
    $dirty = git -C $wt status --porcelain
    $empty = (git rev-parse $b) -eq $mainTip
    if ($dirty) {
        $why = 'dirty'
    } elseif ($merged -notcontains $b) {
        $why = 'not merged'
    } elseif ($empty -and -not $IncludeEmpty) {
        $why = 'no commits beyond main; -IncludeEmpty removes it'
    } else {
        $why = $null
    }
    if ($why) {
        Write-Host "   keep worktree $wt ($b): $why"
        $busy[$b] = $true
    } elseif (-not (Invoke-Step "remove merged worktree $wt ($b)" { git worktree remove $wt })) {
        $busy[$b] = $true
    }
}

foreach ($b in $merged) {
    if ($busy.ContainsKey($b)) {
        Write-Host "   keep local branch $b (checked out in a worktree)"
    } else {
        [void](Invoke-Step "delete merged local branch $b" { git branch -d $b })
    }
}

if ($Remote) {
    $ok = $true
    if ($DryRun) {
        Write-Host '   (dry run: no fetch, using the current remote-tracking refs)'
    } else {
        git fetch --prune origin | Out-Null
        if ($LASTEXITCODE -ne 0) {
            $script:failed++; $ok = $false
            Write-Host '   FAILED: git fetch --prune origin; skipping remote cleanup'
        }
    }
    if ($ok) {
        $open = $null
        if (Get-Command gh -ErrorAction SilentlyContinue) {
            $global:LASTEXITCODE = 0
            $open = @(gh pr list --repo $repo --state open --limit 1000 --json headRefName --jq '.[].headRefName')
            if ($LASTEXITCODE -ne 0) { $open = $null }
        }
        if ($null -eq $open) {
            $script:failed++
            Write-Host '   FAILED: gh pr list (missing, not signed in, or offline); skipping remote cleanup'
        } else {
            foreach ($rb in (git branch -r --format '%(refname:short)' | Where-Object { $_ -like 'origin/dependabot/*' })) {
                $name = $rb.Substring(7)
                if ($open -contains $name) {
                    Write-Host "   keep $rb (open PR)"
                } else {
                    [void](Invoke-Step "delete remote branch $name (no open PR)" { git push origin --delete $name })
                }
            }
        }
    }
}

if ($script:failed) { Write-Host "cleanup done, $($script:failed) command(s) failed" } else { Write-Host 'cleanup done' }
exit $script:failed
