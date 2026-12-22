# Watch GitHub Actions runs to completion with no agent attached, then raise
# a Windows toast and write a one-line-per-run summary.
#
#   powershell -ExecutionPolicy Bypass -File scripts/watch-runs.ps1            # every queued/in-progress run
#   powershell -ExecutionPolicy Bypass -File scripts/watch-runs.ps1 -RunId 123 # just these
#   ... -Detach   # start itself hidden in the background and return at once
#
# `gh run watch` polls the API (no model, no tokens). The summary lands in
# target/watch/last.txt so an agent or a person can read one small file later.
param(
    [string]$RunId,   # comma-separated; a string so it survives -File/-Detach
    [int]$Interval = 60,
    [switch]$Detach
)
$ErrorActionPreference = 'Stop'
$root = Split-Path -Parent $PSScriptRoot
Set-Location $root

if ($Detach) {
    $args2 = @('-NoProfile', '-ExecutionPolicy', 'Bypass', '-File', $PSCommandPath, '-Interval', $Interval)
    if ($RunId) { $args2 += @('-RunId', $RunId) }
    Start-Process powershell -WindowStyle Hidden -ArgumentList $args2 | Out-Null
    Write-Output "watch-runs: detached; summary will be in target/watch/last.txt"
    return
}

$ids = @($RunId -split ',' | Where-Object { $_ } | ForEach-Object { $_.Trim() })
if (-not $ids) {
    $ids = gh run list --limit 20 --json databaseId,status `
        --jq '.[] | select(.status != "completed") | .databaseId'
}
if (-not $ids) { Write-Output 'watch-runs: nothing in progress'; return }

$out = Join-Path $root 'target/watch'
New-Item -ItemType Directory -Force $out | Out-Null
$lines = @()
foreach ($id in $ids) {
    # Exit code is ignored on purpose: the conclusion is read back below.
    gh run watch $id --interval $Interval *> $null
    $lines += gh run view $id --json workflowName,headBranch,conclusion,url `
        --jq '"\(.conclusion | ascii_upcase)  \(.workflowName) [\(.headBranch)]  \(.url)"'
}
$stamp = Get-Date -Format 'yyyy-MM-dd HH:mm'
($lines | ForEach-Object { "$stamp  $_" }) | Set-Content -Encoding utf8 (Join-Path $out 'last.txt')

$bad = @($lines | Where-Object { $_ -notmatch '^SUCCESS' }).Count
$title = if ($bad) { "GitHub runs: $bad not green" } else { 'GitHub runs: all green' }
try {
    [Windows.UI.Notifications.ToastNotificationManager, Windows.UI.Notifications, ContentType = WindowsRuntime] | Out-Null
    $xml = [Windows.UI.Notifications.ToastNotificationManager]::GetTemplateContent(
        [Windows.UI.Notifications.ToastTemplateType]::ToastText02)
    $t = $xml.GetElementsByTagName('text')
    $t.Item(0).AppendChild($xml.CreateTextNode($title)) | Out-Null
    $t.Item(1).AppendChild($xml.CreateTextNode((($lines | ForEach-Object { ($_ -split '  ')[0..1] -join ' ' }) -join "`n"))) | Out-Null
    $appId = '{1AC14E77-02E7-4E5D-B744-2EB1AE5198B7}\WindowsPowerShell\v1.0\powershell.exe'
    [Windows.UI.Notifications.ToastNotificationManager]::CreateToastNotifier($appId).Show(
        [Windows.UI.Notifications.ToastNotification]::new($xml))
} catch {
    Write-Output "watch-runs: toast unavailable ($($_.Exception.Message))"
}
$lines
