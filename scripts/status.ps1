# One-screen project status for a human or an agent starting a session:
# working tree, last gate run, signing, open PRs/issues, and the last CI run.
# Cheap on purpose -- reads cached gate results instead of building.
#
#   powershell -ExecutionPolicy Bypass -File scripts/status.ps1

$ErrorActionPreference = 'Continue'
$root = Split-Path -Parent $PSScriptRoot
Set-Location $root
$repo = 'arcTanMyAngle/global_unrest'

$branch = git rev-parse --abbrev-ref HEAD
$ahead = git rev-list --count '@{u}..HEAD' 2>$null
$porcelain = @(git status --porcelain)
$mod = @($porcelain | Where-Object { $_ -notmatch '^\?\?' }).Count
$new = @($porcelain | Where-Object { $_ -match '^\?\?' }).Count
Write-Host "branch    $branch  (ahead of upstream: $ahead)  modified: $mod  untracked: $new"

$version = (Select-String -Path Cargo.toml -Pattern '^version = "(.*)"' | Select-Object -First 1).Matches[0].Groups[1].Value
$tags = @(git tag --list 'v*')
Write-Host "version   $version  tags: $(if ($tags) { $tags -join ',' } else { 'none' })"

$sign = git config --get commit.gpgsign
$fmt = git config --get gpg.format
$key = git config --get user.signingkey
if (-not $sign) { $sign = 'unset' }
if (-not $fmt) { $fmt = 'unset' }
Write-Host ("signing   gpgsign={0} format={1} key={2}" -f $sign, $fmt, $(if ($key) { 'set' } else { 'unset' }))

# Identical copy of gates.ps1's Get-TreeState; change both together.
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

function Format-Age([TimeSpan]$t) {
    if ($t.TotalHours -lt 1) { '{0}m' -f [int][Math]::Floor($t.TotalMinutes) }
    elseif ($t.TotalHours -lt 48) { '{0}h' -f [int][Math]::Floor($t.TotalHours) }
    else { '{0}d' -f [int][Math]::Floor($t.TotalDays) }
}

$summary = 'target\gates\summary.json'
if (Test-Path $summary) {
    # Assign before filtering: Windows PowerShell 5.1 emits a JSON array as one
    # pipeline object. Only entries with a string Step are real steps.
    $raw = Get-Content $summary -Raw | ConvertFrom-Json
    $r = @($raw | Where-Object { $_.Step -is [string] })
    $now = (Get-Date).ToUniversalTime()
    $cur = Get-TreeState
    $fails = @(); $stale = @(); $oldest = $now; $undated = $false
    foreach ($o in $r) {
        if ($o.Status -eq 'FAIL') { $fails += $o.Step }
        # PowerShell 7 parses ISO strings into DateTime; 5.1 leaves a string.
        # Results written before At/Head existed have no age or tree.
        $at = $null
        if ($o.At -is [datetime]) { $at = $o.At.ToUniversalTime() }
        elseif ($o.At) {
            $at = [datetime]::Parse($o.At, [Globalization.CultureInfo]::InvariantCulture,
                [Globalization.DateTimeStyles]'AssumeUniversal,AdjustToUniversal')
        }
        if ($null -eq $at) { $undated = $true } elseif ($at -lt $oldest) { $oldest = $at }
        if ($o.Head -ne $cur.Head -or "$($o.Tree)" -ne $cur.Tree) {
            $stale += [pscustomobject]@{ Step = $o.Step; Key = "$($o.Head)|$($o.Tree)"; Head = $o.Head; Tree = "$($o.Tree)"; At = $at }
        }
    }
    $age = if ($undated) { 'unknown' } else { "$(Format-Age ($now - $oldest)) ago" }
    $line = 'gates     {0}/{1} passed, oldest {2}' -f ($r.Count - $fails.Count), $r.Count, $age
    if ($fails) { $line += "; FAILED: $($fails -join ',')" }
    # One clause per earlier tree, e.g. "matrix stale (957d4ff+dirty:1a2b3c4, 3d ago)".
    # A dirty tree carries its fingerprint so two different dirty trees on the
    # same HEAD do not print identical labels.
    foreach ($g in ($stale | Group-Object Key)) {
        $steps = ($g.Group | ForEach-Object Step) -join ','
        $first = ($g.Group | Sort-Object At | Select-Object -First 1).At
        $o = $g.Group[0]
        if (-not $o.Head) { $line += "; $steps stale (no tree recorded)" }
        else {
            $label = if ($o.Tree) { "$($o.Head):$($o.Tree)" } else { "$($o.Head)" }
            $line += '; {0} stale ({1}, {2} ago)' -f $steps, $label, (Format-Age ($now - $first))
        }
    }
    Write-Host $line
} else {
    Write-Host 'gates     never run (scripts/gates.ps1)'
}

# Prints one formatted line per item of a gh --json list, "  none" for an
# empty list, and "  gh unavailable" when gh fails (offline, not signed in).
# Assign before enumerating: Windows PowerShell 5.1 emits a JSON array as one
# pipeline object, so piping ConvertFrom-Json straight into ForEach-Object
# formats the whole array at once ("#System.Object[] System.Object[]").
function Show-GhList([string]$Label, [string[]]$GhArgs, [scriptblock]$Format) {
    Write-Host $Label
    $out = & gh @GhArgs 2>$null
    if ($LASTEXITCODE -ne 0) { Write-Host '  gh unavailable'; return }
    $items = ($out -join "`n") | ConvertFrom-Json
    $n = 0
    foreach ($i in $items) { Write-Host ('  ' + (& $Format $i)); $n++ }
    if ($n -eq 0) { Write-Host '  none' }
}

if (Get-Command gh -ErrorAction SilentlyContinue) {
    Show-GhList 'open PRs:' @('pr', 'list', '--repo', $repo, '--state', 'open', '--limit', '20', '--json', 'number,title') {
        param($i) '#{0} {1}' -f $i.number, $i.title }
    Show-GhList 'open issues:' @('issue', 'list', '--repo', $repo, '--state', 'open', '--limit', '20', '--json', 'number,title') {
        param($i) '#{0} {1}' -f $i.number, $i.title }
    Show-GhList 'last CI on main:' @('run', 'list', '--repo', $repo, '--workflow', 'CI', '--branch', 'main', '--limit', '1', '--json', 'conclusion,displayTitle,createdAt') {
        param($i) '{0}  {1}  {2}' -f $i.conclusion, $i.createdAt, $i.displayTitle }
} else {
    Write-Host 'gh        not installed; PRs, issues and CI not shown'
}
