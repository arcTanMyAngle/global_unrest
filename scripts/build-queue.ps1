# One serial cargo builder for every agent session and worktree on this machine.
#
# Sessions never run cargo themselves: they drop a job file with
# scripts/build-submit.ps1 and this server runs the jobs one at a time, at
# BelowNormal priority, on one shared target dir (<main>\target\shared), so
# dependencies compile once instead of once per worktree.
#
#   powershell -ExecutionPolicy Bypass -File scripts/build-queue.ps1 -Serve           # run in this console
#   powershell -ExecutionPolicy Bypass -File scripts/build-queue.ps1 -Serve -Detach   # hidden, returns at once
#   powershell -ExecutionPolicy Bypass -File scripts/build-queue.ps1 -Status          # pending/running/last 5 done
#   ... -Serve -DryRun   # log each job's command lines, run nothing
#
# Queue: <main>\target\queue\{pending,running,done,logs}, where <main> is the
# main checkout (parent of `git rev-parse --git-common-dir`), so every worktree
# shares one queue. Job kinds: check | build | quick | matrix.
# Before each job the server waits while free RAM < 4 GB, commit > 85 % or the
# disk holding the target dir has < 60 GB free, and trims target\shared when it
# passes 40 GB. It exits after -IdleMinutes with nothing to do.
param(
    [switch]$Serve,
    [switch]$Detach,
    [switch]$Status,
    [switch]$DryRun,
    [int]$Jobs = 8,
    [int]$IdleMinutes = 20,
    [double]$MinFreeRamGB = 4,
    [double]$MaxCommitPct = 85,
    [double]$MinDiskGB = 60,
    [double]$MaxTargetGB = 40,
    [int]$GuardPollSeconds = 30,
    [string]$QueueDir   # tests only: an isolated queue (gets its own mutex)
)
$ErrorActionPreference = 'Stop'

function Get-MainCheckout {
    $common = git -C $PSScriptRoot rev-parse --path-format=absolute --git-common-dir 2>$null
    if (-not $common) { throw "build-queue: not inside a git checkout ($PSScriptRoot)" }
    [IO.Path]::GetFullPath((Split-Path -Parent $common))
}
$main = Get-MainCheckout
if (-not $QueueDir) { $QueueDir = Join-Path $main 'target\queue' }
$QueueDir = [IO.Path]::GetFullPath($QueueDir)
$defaultQueue = [IO.Path]::GetFullPath((Join-Path $main 'target\queue'))
$mutexName = if ($QueueDir -ieq $defaultQueue) { 'Global\les-build-queue' }
    else { 'Global\les-build-queue-' + ([BitConverter]::ToString([Security.Cryptography.SHA1]::Create().ComputeHash([Text.Encoding]::UTF8.GetBytes($QueueDir.ToLowerInvariant())))).Replace('-', '').Substring(0, 12) }
$shared = Join-Path $main 'target\shared'
$dirs = @{}
foreach ($d in 'pending', 'running', 'done', 'logs') {
    $dirs[$d] = Join-Path $QueueDir $d
    New-Item -ItemType Directory -Force $dirs[$d] | Out-Null
}
$serverLog = Join-Path $QueueDir 'server.log'

function Test-MutexHeld([string]$name) {
    $m = New-Object Threading.Mutex($false, $name)
    try {
        $got = $false
        try { $got = $m.WaitOne(0) } catch [Threading.AbandonedMutexException] { $got = $true }
        if ($got) { $m.ReleaseMutex(); return $false }
        return $true
    } finally { $m.Dispose() }
}

function Write-JsonAtomic([string]$path, $obj) {
    $tmp = "$path.tmp"
    [IO.File]::WriteAllText($tmp, ($obj | ConvertTo-Json -Depth 5), (New-Object Text.UTF8Encoding($false)))
    Move-Item -LiteralPath $tmp -Destination $path -Force
}
function Read-Job([string]$path) { Get-Content -Raw -LiteralPath $path | ConvertFrom-Json }
function Get-Leaf([string]$p) { if ($p) { Split-Path -Leaf $p } else { '?' } }

