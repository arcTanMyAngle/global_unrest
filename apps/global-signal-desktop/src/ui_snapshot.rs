//! Debug-only scripted input and self-screenshots, for verifying UI changes
//! without driving the shared desktop.
//!
//! Screen capture (`CopyFromScreen`) and synthetic clicks need the app in the
//! foreground, which steals focus from whoever is using the machine;
//! `PrintWindow` returns black for a wgpu surface, and winit ignores posted
//! mouse messages. eframe keeps painting an occluded (but not minimized)
//! window, so the app reads its own script and its own frame instead.
//!
//! Set `LES_UI_SNAPSHOT_DIR` in a **debug** build. The app checks for a file
//! named `request` in that directory about three times a second, removes it,
//! and runs its lines one step per frame:
//!
//! ```text
//! move X Y          pointer to physical pixel (X, Y) of the window
//! click X Y         move, press, release (three frames)
//! scroll X Y DY     wheel scroll at (X, Y), DY points (negative = zoom out)
//! key NAME          Space | Escape | ArrowLeft | ArrowRight | Questionmark
//! wait N            idle N frames
//! snap NAME         write NAME.bmp (top-down BGRA) of the next frame
//! ```
//!
//! Release builds compile none of this.

use std::collections::VecDeque;
use std::path::PathBuf;

use egui::{Event, Key, Modifiers, PointerButton, Pos2, Vec2};

enum Step {
    Move(Pos2),
    Press(Pos2, bool),
    Scroll(Pos2, f32),
    Key(Key),
    Wait,
    Snap(String),
}

#[derive(Default)]
pub struct Snapshotter {
    dir: Option<PathBuf>,
    steps: VecDeque<Step>,
    pending_snap: Option<String>,
    last_poll: f64,
}

impl Snapshotter {
    pub fn from_env() -> Self {
        Self {
            dir: std::env::var_os("LES_UI_SNAPSHOT_DIR").map(PathBuf::from),
            ..Self::default()
        }
    }

    /// Called from `App::raw_input_hook`: feed this frame's scripted input.
    pub fn inject(&mut self, ctx: &egui::Context, raw: &mut egui::RawInput) {
        if self.dir.is_none() || self.pending_snap.is_some() {
            return;
        }
        let ppp = ctx.pixels_per_point();
        let Some(step) = self.steps.pop_front() else {
            return;
        };
        let pt = |p: Pos2| Pos2::new(p.x / ppp, p.y / ppp);
        match step {
            Step::Move(p) => raw.events.push(Event::PointerMoved(pt(p))),
            Step::Press(p, pressed) => raw.events.push(Event::PointerButton {
                pos: pt(p),
                button: PointerButton::Primary,
                pressed,
                modifiers: Modifiers::NONE,
            }),
            Step::Scroll(p, dy) => {
                raw.events.push(Event::PointerMoved(pt(p)));
                raw.events.push(Event::MouseWheel {
                    unit: egui::MouseWheelUnit::Point,
                    delta: Vec2::new(0.0, dy),
                    phase: egui::TouchPhase::Move,
                    modifiers: Modifiers::NONE,
                });
            }
            Step::Key(key) => {
                for pressed in [true, false] {
                    raw.events.push(Event::Key {
                        key,
                        physical_key: None,
                        pressed,
                        repeat: false,
                        modifiers: Modifiers::NONE,
                    });
                }
            }
            Step::Wait => {}
            Step::Snap(name) => {
                ctx.send_viewport_cmd(egui::ViewportCommand::Screenshot(egui::UserData::default()));
                self.pending_snap = Some(name);
            }
        }
    }

