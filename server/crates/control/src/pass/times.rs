//! When a pass acts.

use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use crate::times::{BUSY_JUDGE_MS, HANDOFF_MS, SCHEDULE_MS, TERMINATION_GRACE_MS};

/// The times of one pass, in milliseconds since the epoch.
pub(crate) struct PassTimes {
    /// Whether the schedule started the pass, rather than a notification.
    pub(crate) is_scheduled: bool,
    /// The instant the schedule started it for; the schedule's other instants are whole minutes from it.
    phase: i64,
    started: i64,
    /// The scheduled instant whose ticks the pass runs: the last one by its start.
    pub(crate) instant: i64,
    /// The scheduled pass after it.
    pub(crate) next: i64,
    /// By when a scheduled pass hands over, with its reads and the work beside its ticks.
    pub(crate) handoff: i64,
    /// When the pass ends at the latest, whatever it waits for.
    pub(crate) limit: i64,
    stay: Mutex<Stay>,
}

/// What a pass knows of the stops to come.
struct Stay {
    /// Until when the pass stays for a stop it knows of.
    end: i64,
    /// The next stop or grace end the last judgement told of.
    stop: Option<i64>,
}

impl PassTimes {
    /// The times of a pass that started at `started` for the scheduled instant `phase`. It hands over by `limit`.
    ///
    /// A scheduled pass judges a stop it knows of only until the next scheduled pass, whose first tick judges it then. One
    /// a notification starts stays to judge the stops of the work it judged for as long as a grace, and longer only for a
    /// stop it knows of (see [`expect_stop`](Self::expect_stop)).
    pub(crate) fn new(is_scheduled: bool, phase: i64, started: i64, limit: i64) -> PassTimes {
        let next = scheduled_after(phase, started);
        let end = if is_scheduled { next } else { started + TERMINATION_GRACE_MS + HANDOFF_MS };
        PassTimes {
            is_scheduled,
            phase,
            started,
            instant: phase.max(next - SCHEDULE_MS),
            next,
            handoff: limit.min(next - HANDOFF_MS),
            limit,
            stay: Mutex::new(Stay { end: limit.min(end), stop: None }),
        }
    }

    fn stay(&self) -> MutexGuard<'_, Stay> {
        self.stay.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// By when the dispatcher judges again for certain: the first tick of the next scheduled pass.
    pub(crate) fn horizon(&self, now: i64) -> i64 {
        scheduled_after(self.phase, now) + HANDOFF_MS
    }

    pub(crate) fn end(&self) -> i64 {
        self.stay().end
    }

    /// The next stop or grace end the pass knows of.
    pub(crate) fn stop(&self) -> Option<i64> {
        self.stay().stop
    }

    /// Remembers the next stop or grace end a judgement told of at `now`; None for none.
    ///
    /// A pass a notification starts that learns of one may be the first to judge a stop whose notice was lost, late in its
    /// own stay. It then stays until a scheduled pass has surely judged that stop too, the one after this instant, so a
    /// deadline the dispatcher judged is always watched to its end. It never stays longer than one more interval past its
    /// own stay, which covers every stop it first judges within that stay: work left to its live conductor to stop would
    /// otherwise keep it awake while the scheduled passes watch that work too.
    pub(crate) fn expect_stop(&self, at: Option<i64>, now: i64) {
        let mut stay = self.stay();
        stay.stop = at;
        if at.is_some() && !self.is_scheduled {
            let grace = self.started + TERMINATION_GRACE_MS + HANDOFF_MS;
            let watched = (now + SCHEDULE_MS + HANDOFF_MS).min(grace + SCHEDULE_MS + HANDOFF_MS);
            stay.end = stay.end.max(watched.min(self.limit));
        }
    }

    /// How long a wait beside other work lasts before stops are judged: `every`, or less when a stop the pass knows of
    /// comes sooner.
    pub(crate) fn judge_wait(&self, every: Duration, now: i64) -> Duration {
        let until_stop = self.stop().map(|stop| Duration::from_millis((stop - now).max(1) as u64));
        until_stop.map_or(every, |wait| wait.min(every))
    }

    /// When a wait that began at `now` and lasts until `until` at most is next interrupted to judge stops.
    pub(crate) fn next_judgement(&self, until: i64, now: i64) -> i64 {
        let latest = until.min(now + BUSY_JUDGE_MS);
        self.stop().map_or(latest, |stop| stop.clamp(now, latest))
    }
}

/// The first of the schedule's instants, whole minutes from `phase`, after `at`.
fn scheduled_after(phase: i64, at: i64) -> i64 {
    phase + SCHEDULE_MS * ((at - phase).div_euclid(SCHEDULE_MS) + 1)
}
