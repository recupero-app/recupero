//! When to check the servers for changes and when to plan again.
//!
//! The worker checks every task list and calendar for changes every
//! `sync.interval_seconds`, or every `sync.quiet_interval_seconds` while it
//! is quiet: outside the working hours of every context, or after an hour
//! without changes. After a change it checks again after
//! `sync.debounce_seconds` and plans once nothing more changed in that
//! time, at the latest a minute after the first change, so a series of
//! edits leads to one replanning. Without changes it still plans every
//! quarter of an hour, as time moves on: blocks end, the horizon grows.

use std::time::{Duration, Instant};

use recupero_config::SyncSettings;

/// A series of changes is planned for at the latest after this long.
const BURST_LIMIT: Duration = Duration::from_secs(60);
/// Planning happens at least this often.
const REPLAN_INTERVAL: Duration = Duration::from_mins(15);
/// Without changes for this long, it is quiet.
const QUIET_AFTER: Duration = Duration::from_hours(1);

#[derive(Debug, Default)]
pub struct Watch {
    /// Configuration generation of the last planning.
    generation: Option<u64>,
    next_poll: Option<Instant>,
    /// First and last change seen since the last planning.
    burst: Option<(Instant, Instant)>,
    last_change: Option<Instant>,
    last_plan: Option<Instant>,
    /// A to-do was changed through the API since the last planning.
    edited: bool,
}

fn seconds(s: u32) -> Duration {
    Duration::from_secs(u64::from(s))
}

impl Watch {
    /// Whether to check the servers: the configuration changed, or the
    /// interval passed.
    pub fn poll_due(&self, generation: u64, now: Instant) -> bool {
        self.generation != Some(generation) || self.next_poll.is_none_or(|t| now >= t)
    }

    /// Records a check and whether it found a change.
    pub fn polled(&mut self, changed: bool, now: Instant, sync: &SyncSettings, working: bool) {
        if changed {
            self.last_change = Some(now);
            self.burst = Some((self.burst.map_or(now, |b| b.0), now));
        }
        let quiet = !working || self.last_change.is_some_and(|t| now >= t + QUIET_AFTER);
        let interval = seconds(if quiet {
            sync.quiet_interval_seconds
        } else {
            sync.interval_seconds
        });
        let debounce = seconds(sync.debounce_seconds);
        let wait = if self.burst.is_some() && !debounce.is_zero() {
            debounce.min(interval)
        } else {
            interval
        };
        self.next_poll = Some(now + wait);
    }

    /// Whether to plan: the configuration changed, a series of changes has
    /// settled, or it is time anyway.
    pub fn plan_due(&self, generation: u64, now: Instant, sync: &SyncSettings) -> bool {
        let debounce = seconds(sync.debounce_seconds);
        self.generation != Some(generation)
            || self.edited
            || self
                .burst
                .is_some_and(|(first, last)| now >= last + debounce || now >= first + BURST_LIMIT)
            || self.last_plan.is_none_or(|t| now >= t + REPLAN_INTERVAL)
    }

    /// Records a planning. With `retry` (a write was refused because the
    /// block changed meanwhile) the servers are checked and the plan made
    /// again after the debounce time.
    pub fn planned(&mut self, generation: u64, now: Instant, retry: bool, sync: &SyncSettings) {
        if self.generation != Some(generation) {
            self.last_change = Some(now);
        }
        self.generation = Some(generation);
        self.last_plan = Some(now);
        self.edited = false;
        self.burst = retry.then_some((now, now));
        if retry {
            self.next_poll = Some(now + seconds(sync.debounce_seconds));
        }
    }

    /// Records that a to-do was changed through the API: check and plan at
    /// once, without waiting for the debounce time.
    pub fn edited(&mut self, now: Instant) {
        self.next_poll = Some(now);
        self.edited = true;
    }