    /// Called at the end of `App::ui`: deliver a finished screenshot and poll
    /// for a new script. Cheap when the env var is unset.
    pub fn tick(&mut self, ctx: &egui::Context) {
        let Some(dir) = &self.dir else { return };

        if let Some(name) = &self.pending_snap {
            let image = ctx.input(|i| {
                i.events.iter().find_map(|e| match e {
                    Event::Screenshot { image, .. } => Some(image.clone()),
                    _ => None,
                })
            });
            if let Some(image) = image {
                let path = dir.join(format!("{name}.bmp"));
                if let Err(e) = write_bmp(&path, &image) {
                    tracing::warn!("ui snapshot {}: {e}", path.display());
                }
                self.pending_snap = None;
            }
            ctx.request_repaint();
            return;
        }
        if !self.steps.is_empty() {
            ctx.request_repaint();
            return;
        }

        let now = ctx.input(|i| i.time);
        if now - self.last_poll >= 0.3 {
            self.last_poll = now;
            let request = dir.join("request");
            if let Ok(raw) = std::fs::read_to_string(&request) {
                let _ = std::fs::remove_file(&request);
                self.steps = parse(&raw);
                ctx.request_repaint();
                return;
            }
        }
        ctx.request_repaint_after(std::time::Duration::from_millis(300));
    }
}

fn parse(script: &str) -> VecDeque<Step> {
    let mut steps = VecDeque::new();
    for line in script.lines() {
        let parts: Vec<&str> = line.split_whitespace().collect();
        let num = |i: usize| parts.get(i).and_then(|s| s.parse::<f32>().ok());
        match parts.first().copied() {
            Some("move") => {
                if let (Some(x), Some(y)) = (num(1), num(2)) {
                    steps.push_back(Step::Move(Pos2::new(x, y)));
                }
            }
            Some("click") => {
                if let (Some(x), Some(y)) = (num(1), num(2)) {
                    let p = Pos2::new(x, y);
                    steps.push_back(Step::Move(p));
                    steps.push_back(Step::Press(p, true));
                    steps.push_back(Step::Press(p, false));
                    steps.push_back(Step::Wait);
                }
            }
            Some("scroll") => {
                if let (Some(x), Some(y), Some(dy)) = (num(1), num(2), num(3)) {
                    steps.push_back(Step::Scroll(Pos2::new(x, y), dy));
                }
            }
            Some("key") => {
                let key = match parts.get(1).copied() {
                    Some("Space") => Some(Key::Space),
                    Some("Escape") => Some(Key::Escape),
                    Some("ArrowLeft") => Some(Key::ArrowLeft),
                    Some("ArrowRight") => Some(Key::ArrowRight),
                    Some("Questionmark") => Some(Key::Questionmark),
                    _ => None,
                };
                if let Some(key) = key {
                    steps.push_back(Step::Key(key));
                }
            }
            Some("wait") => {
                for _ in 0..num(1).unwrap_or(1.0).clamp(1.0, 600.0) as usize {
                    steps.push_back(Step::Wait);
                }
            }
            Some("snap") => {
                let name: String = parts
                    .get(1)
                    .unwrap_or(&"snap")
                    .chars()
                    .filter(|c| c.is_ascii_alphanumeric() || *c == '_' || *c == '-')
                    .take(64)
                    .collect();
                steps.push_back(Step::Snap(name));
            }
            _ => {}
        }
    }
    steps
}

/// Minimal 32-bit top-down BMP: no encoder dependency for a debug tool.
fn write_bmp(path: &std::path::Path, image: &egui::ColorImage) -> std::io::Result<()> {
    let [w, h] = image.size;
    let data_len = w * h * 4;
    let mut out = Vec::with_capacity(54 + data_len);
    out.extend_from_slice(b"BM");
    out.extend_from_slice(&((54 + data_len) as u32).to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes());
    out.extend_from_slice(&54u32.to_le_bytes());
    out.extend_from_slice(&40u32.to_le_bytes());
    out.extend_from_slice(&(w as i32).to_le_bytes());
    out.extend_from_slice(&(-(h as i32)).to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes());
    out.extend_from_slice(&32u16.to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes());
    out.extend_from_slice(&(data_len as u32).to_le_bytes());
    out.extend_from_slice(&[0u8; 16]);
    for px in &image.pixels {
        let [r, g, b, a] = px.to_srgba_unmultiplied();
        out.extend_from_slice(&[b, g, r, a]);
    }
    std::fs::write(path, out)
}
