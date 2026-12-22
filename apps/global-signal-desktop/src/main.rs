//! Live Earth Signals — live-data-only desktop app.
//!
//! Media attention is an imperfect, biased proxy — not ground truth. The UI
//! keeps "media attention" and "event data" separated and shows score
//! components (M1: raw counts) rather than a single opaque number.

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod about;
mod app;
mod credentials;
mod daily_events;
mod digest;
mod how_to_read;
mod ingest;
mod map_view;
mod media;
mod media_page;
mod panels;
mod settings_screen;
mod sparkline;
mod style;
mod tiles;
mod timeline_strip;
mod ui_snapshot;
mod video;

use std::sync::Arc;

use tracing_subscriber::EnvFilter;

/// Window/taskbar icon. The exe's Explorer icon comes from the same artwork,
/// embedded by `build.rs`; both are produced by `scripts/generate-icon.ps1`.
const ICON_PNG: &[u8] = include_bytes!("../../../assets/icon/live-earth-signals.png");

fn main() -> eframe::Result {
    // Local development credentials/config remain in the gitignored `.env`.
    // Existing process environment variables win, so deployments can keep
    // injecting secrets without a file.
    let _ = dotenvy::dotenv();
    let _ = dotenvy::from_filename(".env.local");

    init_logging();
    // Keys saved from Settings → Set up keys load last, so the process
    // environment, `.env`, and `.env.local` all win. This file lives in the
    // per-user data directory, so a desktop-shortcut launch finds it too.
    credentials::load_into_env();
    // A GUI launch has nowhere to print a panic, so route it into the log too.
    let default_hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        tracing::error!("panic: {info}");
        default_hook(info);
    }));

    let mut viewport = egui::ViewportBuilder::default()
        .with_title("Live Earth Signals")
        .with_inner_size([1360.0, 860.0])
        .with_min_inner_size([900.0, 600.0]);
    match eframe::icon_data::from_png_bytes(ICON_PNG) {
        Ok(icon) => viewport = viewport.with_icon(Arc::new(icon)),
        Err(e) => tracing::warn!("window icon: {e}"),
    }
    let mut options = eframe::NativeOptions {
        viewport,
        ..Default::default()
    };
    prefer_low_gpu_memory(&mut options.wgpu_options);
    tracing::info!(version = env!("CARGO_PKG_VERSION"), "desktop starting");
    let result = eframe::run_native(
        "live-earth-signals",
        options,
        Box::new(|cc| match app::App::new(cc) {
            Ok(app) => Ok(Box::new(app)),
            // DuckDB allows one process per database file, so a second launch
            // cannot open the store. Say so in the window instead of exiting
            // with nothing on screen.
            Err(e) => match e.downcast_ref::<storage::StorageError>() {
                Some(storage::StorageError::Locked(path)) => {
                    tracing::warn!(db = %path.display(), "another copy is already running");
                    Ok(Box::new(AlreadyRunning))
                }
                _ => Err(e.into()),
            },
        }),
    );
    if let Err(e) = &result {
        tracing::error!("desktop exited with error: {e}");
    }
    result
}

/// Asks wgpu to allocate GPU memory for size, not speed. egui-wgpu leaves the
/// device on `MemoryHints::Performance`, which pre-reserves large blocks
/// (128 MB + 64 MB on Vulkan/DX12) that a 2D map never fills; the measured
/// cost was about 190 MB of private bytes. Everything else about the default
/// device (limits, backends, adapter choice) is kept.
fn prefer_low_gpu_memory(cfg: &mut eframe::egui_wgpu::WgpuConfiguration) {
    if let eframe::egui_wgpu::WgpuSetup::CreateNew(create) = &mut cfg.wgpu_setup {
        let base = Arc::clone(&create.device_descriptor);
        create.device_descriptor = Arc::new(move |adapter| eframe::wgpu::DeviceDescriptor {
            memory_hints: eframe::wgpu::MemoryHints::MemoryUsage,
            ..base(adapter)
        });
    }
}

