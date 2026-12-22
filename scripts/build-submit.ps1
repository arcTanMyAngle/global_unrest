# Queue a cargo job for the shared serial builder (scripts/build-queue.ps1)
# instead of running cargo yourself. Starts the builder if it isn't running.
#
#   powershell -ExecutionPolicy Bypass -File scripts/build-submit.ps1 -Kind check -Wait
#   powershell -ExecutionPolicy Bypass -File scripts/build-submit.ps1 -Kind build -Wait   # exe -> <worktree>\target\les-out\
#   powershell -ExecutionPolicy Bypass -File scripts/build-submit.ps1 -Kind quick -Wait   # gates.ps1 -Quick
#   powershell -ExecutionPolicy Bypass -File scripts/build-submit.ps1 -Kind matrix        # gates.ps1 -Matrix, don't wait
#
# -Wait blocks until the job's done record appears, prints its status and log
# tail, and exits with the job's exit code (124 on timeout). A newer job of
# the same kind for the same worktree supersedes an older one still pending.
param(
    [Parameter(Mandatory = $true)][ValidateSet('check', 'build', 'quick', 'matrix')][string]$Kind,
    [string]$Worktree,
    [string]$Package,
    [string]$Features,
    [switch]$Wait,
    [int]$TimeoutMinutes = 60,
    [switch]$NoStart,   # tests only: don't auto-start the builder
    [switch]$DryRun,    # an auto-started builder logs commands instead of running them
    [string]$QueueDir   # tests only: an isolated queue
)
$ErrorActionPreference = 'Stop'

if (-not $Worktree) {
    $Worktree = git rev-parse --show-toplevel 2>$null
    if (-not $Worktree) { throw 'build-submit: not inside a git checkout; pass -Worktree' }
}
$Worktree = [IO.Path]::GetFullPath($Worktree).TrimEnd('\')
$common = git -C $Worktree rev-parse --path-format=absolute --git-common-dir 2>$null
if (-not $common) { throw "build-submit: $Worktree is not a git checkout" }
$main = [IO.Path]::GetFullPath((Split-Path -Parent $common))
if (-not $QueueDir) { $QueueDir = Join-Path $main 'target\queue' }
$QueueDir = [IO.Path]::GetFullPath($QueueDir)
$pending = Join-Path $QueueDir 'pending'
$done = Join-Path $QueueDir 'done'
New-Item -ItemType Directory -Force $pending, $done | Out-Null

# Same mutex naming as build-queue.ps1.
$defaultQueue = [IO.Path]::GetFullPath((Join-Path $main 'target\queue'))
$mutexName = if ($QueueDir -ieq $defaultQueue) { 'Global\les-build-queue' }
    else { 'Global\les-build-queue-' + ([BitConverter]::ToString([Security.Cryptography.SHA1]::Create().ComputeHash([Text.Encoding]::UTF8.GetBytes($QueueDir.ToLowerInvariant())))).Replace('-', '').Substring(0, 12) }
function Test-MutexHeld {
    $m = New-Object Threading.Mutex($false, $mutexName)
    try {
        $got = $false
        try { $got = $m.WaitOne(0) } catch [Threading.AbandonedMutexException] { $got = $true }
        if ($got) { $m.ReleaseMutex(); return $false }
        return $true
    } finally { $m.Dispose() }
}
# Prefer the main checkout's server so every worktree runs the same one.
$server = Join-Path $main 'scripts\build-queue.ps1'
if (-not (Test-Path $server)) { $server = Join-Path $PSScriptRoot 'build-queue.ps1' }
function Start-Server {
    if ($NoStart -or (Test-MutexHeld)) { return }
    $a = @{ Serve = $true; Detach = $true; QueueDir = $QueueDir; DryRun = $DryRun }
    & $server @a | Out-Null
}

# Sortable id: names sort FIFO.
$now = (Get-Date).ToUniversalTime()
$id = '{0}-{1}-{2}' -f $now.ToString('yyyyMMddTHHmmssfff'), $Kind, ([guid]::NewGuid().ToString('N').Substring(0, 6))
$job = [ordered]@{ id = $id; kind = $Kind; worktree = $Worktree; submitted = $now.ToString('o') }
if ($Package) { $job.package = $Package }
if ($Features) { $job.features = $Features }
$final = Join-Path $pending "$id.json"
$tmp = "$final.tmp"   # the server reads *.json only
[IO.File]::WriteAllText($tmp, ($job | ConvertTo-Json), (New-Object Text.UTF8Encoding($false)))
Move-Item -LiteralPath $tmp -Destination $final
Start-Server
Write-Output "build-submit: queued $id"

if (-not $Wait) { return }
$record = Join-Path $done "$id.json"
$deadline = (Get-Date).AddMinutes($TimeoutMinutes)
$lastKick = Get-Date
while (-not (Test-Path -LiteralPath $record)) {
    if ((Get-Date) -gt $deadline) { Write-Output "build-submit: timed out after $TimeoutMinutes min; job $id still queued or running"; exit 124 }
    if (((Get-Date) - $lastKick).TotalSeconds -ge 30) { Start-Server; $lastKick = Get-Date }   # builder died or idled out
    Start-Sleep -Seconds 3
}
$r = Get-Content -Raw -LiteralPath $record | ConvertFrom-Json
if ($r.headline) { Write-Output "build-submit: FAILED: $($r.headline)" }
Write-Output ("build-submit: {0}  {1}  exit {2}  {3}s  log {4}" -f $r.id, $r.status, $r.exit, $r.seconds, $r.log)
$r.tail | ForEach-Object { Write-Output "  $_" }
exit ([int]$r.exit)