if ($Status) {
    $state = if (Test-MutexHeld $mutexName) { 'serving' } else { 'not running' }
    Write-Output "build-queue: $state  (queue $QueueDir)"
    foreach ($f in @(Get-ChildItem $dirs.pending -Filter *.json | Sort-Object Name)) {
        $j = Read-Job $f.FullName
        Write-Output ("pending  {0}  {1,-6} {2}  submitted {3}" -f $j.id, $j.kind, (Get-Leaf $j.worktree), $j.submitted)
    }
    foreach ($f in @(Get-ChildItem $dirs.running -Filter *.json)) {
        $j = Read-Job $f.FullName
        Write-Output ("running  {0}  {1,-6} {2}  started {3}" -f $j.id, $j.kind, (Get-Leaf $j.worktree), $j.started)
    }
    foreach ($f in @(Get-ChildItem $dirs.done -Filter *.json | Sort-Object LastWriteTime -Descending | Select-Object -First 5)) {
        $j = Read-Job $f.FullName
        Write-Output ("done     {0}  {1,-6} {2}  {3} exit {4} {5}s" -f $j.id, $j.kind, (Get-Leaf $j.worktree), $j.status, $j.exit, $j.seconds)
    }
    return
}

if (-not $Serve) { Write-Output 'build-queue: pass -Serve, -Serve -Detach or -Status'; return }

