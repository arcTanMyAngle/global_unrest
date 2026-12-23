//! `LES_QUERY_BENCH=1`: a scripted, repeatable interaction run that reports
//! how many storage queries each interaction costs and how long until its
//! data is on screen, then closes the window.
//!
//! It drives the same entry points the panels use (a filter edit, a strip
//! scrub, Space, a top-mover click), never storage directly, so a change to
//! how the UI coalesces work shows up here exactly as a user would feel it.
//! Every line it logs is `info` under the `les::bench` target. Inert unless
//! the variable is set.

use std::time::{Duration, Instant};

use super::stats::QuerySnapshot;
use super::{App, Filters, HeatMetric, Phase};

/// Idle this long with nothing in flight before a phase counts as settled.
const SETTLE: Duration = Duration::from_millis(400);
/// Give up on a phase that never settles (logged as a timeout).
const PHASE_TIMEOUT: Duration = Duration::from_secs(30);

#[derive(Clone, Copy)]
enum Act {
    /// Change filters through the panel's own edit path.
    Edit(fn(&mut Filters)),
    /// Pause between inputs.
    Wait(u64),
    /// One strip scrub step (the strip's `Moved` action), in buckets.
    Scrub(i64),
    /// One arrow-key step.
    Arrow(i64),
    Play(bool),
    /// "Back to now" (the strip's `FollowNow`).
    FollowNow,
    /// Pick a window length, as the timeline's segmented control does.
    Window(super::WindowLen),
    /// Time storage calls directly, blocking (bench only): the map's points
    /// query over the last day and week, and the theme vocabulary.
    TimeQueries,
    /// Click the n-th top mover; the phase then waits for its inspector.
    ClickMover(usize),
    /// A minimum-confidence slider drag: one value per frame.
    DragConfidence {
        from: f32,
        to: f32,
        frames: u32,
    },
}

struct BenchPhase {
    name: &'static str,
    acts: Vec<Act>,
}

fn phases() -> Vec<BenchPhase> {
    use Act::*;
    let mut v = vec![
        BenchPhase {
            name: "direct query timing",
            acts: vec![TimeQueries],
        },
        BenchPhase {
            name: "display toggles x6",
            acts: vec![
                Edit(|f| f.show_heatmap = false),
                Wait(150),
                Edit(|f| f.show_heatmap = true),
                Wait(150),
                Edit(|f| f.show_markers = false),
                Wait(150),
                Edit(|f| f.show_markers = true),
                Wait(150),
                Edit(|f| f.show_labels = false),
                Wait(150),
                Edit(|f| f.show_labels = true),
            ],
        },
        BenchPhase {
            name: "heat metric x4",
            acts: vec![
                Edit(|f| f.heat_metric = HeatMetric::Events),
                Wait(150),
                Edit(|f| f.heat_metric = HeatMetric::Diversity),
                Wait(150),
                Edit(|f| f.heat_metric = HeatMetric::Divergence),
                Wait(150),
                Edit(|f| f.heat_metric = HeatMetric::Attention),
            ],
        },
        BenchPhase {
            name: "kind toggle x2",
            acts: vec![
                Edit(|f| f.protest = false),
                Wait(300),
                Edit(|f| f.protest = true),
            ],
        },
        BenchPhase {
            name: "confidence drag 2x40 frames",
            acts: vec![
                DragConfidence {
                    from: 0.0,
                    to: 0.4,
                    frames: 40,
                },
                DragConfidence {
                    from: 0.4,
                    to: 0.0,
                    frames: 40,
                },
            ],
        },
        BenchPhase {
            name: "window 7 days and back",
            acts: vec![
                Window(super::WindowLen::D7),
                Wait(500),
                Window(super::WindowLen::D1),
            ],
        },
        BenchPhase {
            name: "strip scrub 12 frames",
            acts: [vec![Scrub(-1); 12], vec![Wait(0)]].concat(),
        },
        BenchPhase {
            name: "arrow steps x4",
            acts: vec![
                Arrow(1),
                Wait(250),
                Arrow(1),
                Wait(250),
                Arrow(1),
                Wait(250),
                Arrow(1),
            ],
        },
        BenchPhase {
            name: "playback 10 steps",
            acts: vec![Play(true), Wait(4_000), Play(false)],
        },
        BenchPhase {
            name: "back to now",
            acts: vec![FollowNow],
        },
    ];
    for i in 0..3 {
        v.push(BenchPhase {
            name: ["click mover 1", "click mover 2", "click mover 3"][i],
            // A person takes well over a second to pick a row; the wait
            // also gives any prefetch the same head start it would get.
            acts: vec![Wait(1_500), ClickMover(i)],
        });
    }
    v
}

