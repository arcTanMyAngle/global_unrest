---
name: run
description: Launch the Live Earth Signals desktop app (live data) and visually verify it on this Windows machine — window screenshot and scripted clicks included. Use when asked to run, demo, screenshot, or confirm the app works.
---

# Running the desktop app

```powershell
cd c:\Users\bornt\Desktop\whats_overhead\live-earth-signals
cargo run -p global-signal-desktop
```

The desktop is live-data-only: it never loads synthetic fixtures. Live
updates start by default; set `LES_ONLINE=0` to start with polling paused.
An empty database waits for live records rather than falling back to
synthetic data.

Env overrides: `LES_DATA_DIR`, `RUST_LOG` (e.g. `info`), `WGPU_BACKEND`
(dx12/vulkan/gl) for driver issues. See `docs/DEVELOPMENT.md` for the full
desktop env table (`LES_ONLINE`, `LES_RETENTION_DAYS`, per-source knobs).
Reset all state: delete `%LOCALAPPDATA%\LiveEarthSignals\live-earth-signals\data`.

## Verify graceful degradation headlessly (no clicks)

The network-kill path is verifiable without synthetic input: start online and
point GDELT at a dead port, then confirm the app logs a degraded state instead
of failing.

```powershell
$env:LES_ONLINE = "1"
$env:LES_GDELT_DOC_ENDPOINT = "http://127.0.0.1:9/api/v2/doc/doc"
$env:LES_GDELT_EVENTS_URL   = "http://127.0.0.1:9/gdeltv2/lastupdate.txt"
$env:RUST_LOG = "info"
# launch as below, Start-Sleep 8, then grep the stdout log:
#   expect WARN "gdelt fetch failed; degraded … retry_in_s=…"
```

Success (real GDELT reachable) would instead log `gdelt cycle ok records=…`.

## Headless launch with captured logs

For a bounded live check, use the script instead of the manual recipe below:

```powershell
powershell -ExecutionPolicy Bypass -File scripts/smoke.ps1 -Minutes 2   # 1-3, -NoBuild to skip the build
```

It runs the debug app against a throwaway `LES_DATA_DIR` under
`target/smoke/<timestamp>` (never the real database), closes the window
gracefully at the deadline (force-stop only after 15 s), prints
`shutdown: clean|forced|crashed(code)`, then the `live-report.ps1` table.
Nonzero exit = failed sources, plus 100 for a crash or forced stop.

`tracing_subscriber::fmt()` writes to stdout, not stderr — redirecting only
stderr captures an empty file and looks exactly like an app that started but
never ingested. Redirect both. (With no stdout at all — a shortcut or
Explorer launch of the release exe — logs go to
`%LOCALAPPDATA%\LiveEarthSignals\live-earth-signals\data\logs\desktop.log`
instead.)

```powershell
$env:RUST_LOG = "info"
$env:LES_DATA_DIR = "$env:TEMP\les_smoke_data"   # keep the real database out of it
$proc = Start-Process -FilePath ".\target\debug\global-signal-desktop.exe" `
  -WorkingDirectory (Get-Location) -PassThru `
  -RedirectStandardOutput "$env:TEMP\les_app_out.log" `
  -RedirectStandardError  "$env:TEMP\les_app_err.log"
Start-Sleep -Seconds 14   # startup + first live ingest cycles
# check: $proc.HasExited, Get-Content $env:TEMP\les_app_out.log -Tail 30
```

Expected startup logs (RUST_LOG=info): basemap tessellated (~10.6k vertices)
and the first per-source ingest-cycle lines as each live source fetches. With
`LES_ONLINE=0` the app opens with polling paused.

## Screenshot / click verification (this machine: 2560×1600, DPI-scaled)

Hard-won gotchas — follow exactly:

1. `FindWindow($null, "Live Earth Signals")` **fails** from PowerShell
   (null-string marshaling). Get the handle via
   `(Get-Process -Id $proc.Id).MainWindowHandle`.
2. Call `SetProcessDPIAware()` (user32 via Add-Type) **before any** Win32
   capture/cursor call, or coordinates are DPI-virtualized and captures come
   out clipped/scaled.
3. Capture the **full screen** (2560×1600) with
   `System.Drawing.Graphics::CopyFromScreen`, save PNG to the scratchpad
   dir, then Read the PNG to inspect.
4. Simulate clicks with `SetCursorPos(x, y)` (physical px) +
   `mouse_event(0x0002)` / `mouse_event(0x0004)` in the same DPI-aware
   process; `SetForegroundWindow(handle)` first, small sleeps between steps.
5. Stop when done: `$proc.CloseMainWindow(); $proc.WaitForExit(15000)` for
   a graceful exit, and only if that returns false
   `Stop-Process -Id $proc.Id -Force -Confirm:$false`.

Additional lessons from past verification sessions:

6. The eframe window can open **small and offset**, not maximized —
   `[Win32]::ShowWindow($h, 3)` (SW_SHOWMAXIMIZED) first, take a fresh
   screenshot, and only then compute click coordinates. Never reuse
   coordinates from a previous launch.
7. `SetForegroundWindow` is blocked by Windows focus-stealing prevention
   when another app is active. Working recipe: `ShowWindow($h, 6)`
   (minimize), then wrap `SetForegroundWindow` + `ShowWindow($h, 3)` in an
   Alt keypress (`keybd_event(0x12, 0, 0/2, …)`). **Verify** with
   `GetForegroundWindow() -eq $h` immediately before every synthetic click
   and before every screenshot — otherwise clicks land in whatever the user
   has open.
8. **If foreground keeps being stolen, the user is actively using the
   machine — stop sending input immediately** and fall back to the headless
   E2E test for verification.
9. Each PowerShell tool invocation is a fresh process: `Add-Type` for the
   Win32 helpers must be re-run in every call (types don't persist).

A good end-to-end check: open the Settings and About pages from the left
sidebar (Map, Timeline, Daily Events, Media, Settings, About) to confirm
per-source state and attribution render, then go back to Map. Click a marker
(e.g. near Nairobi) and confirm a small popup over the point lists its source
and outlet domains; then click empty map beside a hotspot and confirm the
right-hand inspector fills with the country name, separate "Media attention" /
"Event data" sections, the score bars (attention / unrest / spike /
combined), location confidence, top themes, and headlines.