/// Shown in place of the app when another copy already holds the database.
struct AlreadyRunning;

impl eframe::App for AlreadyRunning {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        egui::CentralPanel::default().show(ui, |ui| {
            ui.vertical_centered(|ui| {
                ui.add_space(ui.available_height() * 0.35);
                ui.heading("Live Earth Signals is already running");
                ui.add_space(8.0);
                ui.label(
                    "Another copy has the signal database open. Switch to that \
                     window, or close it before starting a new one.",
                );
                ui.add_space(12.0);
                if ui.button("Close").clicked() {
                    ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                }
            });
        });
    }
}

/// Logs to stdout when there is one (a terminal, or a redirected capture).
/// A release build started from a shortcut has no console at all, so it logs
/// to `<data dir>/logs/desktop.log` instead. The file is appended to, so a
/// second launch never wipes the log of a copy that is still running; it is
/// rotated to `desktop.prev.log` at launch once it passes [`LOG_ROTATE_BYTES`].
fn init_logging() {
    let filter = || {
        EnvFilter::try_from_default_env()
            .unwrap_or_else(|_| EnvFilter::new("info,wgpu_core=warn,wgpu_hal=warn"))
    };
    if !has_stdout()
        && let Some(file) = open_log_file()
    {
        tracing_subscriber::fmt()
            .with_env_filter(filter())
            .with_ansi(false)
            .with_writer(std::sync::Mutex::new(file))
            .init();
        return;
    }
    tracing_subscriber::fmt().with_env_filter(filter()).init();
}

#[cfg(windows)]
fn has_stdout() -> bool {
    use std::os::windows::io::AsRawHandle;
    !std::io::stdout().as_raw_handle().is_null()
}

#[cfg(not(windows))]
fn has_stdout() -> bool {
    true
}

/// Size at which a launch moves `desktop.log` aside before appending.
/// Rotation runs before the DuckDB lock check, so a second copy can rename a
/// running copy's log; that copy keeps writing into `desktop.prev.log`.
const LOG_ROTATE_BYTES: u64 = 8 * 1024 * 1024;

fn open_log_file() -> Option<std::fs::File> {
    let dir = app::data_dir().join("logs");
    std::fs::create_dir_all(&dir).ok()?;
    open_log_in(&dir)
}

fn open_log_in(dir: &std::path::Path) -> Option<std::fs::File> {
    let path = dir.join("desktop.log");
    if std::fs::metadata(&path).is_ok_and(|m| m.len() > LOG_ROTATE_BYTES) {
        // A rename, not a truncate: if a running copy still holds the file
        // it keeps writing into desktop.prev.log and loses nothing. A failed
        // rename just means this launch appends to the oversized file.
        let _ = std::fs::rename(&path, dir.join("desktop.prev.log"));
    }
    std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
        .ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    #[test]
    fn log_is_appended_not_truncated() {
        let dir = tempfile::tempdir().unwrap();
        writeln!(open_log_in(dir.path()).unwrap(), "first").unwrap();
        writeln!(open_log_in(dir.path()).unwrap(), "second").unwrap();
        let text = std::fs::read_to_string(dir.path().join("desktop.log")).unwrap();
        assert_eq!(text, "first\nsecond\n");
    }

    #[test]
    fn oversized_log_is_rotated_aside() {
        let dir = tempfile::tempdir().unwrap();
        let log = dir.path().join("desktop.log");
        std::fs::File::create(&log)
            .unwrap()
            .set_len(LOG_ROTATE_BYTES + 1)
            .unwrap();
        writeln!(open_log_in(dir.path()).unwrap(), "fresh").unwrap();
        assert_eq!(std::fs::read_to_string(&log).unwrap(), "fresh\n");
        let prev = std::fs::metadata(dir.path().join("desktop.prev.log")).unwrap();
        assert_eq!(prev.len(), LOG_ROTATE_BYTES + 1);
    }
}