enum Stage {
    /// Waiting for startup to settle.
    Startup,
    /// Running `acts[act]` of `phases[phase]`.
    Acting {
        act: usize,
        frame: u32,
        until: Option<Instant>,
    },
    /// Inputs done; waiting for the work they caused to land.
    Settling {
        last_input: Instant,
    },
    Done {
        close_at: Instant,
    },
}

pub struct Bench {
    /// `LES_QUERY_BENCH=soak:N`: no scripted phases; log the totals after N
    /// seconds of ordinary (usually online) running, then close.
    soak: Option<Duration>,
    phases: Vec<BenchPhase>,
    phase: usize,
    stage: Stage,
    started: Instant,
    phase_snap: QuerySnapshot,
    phase_start: Instant,
    idle_since: Option<Instant>,
    /// The mover clicked in this phase, until its inspector fills.
    awaiting_detail: Option<Instant>,
}

impl Bench {
    pub fn from_env() -> Option<Self> {
        let v = std::env::var("LES_QUERY_BENCH").ok()?;
        let v = v.trim();
        let soak = match v.strip_prefix("soak:") {
            Some(secs) => Some(Duration::from_secs(secs.parse().ok()?)),
            None if v == "1" => None,
            None => return None,
        };
        Some(Self {
            soak,
            phases: if soak.is_some() { Vec::new() } else { phases() },
            phase: 0,
            stage: Stage::Startup,
            started: Instant::now(),
            phase_snap: QuerySnapshot::default(),
            phase_start: Instant::now(),
            idle_since: None,
            awaiting_detail: None,
        })
    }
}

impl App {
    /// Nothing the map or inspector waits on is queued or in flight.
    pub(super) fn storage_idle(&self) -> bool {
        !self.dirty
            && self.ingest_queue.is_empty()
            && self.pending_ingest.is_none()
            && self.ingest_settle_at.is_none()
            && self.pending_extent.is_none()
            && self.pending_vocab.is_none()
            && self.pending_histogram.is_none()
            && self.pending_log.is_none()
            && self.map_queries.idle()
            && self.detail_prefetch.idle()
            && self.pending_detail.is_none()
            && self.pending_history.is_none()
            && self.pending_ledger.is_none()
    }

