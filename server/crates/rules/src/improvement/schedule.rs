use std::fmt;
use std::sync::LazyLock;

use base::{Result, err};
use cruntime::{PatternSchedule, PatternScheduleUnit};
use regex::Regex;

/// When a project's pattern review runs on its own.
#[derive(Clone, Debug, PartialEq)]
pub struct Schedule {
    /// The `schedule` of the project's active factory loop definition.
    pub pattern: PatternSchedule,
    /// When the administrator activated that definition, in milliseconds since the epoch; no slot before then runs.
    pub set_at: i64,
}

/// A schedule the pattern schedule contract refuses: an unknown time zone, a time that is not HH:MM, or a weekly or
/// monthly schedule without its day.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct InvalidSchedule;

impl fmt::Display for InvalidSchedule {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("invalid pattern schedule")
    }
}

impl std::error::Error for InvalidSchedule {}

/// The slot a scheduled pattern review is due for, if one is: the latest slot at or before `now`, when it passed after
/// the schedule was set and after the last period ended (None when there was none). A slot is due once: the period it
/// opens ends at it. Times are milliseconds since the epoch.
pub fn review_due(schedule: &Schedule, last_period_end: Option<i64>, now: i64) -> Result<Option<i64>> {
    let slot = latest_slot(&schedule.pattern, now)?;
    let due = slot > schedule.set_at && last_period_end.is_none_or(|end| slot > end);
    Ok(due.then_some(slot))
}

/// The latest slot of the schedule at or before `now`, in milliseconds since the epoch: the schedule's time of day in
/// its time zone on the latest day that is today or earlier (daily), the latest of its weekday (weekly, 0 is Sunday),
/// or its day of this month or else of the previous month (monthly).
pub fn latest_slot(schedule: &PatternSchedule, now: i64) -> Result<i64> {
    let zone = Zone::named(&schedule.timezone).ok_or(InvalidSchedule)?;
    let (hour, minute) = time_of_day(&schedule.time).ok_or(InvalidSchedule)?;
    let today = js::civil(now + zone.offset(now));
    let (year, month) = (today.year, i64::from(today.month));
    // A month or day out of range carries into the one before.
    let slot = |month: i64, day: i64| zone.instant(js::utc_millis(year, month, day, hour, minute, 0, 0));

    let weekday = match schedule.unit {
        PatternScheduleUnit::Month => {
            let day = schedule.month_day.filter(|day| (1..=28).contains(day)).ok_or(InvalidSchedule)?;
            let this_month = slot(month, day);
            return Ok(if this_month <= now { this_month } else { slot(month - 1, day) });
        }
        PatternScheduleUnit::Week => {
            Some(schedule.weekday.filter(|day| (0..=6).contains(day)).ok_or(InvalidSchedule)?)
        }
        PatternScheduleUnit::Day => None,
    };
    // Today's slot may still be ahead, so a weekly search may go back to the same weekday a week ago.
    (0..=8)
        .filter(|back| weekday.is_none_or(|weekday| (i64::from(today.weekday) - back).rem_euclid(7) == weekday))
        .map(|back| slot(month, i64::from(today.day) - back))
        .find(|slot| *slot <= now)
        .ok_or_else(|| err!("no pattern review slot found"))
}

/// Reads the schedule's HH:MM time of day.
fn time_of_day(clock: &str) -> Option<(i64, i64)> {
    let (hour, minute) = clock.split_once(':').filter(|(hour, minute)| hour.len() == 2 && minute.len() == 2)?;
    let within = |text: &str, end: i64| text.parse().ok().filter(|value| (0..end).contains(value));
    Some((within(hour, 24)?, within(minute, 60)?))
}

/// The time zone of a schedule, as the contract's `timeZone` rule reads it: a UTC offset such as +05:30, +0530 or +05,
/// or the IANA name of a zone.
enum Zone {
    /// Milliseconds ahead of UTC.
    Offset(i64),
    Named(tz::Zone),
}

static UTC_OFFSET: LazyLock<Regex> =
    LazyLock::new(|| js::ascii_pattern(r"^([+-])([01]\d|2[0-3])(?::?([0-5]\d))?$"));

impl Zone {
    fn named(name: &str) -> Option<Zone> {
        let Some(offset) = UTC_OFFSET.captures(name) else {
            return tz::load(name).ok().map(Zone::Named);
        };
        let number = |group| offset.get(group).map_or(Some(0), |digits| digits.as_str().parse::<i64>().ok());
        let ahead = (number(2)? * 60 + number(3)?) * 60_000;
        Some(Zone::Offset(if &offset[1] == "-" { -ahead } else { ahead }))
    }

    /// How far the zone's wall clock is ahead of UTC at `at`, in milliseconds.
    fn offset(&self, at: i64) -> i64 {
        match self {
            Zone::Offset(ahead) => *ahead,
            Zone::Named(zone) => i64::from(zone.offset(at)) * 1000,
        }
    }

    /// The instant a wall-clock time, given as the milliseconds a UTC clock showing the same would be at, occurs in the
    /// zone. A time repeated by a daylight-saving change resolves to its first occurrence; a time the change skips
    /// resolves to the later candidate, after the gap.
    fn instant(&self, wall: i64) -> i64 {
        let first = wall - self.offset(wall);
        let second = wall - self.offset(first);
        let occurs = |at: &i64| at + self.offset(*at) == wall;
        [first, second].into_iter().filter(occurs).min().unwrap_or(first.max(second))
    }
}
