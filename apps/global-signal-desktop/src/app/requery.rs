//! One storage query the map keeps current: at most one request in flight,
//! a newer want waits for it instead of dropping it, and slider-driven wants
//! are debounced.
//!
//! Dropping an in-flight `Reply` only saves work if the actor has not started
//! it yet; once it has, the actor runs it to the end and the answer is thrown
//! away. Replacing the request every frame of a drag therefore kept the actor
//! busy on answers nobody read, and nothing landed until the drag stopped.
//! Here the in-flight answer always lands (it is at most one step stale) and
//! the newest want fires the moment it does.

use std::time::{Duration, Instant};

use storage::{Reply, StorageError};

/// How long a slider must rest before its query fires.
pub const DEBOUNCE: Duration = Duration::from_millis(150);
/// The longest a continuous drag waits between queries, so the map keeps
/// moving under a slow drag instead of waiting for the hand to stop.
pub const MAX_WAIT: Duration = Duration::from_millis(300);

pub struct Slot<T, K> {
    /// The request in flight and what it asked for.
    inflight: Option<(K, Reply<T>)>,
    /// A newer answer is wanted.
    wanted: bool,
    /// Debounce deadline for the current want (`None` = fire when free).
    due: Option<Instant>,
    /// When the current debounced want began, for `MAX_WAIT`.
    first_want: Option<Instant>,
    /// When the in-flight request was sent, for latency accounting.
    fired_at: Option<Instant>,
}

impl<T, K> Default for Slot<T, K> {
    fn default() -> Self {
        Self {
            inflight: None,
            wanted: false,
            due: None,
            first_want: None,
            fired_at: None,
        }
    }
}

impl<T, K> Slot<T, K> {
    /// Want a fresh answer as soon as the slot is free. Overrides a pending
    /// debounce: a discrete change should not wait for a slider's.
    pub fn want(&mut self) {
        self.wanted = true;
        self.due = None;
        self.first_want = None;
    }

    /// Want a fresh answer once the input rests for [`DEBOUNCE`], or at the
    /// latest [`MAX_WAIT`] after this run of changes began.
    pub fn want_debounced(&mut self, now: Instant) {
        if self.wanted && self.due.is_none() {
            return; // an immediate want is already queued
        }
        let first = *self.first_want.get_or_insert(now);
        self.wanted = true;
        self.due = Some((now + DEBOUNCE).min(first + MAX_WAIT));
    }

    /// Fire now? Wanted, nothing in flight, and any debounce has elapsed.
    pub fn ready(&self, now: Instant) -> bool {
        self.wanted && self.inflight.is_none() && self.due.is_none_or(|d| now >= d)
    }

    /// How long until a debounced want comes due, for a repaint wake-up.
    pub fn wake_in(&self, now: Instant) -> Option<Duration> {
        self.due
            .filter(|_| self.wanted)
            .map(|d| d.saturating_duration_since(now))
    }

    /// Record the request just sent.
    pub fn fired(&mut self, key: K, reply: Reply<T>) {
        self.inflight = Some((key, reply));
        self.fired_at = Some(Instant::now());
        self.wanted = false;
        self.due = None;
        self.first_want = None;
    }

    /// Satisfy the want without a query (answered from a local cache).
    pub fn satisfied(&mut self) {
        self.wanted = false;
        self.due = None;
        self.first_want = None;
    }

    /// The in-flight answer, if it has landed, with what it asked for and
    /// how long it took from send to landing.
    pub fn take(&mut self) -> Option<(K, Result<T, StorageError>, Duration)> {
        let result = self.inflight.as_ref()?.1.try_take()?;
        let (key, _) = self.inflight.take()?;
        let took = self.fired_at.take().map_or(Duration::ZERO, |t| t.elapsed());
        Some((key, result, took))
    }

    /// Nothing wanted and nothing in flight.
    pub fn idle(&self) -> bool {
        !self.wanted && self.inflight.is_none()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ms(n: u64) -> Duration {
        Duration::from_millis(n)
    }

    #[test]
    fn debounce_waits_for_rest_but_never_past_max_wait() {
        let t0 = Instant::now();
        let mut s: Slot<(), ()> = Slot::default();
        s.want_debounced(t0);
        assert!(!s.ready(t0 + ms(100)));
        assert!(s.ready(t0 + DEBOUNCE));
        // A drag that keeps moving every 50 ms still fires by MAX_WAIT.
        let mut s: Slot<(), ()> = Slot::default();
        for i in 0..20 {
            s.want_debounced(t0 + ms(50 * i));
        }
        assert!(s.ready(t0 + MAX_WAIT));
    }

    #[test]
    fn satisfied_clears_the_want() {
        let t0 = Instant::now();
        let mut s: Slot<(), ()> = Slot::default();
        s.want();
        s.satisfied();
        assert!(!s.ready(t0));
        assert!(s.idle());
    }

    #[test]
    fn an_immediate_want_overrides_a_pending_debounce() {
        let t0 = Instant::now();
        let mut s: Slot<(), ()> = Slot::default();
        s.want_debounced(t0);
        s.want();
        assert!(s.ready(t0));
        // ...and a later slider tick does not push it back.
        s.want_debounced(t0);
        assert!(s.ready(t0));
        assert_eq!(s.wake_in(t0), None);
    }
}