    /// One bench frame, after `poll_async`. Keeps the UI repainting while it
    /// runs, so timings are not stretched by an idle event loop.
    pub(super) fn bench_tick(&mut self, ctx: &egui::Context) {
        let Some(mut bench) = self.bench.take() else {
            return;
        };
        ctx.request_repaint();
        let now = Instant::now();
        let idle = matches!(self.phase, Phase::Ready) && self.storage_idle();
        bench.idle_since = match (idle, bench.idle_since) {
            (true, Some(t)) => Some(t),
            (true, None) => Some(now),
            (false, _) => None,
        };
        let settled = bench
            .idle_since
            .is_some_and(|t| now.duration_since(t) >= SETTLE);
        match bench.stage {
            Stage::Startup if bench.soak.is_some() => {
                if bench
                    .soak
                    .is_some_and(|d| now.duration_since(bench.started) >= d)
                {
                    let (issued, executed, line) =
                        self.stats.snapshot().delta_line(&QuerySnapshot::default());
                    tracing::info!(
                        target: "les::bench",
                        "soak {}s: issued={issued} executed={executed} [{line}]",
                        now.duration_since(bench.started).as_secs(),
                    );
                    tracing::info!(target: "les::bench", "bench done");
                    bench.stage = Stage::Done {
                        close_at: now + Duration::from_secs(8),
                    };
                }
            }
            Stage::Startup => {
                if settled || now.duration_since(bench.started) > Duration::from_secs(120) {
                    let snap = self.stats.snapshot();
                    let (issued, executed, line) = snap.delta_line(&QuerySnapshot::default());
                    tracing::info!(
                        target: "les::bench",
                        "startup: issued={issued} executed={executed} settle_ms={} [{line}] \
                         buckets={} markers={} movers={} reach_buckets={}",
                        bench_ms(now.duration_since(bench.started).saturating_sub(SETTLE)),
                        self.bucket_count,
                        self.map.marker_rows.len(),
                        self.top_movers.len(),
                        self.timeline_total_buckets(),
                    );
                    bench.begin_phase(self.stats.snapshot(), now);
                }
            }
            Stage::Acting { act, frame, until } => {
                let current = bench.phases[bench.phase].acts[act];
                if let Some(t) = until {
                    if now >= t {
                        bench.next_act(act, now);
                    }
                } else {
                    match current {
                        Act::Wait(ms) => {
                            bench.stage = Stage::Acting {
                                act,
                                frame,
                                until: Some(now + Duration::from_millis(ms)),
                            };
                        }
                        Act::DragConfidence { from, to, frames } => {
                            let t = (frame + 1) as f32 / frames as f32;
                            self.bench_edit(|f| f.min_confidence = from + (to - from) * t);
                            if frame + 1 >= frames {
                                bench.next_act(act, now);
                            } else {
                                bench.stage = Stage::Acting {
                                    act,
                                    frame: frame + 1,
                                    until: None,
                                };
                            }
                        }
                        one_shot => {
                            self.bench_act(one_shot, &mut bench, now);
                            bench.next_act(act, now);
                        }
                    }
                }
            }
            Stage::Settling { last_input } => {
                let detail_ready = bench.awaiting_detail.is_none() || self.detail.is_some();
                if let Some(t) = bench.awaiting_detail
                    && self.detail.is_some()
                {
                    tracing::info!(
                        target: "les::bench",
                        "  click-to-inspector {} ms",
                        bench_ms(now.duration_since(t))
                    );
                    bench.awaiting_detail = None;
                }
                let timed_out = now.duration_since(last_input) > PHASE_TIMEOUT;
                if (settled && detail_ready) || timed_out {
                    let (issued, executed, line) =
                        self.stats.snapshot().delta_line(&bench.phase_snap);
                    let settle = if timed_out {
                        "TIMEOUT".to_string()
                    } else {
                        let idle_at = bench.idle_since.unwrap_or(now);
                        bench_ms(idle_at.saturating_duration_since(last_input)).to_string()
                    };
                    tracing::info!(
                        target: "les::bench",
                        "{}: issued={issued} executed={executed} settle_after_last_input_ms={settle} \
                         phase_ms={} [{line}]",
                        bench.phases[bench.phase].name,
                        bench_ms(now.duration_since(bench.phase_start)),
                    );
                    bench.phase += 1;
                    if bench.phase >= bench.phases.len() {
                        tracing::info!(target: "les::bench", "bench done");
                        bench.stage = Stage::Done {
                            close_at: now + Duration::from_secs(8),
                        };
                    } else {
                        bench.begin_phase(self.stats.snapshot(), now);
                    }
                }
            }
            Stage::Done { close_at } => {
                if now >= close_at {
                    ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                }
            }
        }
        self.bench = Some(bench);
    }

