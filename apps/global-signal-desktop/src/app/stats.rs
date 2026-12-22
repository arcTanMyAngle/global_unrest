//! Storage-query accounting: how many reads the UI asks for, by kind, and
//! how many commands the actor actually ran (a superseded read whose `Reply`
//! was dropped before the actor reached it is skipped, so the two differ).
//!
//! Counting is always on and costs one map increment per issued query. The
//! numbers are read by the `LES_QUERY_BENCH` driver (`bench.rs`) and logged at
//! `debug` under the `les::queries` target.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

#[derive(Default)]
pub struct QueryStats {
    issued: BTreeMap<&'static str, u64>,
    /// Non-query happenings worth counting alongside (a batch arriving, a
    /// reply landing), kept apart so they never inflate the query total.
    marks: BTreeMap<&'static str, u64>,
    /// Send-to-landing time per query kind: (samples, total).
    latency: BTreeMap<&'static str, (u64, std::time::Duration)>,
    /// Bumped on the storage actor thread after every command it ran (the
    /// repaint notifier), so it counts executed work, not requests.
    executed: Arc<AtomicU64>,
}

/// A point-in-time copy, so a phase can report its own delta.
#[derive(Clone, Default)]
pub struct QuerySnapshot {
    pub issued: BTreeMap<&'static str, u64>,
    pub marks: BTreeMap<&'static str, u64>,
    pub latency: BTreeMap<&'static str, (u64, std::time::Duration)>,
    pub executed: u64,
}

impl QueryStats {
    /// The counter the storage notifier bumps.
    pub fn executed_counter(&self) -> Arc<AtomicU64> {
        Arc::clone(&self.executed)
    }

    pub fn note(&mut self, kind: &'static str) {
        *self.issued.entry(kind).or_insert(0) += 1;
        tracing::debug!(target: "les::queries", kind, "storage query issued");
    }

    pub fn mark(&mut self, what: &'static str) {
        *self.marks.entry(what).or_insert(0) += 1;
    }

    /// A query of `kind` landed `took` after it was sent (queue wait
    /// behind other commands included).
    pub fn latency(&mut self, kind: &'static str, took: std::time::Duration) {
        let slot = self.latency.entry(kind).or_default();
        slot.0 += 1;
        slot.1 += took;
    }

    pub fn snapshot(&self) -> QuerySnapshot {
        QuerySnapshot {
            issued: self.issued.clone(),
            marks: self.marks.clone(),
            latency: self.latency.clone(),
            executed: self.executed.load(Ordering::Relaxed),
        }
    }
}

impl QuerySnapshot {
    /// `self - earlier`: issued and executed query totals, plus a compact
    /// `kind=n ... | mark=n ...` line.
    pub fn delta_line(&self, earlier: &QuerySnapshot) -> (u64, u64, String) {
        let diff = |now: &BTreeMap<&'static str, u64>, then: &BTreeMap<&'static str, u64>| {
            let mut total = 0;
            let mut parts = Vec::new();
            for (kind, n) in now {
                let d = n - then.get(kind).copied().unwrap_or(0);
                if d > 0 {
                    total += d;
                    parts.push(format!("{kind}={d}"));
                }
            }
            (total, parts.join(" "))
        };
        let (total, issued) = diff(&self.issued, &earlier.issued);
        let (_, marks) = diff(&self.marks, &earlier.marks);
        let mut line = if marks.is_empty() {
            issued
        } else {
            format!("{issued} | {marks}")
        };
        for (kind, (n, total)) in &self.latency {
            let (n0, t0) = earlier.latency.get(kind).copied().unwrap_or_default();
            if *n > n0 {
                let mean = (*total - t0) / (*n - n0) as u32;
                line.push_str(&format!(" | {kind}~{:.1}ms", mean.as_secs_f64() * 1e3));
            }
        }
        (total, self.executed - earlier.executed, line)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn delta_line_reports_only_what_changed() {
        let mut s = QueryStats::default();
        s.note("buckets");
        let before = s.snapshot();
        s.note("buckets");
        s.note("points");
        s.mark("landed_points");
        s.executed_counter().fetch_add(1, Ordering::Relaxed);
        let (issued, executed, line) = s.snapshot().delta_line(&before);
        assert_eq!((issued, executed), (2, 1));
        assert_eq!(line, "buckets=1 points=1 | landed_points=1");
    }
}