if ($Detach) {
    $a = @('-NoProfile', '-ExecutionPolicy', 'Bypass', '-File', "`"$PSCommandPath`"", '-Serve',
        '-Jobs', $Jobs, '-IdleMinutes', $IdleMinutes, '-MinFreeRamGB', $MinFreeRamGB,
        '-MaxCommitPct', $MaxCommitPct, '-MinDiskGB', $MinDiskGB, '-MaxTargetGB', $MaxTargetGB,
        '-GuardPollSeconds', $GuardPollSeconds, '-QueueDir', "`"$QueueDir`"")
    if ($DryRun) { $a += '-DryRun' }
    Start-Process powershell -WindowStyle Hidden -ArgumentList $a | Out-Null
    Write-Output "build-queue: detached; log in $serverLog"
    return
}

# ---- server ---------------------------------------------------------------
$mutex = New-Object Threading.Mutex($false, $mutexName)
$owned = $false
try { $owned = $mutex.WaitOne(0) } catch [Threading.AbandonedMutexException] { $owned = $true }
if (-not $owned) { $mutex.Dispose(); Write-Output 'build-queue: already serving'; exit 0 }

function Log([string]$msg) {
    $line = '{0}  {1}' -f (Get-Date -Format 'yyyy-MM-dd HH:mm:ss'), $msg
    Add-Content -LiteralPath $serverLog -Value $line -Encoding utf8
    Write-Host $line   # not Write-Output: Log runs inside functions that return values
}

try { (Get-Process -Id $PID).PriorityClass = 'BelowNormal' } catch { }
# Children inherit the environment; BelowNormal is inherited too, and set
# explicitly on each child below.
$env:CARGO_TARGET_DIR = $shared
$env:CARGO_BUILD_JOBS = "$Jobs"
$env:CARGO_TERM_COLOR = 'never'
Log "serving pid $PID  queue $QueueDir  target $shared  jobs $Jobs$(if ($DryRun) { '  DRY RUN' })"

# A job left in running/ means a previous server died mid-job.
foreach ($f in @(Get-ChildItem $dirs.running -Filter *.json)) {
    $j = Read-Job $f.FullName
    $j | Add-Member -Force status 'interrupted'; $j | Add-Member -Force exit -1; $j | Add-Member -Force seconds 0
    Write-JsonAtomic (Join-Path $dirs.done $f.Name) $j
    Remove-Item -LiteralPath $f.FullName
    Log "job $($j.id): marked interrupted (left over in running/)"
}

function Get-Health {
    $os = Get-CimInstance Win32_OperatingSystem
    $drive = New-Object IO.DriveInfo ([IO.Path]::GetPathRoot($main))
    [pscustomobject]@{
        FreeRamGB = [math]::Round($os.FreePhysicalMemory / 1MB, 1)
        CommitPct = [math]::Round(100 * ($os.TotalVirtualMemorySize - $os.FreeVirtualMemory) / $os.TotalVirtualMemorySize, 1)
        DiskGB    = [math]::Round($drive.AvailableFreeSpace / 1GB, 1)
        Drive     = $drive.Name
    }
}
function Wait-Healthy {
    while ($true) {
        $h = Get-Health
        $why = @()
        if ($h.FreeRamGB -lt $MinFreeRamGB) { $why += "free RAM $($h.FreeRamGB) GB < $MinFreeRamGB" }
        if ($h.CommitPct -gt $MaxCommitPct) { $why += "commit $($h.CommitPct)% > $MaxCommitPct%" }
        if ($h.DiskGB -lt $MinDiskGB) { $why += "$($h.Drive) free $($h.DiskGB) GB < $MinDiskGB" }
        if (-not $why) { return $h }
        Log ("waiting: " + ($why -join '; '))
        Start-Sleep -Seconds $GuardPollSeconds
    }
}
function Get-DirGB([string]$p) {
    if (-not (Test-Path $p)) { return 0 }
    $sum = (Get-ChildItem -LiteralPath $p -Recurse -File -Force -ErrorAction SilentlyContinue | Measure-Object Length -Sum).Sum
    [math]::Round([double]$sum / 1GB, 1)
}
function Limit-Target {
    $gb = Get-DirGB $shared
    if ($gb -le $MaxTargetGB) { return }
    $inc = @(Get-ChildItem -LiteralPath $shared -Directory -ErrorAction SilentlyContinue |
        ForEach-Object { Join-Path $_.FullName 'incremental' } | Where-Object { Test-Path $_ })
    Log "target\shared is $gb GB > $MaxTargetGB GB; removing $($inc.Count) incremental dir(s)"
    if (-not $DryRun) { $inc | ForEach-Object { Remove-Item -LiteralPath $_ -Recurse -Force -ErrorAction SilentlyContinue } }
    $gb = Get-DirGB $shared
    if ($gb -le $MaxTargetGB) { Log "target\shared now $gb GB"; return }
    Log "target\shared still $gb GB; cargo clean on the shared dir"
    if (-not $DryRun) { cmd /c "cd /d `"$main`" && cargo clean --target-dir `"$shared`" >nul 2>&1" }
    Remove-Item -LiteralPath $lastWorktreeFile -ErrorAction SilentlyContinue
}

# Cargo names a workspace member's artifacts the same whichever worktree builds
# it, and its mtime fingerprint then looks fresh, so worktree B silently links
# worktree A's crates (docs/ENGINEERING_NOTES.md). Third-party deps are safe to
# share; workspace members are not. So whenever the job's worktree differs from
# the previous job's, clean every member first (dev and release profiles).
$lastWorktreeFile = Join-Path $QueueDir 'last-worktree.txt'
function Get-SwitchCommands($job) {
    $last = if (Test-Path -LiteralPath $lastWorktreeFile) { (Get-Content -Raw -LiteralPath $lastWorktreeFile).Trim() } else { '' }
    if (-not $last -or $last -ieq $job.worktree) { return @() }
    $json = cmd /c "cd /d `"$($job.worktree)`" && cargo metadata --no-deps --format-version 1 2>nul"
    $names = @(($json -join "`n" | ConvertFrom-Json).packages | ForEach-Object { $_.name })
    if (-not $names) { throw 'cargo metadata listed no workspace members' }
    $sel = ($names | ForEach-Object { "-p $_" }) -join ' '
    "# worktree changed from $last; cleaning $($names.Count) workspace members"
    "cargo clean $sel"
    "cargo clean --release $sel"
}

function Get-Commands($job) {
    $wt = $job.worktree
    $sel = if ($job.package) { "-p $($job.package)" } else { '--workspace' }
    $feat = if ($job.features) { " --features `"$($job.features)`"" } else { '' }
    $gates = "powershell -NoProfile -ExecutionPolicy Bypass -File `"$wt\scripts\gates.ps1`""
    switch ($job.kind) {
        'check'  { @("cargo check $sel --all-targets$feat") }
        'build'  {
            $pkg = if ($job.package) { $job.package } else { 'global-signal-desktop' }
            @("cargo build -p $pkg --release$feat")
        }
        'quick'  { @("$gates -Quick") }
        'matrix' { @("$gates -Matrix") }
        default  { throw "unknown kind '$($job.kind)'" }
    }
}

function Invoke-Job($job, [string]$log) {
    $cmds = Get-Commands $job
    "job $($job.id)  kind $($job.kind)  worktree $($job.worktree)" | Set-Content -LiteralPath $log -Encoding utf8
    "CARGO_TARGET_DIR=$shared  CARGO_BUILD_JOBS=$Jobs  priority BelowNormal" | Add-Content -LiteralPath $log -Encoding utf8
    if (-not (Test-Path -LiteralPath $job.worktree)) { "worktree not found" | Add-Content $log; return 2 }
    $cmds = @(Get-SwitchCommands $job) + $cmds
    # Recorded before running: a half-finished job has still written this worktree's crates.
    if (-not $DryRun) { Set-Content -LiteralPath $lastWorktreeFile -Value $job.worktree -Encoding utf8 }
    foreach ($c in $cmds) {
        "> $c" | Add-Content -LiteralPath $log -Encoding utf8
        if ($DryRun -or $c.StartsWith('#')) { continue }
        $p = Start-Process cmd -ArgumentList "/c `"$c >> `"$log`" 2>&1`"" -WorkingDirectory $job.worktree -NoNewWindow -PassThru
        $null = $p.Handle   # keeps ExitCode readable after exit
        try { $p.PriorityClass = 'BelowNormal' } catch { }
        $p.WaitForExit()
        if ($p.ExitCode -ne 0) { return $p.ExitCode }
    }
    if ($job.kind -eq 'build') {
        $pkg = if ($job.package) { $job.package } else { 'global-signal-desktop' }
        $exe = Join-Path $shared "release\$pkg.exe"
        $out = Join-Path $job.worktree 'target\les-out'
        "> copy $exe -> $out\" | Add-Content -LiteralPath $log -Encoding utf8
        if (-not $DryRun) {
            New-Item -ItemType Directory -Force $out | Out-Null
            Copy-Item -LiteralPath $exe -Destination $out -Force
        }
    }
    return 0
}

# One-line headline for a failed job: scripts/experimental/npu-summarize.py tries exact
# regexes (rustc errors, panics, failed tests) and only then a small local
# model on the NPU (~9 s, "[npu] ..."). Runs after cargo has exited, only if
# the venv exists, under a 60 s cap; any error just means no headline.
function Get-Headline([string]$log) {
    try {
        $py = Join-Path $main 'target\npu\venv\Scripts\python.exe'
        $script = Join-Path $PSScriptRoot 'experimental\npu-summarize.py'
        if (-not (Test-Path $py) -or -not (Test-Path $script) -or -not (Test-Path -LiteralPath $log)) { return '' }
        $out = Join-Path $QueueDir 'headline.out'
        $p = Start-Process $py -ArgumentList "`"$script`" `"$log`"" -NoNewWindow -PassThru `
            -RedirectStandardOutput $out -RedirectStandardError "$out.err"
        try { $p.PriorityClass = 'BelowNormal' } catch { }
        if (-not $p.WaitForExit(60000)) { try { $p.Kill() } catch { }; return '' }
        $line = @(Get-Content -LiteralPath $out -ErrorAction SilentlyContinue | Where-Object { $_.Trim() }) | Select-Object -First 1
        if ($line) { return ([string]$line).Trim() } else { return '' }
    } catch { return '' }
}

function Complete-Job($job, [string]$name, [string]$state, [int]$code, [double]$secs, [string]$log, [string]$headline = '') {
    $tail = if ($log -and (Test-Path -LiteralPath $log)) { @(Get-Content -LiteralPath $log -Tail 30 | ForEach-Object { [string]$_ }) } else { @() }
    $job | Add-Member -Force status $state
    $job | Add-Member -Force exit $code
    $job | Add-Member -Force seconds ([int]$secs)
    $job | Add-Member -Force finished ((Get-Date).ToUniversalTime().ToString('o'))
    $job | Add-Member -Force log $log
    $job | Add-Member -Force tail $tail
    if ($headline) { $job | Add-Member -Force headline $headline }
    Write-JsonAtomic (Join-Path $dirs.done $name) $job
}

$idleSince = Get-Date
try {
    while ($true) {
        $pending = @(Get-ChildItem $dirs.pending -Filter *.json | Sort-Object Name)
        if (-not $pending) {
            if (((Get-Date) - $idleSince).TotalMinutes -ge $IdleMinutes) { Log "idle $IdleMinutes min; exiting"; break }
            Start-Sleep -Seconds 5
            continue
        }
        $f = $pending[0]
        try { $job = Read-Job $f.FullName } catch { Start-Sleep -Seconds 1; continue }
        $newer = @($pending | Select-Object -Skip 1 | Where-Object {
            try { $o = Read-Job $_.FullName; $o.kind -eq $job.kind -and $o.worktree -ieq $job.worktree } catch { $false }
        })
        if ($newer) {
            Complete-Job $job $f.Name 'superseded' 0 0 $null
            Remove-Item -LiteralPath $f.FullName
            Log "job $($job.id): superseded by $($newer[-1].BaseName)"
            continue
        }
        $h = Wait-Healthy
        Limit-Target
        $running = Join-Path $dirs.running $f.Name
        Move-Item -LiteralPath $f.FullName -Destination $running
        $job | Add-Member -Force started ((Get-Date).ToUniversalTime().ToString('o'))
        Write-JsonAtomic $running $job
        $log = Join-Path $dirs.logs "$($job.id).log"
        Log "job $($job.id): $($job.kind) $($job.worktree)  (RAM $($h.FreeRamGB) GB free, commit $($h.CommitPct)%, disk $($h.DiskGB) GB)"
        $sw = [Diagnostics.Stopwatch]::StartNew()
        try { $code = Invoke-Job $job $log } catch { "server error: $($_.Exception.Message)" | Add-Content -LiteralPath $log; $code = 3 }
        $outcome = if ($DryRun) { 'dryrun' } elseif ($code -eq 0) { 'ok' } else { 'fail' }
        $secs = $sw.Elapsed.TotalSeconds
        $headline = if ($outcome -eq 'fail') { Get-Headline $log } else { '' }
        Complete-Job $job $f.Name $outcome $code $secs $log $headline
        Remove-Item -LiteralPath $running -ErrorAction SilentlyContinue
        Log "job $($job.id): $outcome exit $code in $([int]$secs)s$(if ($headline) { "  -- $headline" })"
        $idleSince = Get-Date
    }
} finally {
    $mutex.ReleaseMutex(); $mutex.Dispose()
}
# A job submitted while this server was deciding to exit would be stranded.
if (@(Get-ChildItem $dirs.pending -Filter *.json).Count) {
    Log 'jobs arrived while exiting; relaunching'
    $a = @{ Serve = $true; Detach = $true; DryRun = $DryRun; Jobs = $Jobs; IdleMinutes = $IdleMinutes
        MinFreeRamGB = $MinFreeRamGB; MaxCommitPct = $MaxCommitPct; MinDiskGB = $MinDiskGB
        MaxTargetGB = $MaxTargetGB; GuardPollSeconds = $GuardPollSeconds; QueueDir = $QueueDir }
    & $PSCommandPath @a
}