    /// How long to sleep before the next check, at most `limit`.
    pub fn wait(&self, now: Instant, limit: Duration) -> Duration {
        self.next_poll
            .map_or(limit, |t| t.saturating_duration_since(now).min(limit))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sync() -> SyncSettings {
        SyncSettings {
            interval_seconds: 30,
            quiet_interval_seconds: 300,
            debounce_seconds: 10,
        }
    }

    fn s(n: u64) -> Duration {
        Duration::from_secs(n)
    }

    #[test]
    fn plans_once_a_series_of_changes_settles() {
        let t0 = Instant::now();
        let sync = sync();
        let mut w = Watch::default();
        // A new configuration: check and plan at once.
        assert!(w.poll_due(1, t0));
        w.polled(false, t0, &sync, true);
        assert!(w.plan_due(1, t0, &sync));
        w.planned(1, t0, false, &sync);
        assert!(!w.plan_due(1, t0, &sync));
        assert_eq!(w.wait(t0, s(60)), s(30));

        // A change: check again after the debounce time, not plan yet.
        let t1 = t0 + s(30);
        assert!(w.poll_due(1, t1));
        w.polled(true, t1, &sync, true);
        assert!(!w.plan_due(1, t1, &sync));
        assert_eq!(w.wait(t1, s(60)), s(10));
        // Another change 10 s later pushes planning back.
        w.polled(true, t1 + s(10), &sync, true);
        assert!(!w.plan_due(1, t1 + s(10), &sync));
        // Quiet for 10 s: plan.
        w.polled(false, t1 + s(20), &sync, true);
        assert!(w.plan_due(1, t1 + s(20), &sync));
        w.planned(1, t1 + s(20), false, &sync);
        assert!(!w.plan_due(1, t1 + s(20), &sync));
    }

    #[test]
    fn endless_changes_are_planned_for_after_a_minute() {
        let t0 = Instant::now();
        let sync = sync();
        let mut w = Watch::default();
        w.planned(1, t0, false, &sync);
        for i in 0..6 {
            w.polled(true, t0 + s(10 * i), &sync, true);
            assert!(!w.plan_due(1, t0 + s(10 * i), &sync), "{i}");
        }
        w.polled(true, t0 + s(60), &sync, true);
        assert!(w.plan_due(1, t0 + s(60), &sync));
    }

    #[test]
    fn checks_less_often_when_quiet() {
        let t0 = Instant::now();
        let sync = sync();
        let mut w = Watch::default();
        w.planned(1, t0, false, &sync);
        // Outside working hours.
        w.polled(false, t0, &sync, false);
        assert_eq!(w.wait(t0, s(1000)), s(300));
        // In working hours, but an hour without changes.
        let later = t0 + s(3600);
        w.polled(false, later, &sync, true);
        assert_eq!(w.wait(later, s(1000)), s(300));
        // A change wakes it up.
        w.polled(true, later, &sync, true);
        assert_eq!(w.wait(later, s(1000)), s(10));
        w.polled(false, later + s(10), &sync, true);
        w.planned(1, later + s(10), false, &sync);
        w.polled(false, later + s(40), &sync, true);
        assert_eq!(w.wait(later + s(40), s(1000)), s(30));
    }

    #[test]
    fn replans_regularly_and_after_a_refused_write() {
        let t0 = Instant::now();
        let sync = sync();
        let mut w = Watch::default();
        w.planned(1, t0, true, &sync);
        assert_eq!(w.wait(t0, s(60)), s(10));
        assert!(w.plan_due(1, t0 + s(10), &sync));
        w.planned(1, t0 + s(10), false, &sync);
        assert!(!w.plan_due(1, t0 + s(600), &sync));
        assert!(w.plan_due(1, t0 + s(10 + 900), &sync));
        // A new configuration plans at once.
        assert!(w.plan_due(2, t0 + s(11), &sync));
    }

    #[test]
    fn an_edit_through_the_api_is_read_and_planned_at_once() {
        let t0 = Instant::now();
        let sync = sync();
        let mut w = Watch::default();
        w.polled(false, t0, &sync, true);
        w.planned(1, t0, false, &sync);
        let t1 = t0 + s(5);
        assert!(!w.poll_due(1, t1));
        w.edited(t1);
        assert!(w.poll_due(1, t1));
        assert_eq!(w.wait(t1, s(60)), s(0));
        w.polled(true, t1, &sync, true);
        assert!(w.plan_due(1, t1, &sync), "no debounce after an edit");
        w.planned(1, t1, false, &sync);
        assert!(!w.plan_due(1, t1, &sync));
    }
}