    fn bench_edit(&mut self, edit: impl FnOnce(&mut Filters)) {
        let before = self.filters.clone();
        edit(&mut self.filters);
        if self.filters != before {
            self.on_filters_edited(&before);
        }
    }

    fn bench_act(&mut self, act: Act, bench: &mut Bench, now: Instant) {
        match act {
            Act::Edit(edit) => self.bench_edit(edit),
            Act::Scrub(d) | Act::Arrow(d) => {
                let total = self.timeline_total_buckets();
                let len = self.timeline.len.buckets(total);
                let max_start = (total - len).max(0);
                self.timeline.start_bucket = (self.timeline.start_bucket + d).clamp(0, max_start);
                self.timeline.auto_follow = false;
                self.timeline.playing = false;
                self.mark_dirty();
            }
            Act::Play(on) => {
                self.timeline.playing = on;
                self.timeline.accum = 0.0;
                if on {
                    self.timeline.auto_follow = false;
                    let total = self.timeline_total_buckets();
                    let len = self.timeline.len.buckets(total);
                    // Start far enough back that ten steps never loop.
                    self.timeline.start_bucket = (total - len - 12).max(0);
                    self.mark_dirty();
                }
            }
            Act::FollowNow => {
                self.timeline.auto_follow = true;
                self.sync_window_to_now();
                self.mark_dirty();
            }
            Act::TimeQueries => self.bench_time_queries(),
            Act::Window(len) => {
                self.timeline.len = len;
                self.timeline.auto_follow = true;
                self.sync_window_to_now();
                self.mark_dirty();
            }
            Act::ClickMover(i) => match self.top_movers.get(i).map(|(m, _)| m.h3_cell) {
                Some(cell) => {
                    bench.awaiting_detail = Some(now);
                    self.select_and_fly(cell);
                }
                None => tracing::info!(target: "les::bench", "  no mover #{}", i + 1),
            },
            Act::Wait(_) | Act::DragConfidence { .. } => unreachable!("multi-frame acts"),
        }
    }
}

impl App {
    /// Mean wall time of a few blocking storage calls, with the actor idle.
    fn bench_time_queries(&mut self) {
        const REPS: u32 = 5;
        let Some((_, end)) = self.current_window() else {
            return;
        };
        for (label, days) in [("1d", 1), ("7d", 7)] {
            let window = (end - days * 86_400, end);
            let t = Instant::now();
            let mut rows = 0;
            for _ in 0..REPS {
                rows = self
                    .store
                    .query_points(
                        window,
                        Some(self.filters.kinds_for_query()),
                        None,
                        self.filters.min_confidence,
                        self.filters.video_only,
                        self.filters.science_markers,
                    )
                    .wait()
                    .map_or(0, |p| p.len());
            }
            tracing::info!(
                target: "les::bench",
                "  points {label}: {:.1} ms mean, {rows} rows",
                t.elapsed().as_secs_f64() * 1e3 / f64::from(REPS)
            );
        }
        let t = Instant::now();
        let mut themes = 0;
        for _ in 0..REPS {
            themes = self.store.theme_vocab().wait().map_or(0, |v| v.len());
        }
        tracing::info!(
            target: "les::bench",
            "  theme vocab: {:.1} ms mean, {themes} themes",
            t.elapsed().as_secs_f64() * 1e3 / f64::from(REPS)
        );
    }
}

impl Bench {
    fn begin_phase(&mut self, snap: QuerySnapshot, now: Instant) {
        self.phase_snap = snap;
        self.phase_start = now;
        self.stage = Stage::Acting {
            act: 0,
            frame: 0,
            until: None,
        };
    }

    fn next_act(&mut self, act: usize, now: Instant) {
        if act + 1 < self.phases[self.phase].acts.len() {
            self.stage = Stage::Acting {
                act: act + 1,
                frame: 0,
                until: None,
            };
        } else {
            self.idle_since = None;
            self.stage = Stage::Settling { last_input: now };
        }
    }
}

fn bench_ms(d: Duration) -> u128 {
    d.as_millis()
}
