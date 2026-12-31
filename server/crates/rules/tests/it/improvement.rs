use std::slice::from_ref;

use cruntime::{PatternSchedule, PatternScheduleUnit};
use cstore::{
    BusinessScenario, ScenarioVerification, ScenarioVerificationKind, Source, TicketReviewScenarioBehavior,
};
use jsjson::{Object, Value, obj};
use rules::improvement::*;

use crate::support::{cases, recorded, texts};

#[test]
fn a_later_iteration_keeps_every_required_scenario_and_its_behavior_marking() {
    let required = BusinessScenario {
        id: "lookup".to_owned(),
        criterion: "Only authorized users read an order.".to_owned(),
        input: "An authorized lookup.".to_owned(),
        expected_outcome: "The permitted order.".to_owned(),
        behavior: Some(TicketReviewScenarioBehavior::Changed),
        rule_ids: texts(&["rule"]),
        check_refs: texts(&["test"]),
        ..BusinessScenario::new(
            Source::Request,
            ScenarioVerification::new(ScenarioVerificationKind::RegisteredCheck, Source::Request),
        )
    };
    let keeps =
        |old: &BusinessScenario, next: &BusinessScenario| scenarios_preserved(from_ref(old), from_ref(next));
    assert!(keeps(&required, &required));
    let unmarked = BusinessScenario { behavior: None, ..required.clone() };
    assert!(keeps(&unmarked, &required), "a new marking is refused");
    let grown = BusinessScenario { check_refs: texts(&["new", "test"]), ..required.clone() };
    assert!(keeps(&required, &grown), "a new reference is refused");

    let marking = Some(TicketReviewScenarioBehavior::Preserved);
    let shrunk = [
        unmarked,
        BusinessScenario { behavior: marking, ..required.clone() },
        BusinessScenario { criterion: "Users read an order.".to_owned(), ..required.clone() },
        BusinessScenario { expected_outcome: "An order.".to_owned(), ..required.clone() },
        BusinessScenario { rule_ids: Vec::new(), ..required.clone() },
        BusinessScenario { check_refs: texts(&["new"]), ..required.clone() },
    ];
    for next in shrunk {
        assert!(!keeps(&required, &next), "{next:?} keeps the required scenario");
    }
    assert!(!scenarios_preserved(&[required], &[]), "a dropped scenario is kept");
}

fn at(time: &str) -> i64 {
    js::date_parse(time) as i64
}

fn pattern(unit: PatternScheduleUnit, time: &str, timezone: &str) -> PatternSchedule {
    PatternSchedule { time: time.to_owned(), timezone: timezone.to_owned(), ..PatternSchedule::new(unit) }
}

#[track_caller]
fn assert_slot(schedule: &PatternSchedule, now: &str, slot: &str) {
    assert_eq!(latest_slot(schedule, at(now)).expect("a valid schedule"), at(slot), "at {now}");
}

#[test]
fn the_latest_daily_slot_is_in_the_schedules_time_zone() {
    // 09:00 in Seoul is 00:00 UTC.
    let daily = pattern(PatternScheduleUnit::Day, "09:00", "Asia/Seoul");
    assert_slot(&daily, "2026-11-25T00:00:00Z", "2026-11-25T00:00:00Z");
    assert_slot(&daily, "2026-11-24T23:59:59Z", "2026-11-24T00:00:00Z");
}

#[test]
fn the_latest_weekly_and_monthly_slots_are_found_across_a_year_boundary() {
    // 2026-11-25 is a Wednesday; the latest Monday 18:30 is 2026-11-23.
    let weekly = PatternSchedule { weekday: Some(1), ..pattern(PatternScheduleUnit::Week, "18:30", "UTC") };
    assert_slot(&weekly, "2026-11-25T12:00:00Z", "2026-11-23T18:30:00Z");
    assert_slot(&weekly, "2026-11-23T18:29:00Z", "2026-11-16T18:30:00Z");
    let monthly = PatternSchedule { month_day: Some(10), ..pattern(PatternScheduleUnit::Month, "08:00", "UTC") };
    assert_slot(&monthly, "2027-01-05T00:00:00Z", "2026-12-10T08:00:00Z");
    assert_slot(&monthly, "2027-01-10T08:00:00Z", "2027-01-10T08:00:00Z");
}

#[test]
fn a_skipped_time_resolves_after_the_gap_and_a_repeated_one_to_its_first_occurrence() {
    // New York skips 02:00–03:00 on 2026-03-08 and repeats 01:00–02:00 on 2026-11-01.
    let skipped = pattern(PatternScheduleUnit::Day, "02:30", "America/New_York");
    assert_slot(&skipped, "2026-03-08T12:00:00Z", "2026-03-08T07:30:00Z");
    let repeated = pattern(PatternScheduleUnit::Day, "01:30", "America/New_York");
    assert_slot(&repeated, "2026-11-01T12:00:00Z", "2026-11-01T05:30:00Z");
}

#[test]
fn a_review_is_due_once_per_slot_and_never_for_a_slot_before_the_schedule_was_set() {
    let schedule =
        Schedule { pattern: pattern(PatternScheduleUnit::Day, "09:00", "UTC"), set_at: at("2026-11-25T10:00:00Z") };
    let due = |last_period_end, now| review_due(&schedule, last_period_end, at(now)).expect("a valid schedule");
    let slot = at("2026-11-26T09:00:00Z");
    assert_eq!(due(None, "2026-11-25T11:00:00Z"), None, "due for the slot before the schedule was set");
    assert_eq!(due(None, "2026-11-26T09:00:30Z"), Some(slot));
    assert_eq!(due(Some(slot), "2026-11-26T15:00:00Z"), None, "due twice");
}

#[test]
fn only_a_complete_schedule_in_a_known_zone_is_accepted() {
    let valid = obj! { "unit" => "week", "time" => "07:05", "timezone" => "Asia/Tokyo", "weekday" => 0 };
    let with = |name: &str, value: Value| valid.clone().with(name, value);
    let accepted = |schedule: Object| cruntime::check("patternSchedule", &schedule.into()).is_ok();
    assert!(accepted(valid.clone()));
    let refused = [
        with("timezone", "Mars/Olympus".into()),
        with("weekday", Value::Undefined),
        with("unit", "day".into()),
        with("time", "24:00".into()),
        with("extra", true.into()),
        obj! { "unit" => "month", "time" => "07:05", "timezone" => "UTC", "monthDay" => 29 },
    ];
    for schedule in refused {
        assert!(!accepted(schedule.clone()), "{schedule:?} is accepted");
    }
}

#[test]
fn a_schedule_the_contract_refuses_has_no_slot() {
    let day = |time, timezone| pattern(PatternScheduleUnit::Day, time, timezone);
    let refused = [
        day("07:05", "Mars/Olympus"),
        day("07:05", "Local"),
        day("07:05", ""),
        day("24:00", "UTC"),
        day("7:05", "UTC"),
        day("07:60", "UTC"),
        day("시:05", "UTC"),
        pattern(PatternScheduleUnit::Week, "07:05", "UTC"),
        PatternSchedule { month_day: Some(29), ..pattern(PatternScheduleUnit::Month, "07:05", "UTC") },
    ];
    for schedule in refused {
        let error = latest_slot(&schedule, 0).expect_err("a refused schedule has a slot");
        assert!(error.has::<InvalidSchedule>(), "{schedule:?}: {error}");
    }
}

/// The recording holds the slots JavaScript's Intl gives schedules around every daylight-saving change of 2026 in many
/// zones, and around month ends, year ends and the 2028 leap day, with the offsets its time zone database gives each
/// zone over those dates. A zone this process's database reads with other offsets (another version of the database) is
/// reported and its slots are not compared, since they are meant to follow the database.
#[test]
fn slots_are_the_recorded_instants_in_every_zone_read_with_the_recorded_offsets() {
    let recording = recorded("schedules.json");
    let offsets = recording.member("offsets");
    let mut same = Vec::new();
    for (name, table) in offsets.member("zones").as_object().expect("zones").iter() {
        let name = name.lossy();
        // A UTC offset is no zone of the database: it is read the same everywhere.
        match tz::load(&name) {
            Ok(zone) if !reads_as_recorded(&zone, table, offsets) => {
                eprintln!("{name}: this time zone database gives other offsets than the recorded one");
            }
            Err(_) if !name.starts_with(['+', '-']) => panic!("{name} is unknown"),
            _ => same.push(name.into_owned()),
        }
    }
    let mut compared = 0;
    for case in cases(&recording, "cases") {
        let schedule: PatternSchedule = jsjson::from_value(case.member("schedule").clone()).expect("a schedule");
        if !same.contains(&schedule.timezone) {
            continue;
        }
        let list = |name: &str| case.array(name).expect(name).iter().map(minutes);
        for (after, before) in list("nows").zip(list("before")) {
            let now = minutes(case.member("from")) + after;
            let slot = latest_slot(&schedule, now).expect("a valid schedule");
            assert_eq!(slot, now - before, "{schedule:?} at {now}");
            compared += 1;
        }
    }
    assert!(compared > 20_000, "only {compared} slots were compared");
}

/// A recorded number of minutes, in milliseconds.
fn minutes(value: &Value) -> i64 {
    value.as_number().expect("a number of minutes") as i64 * 60_000
}

/// Whether the zone has the recorded offsets at every hour of the recorded dates and on both sides of every change.
fn reads_as_recorded(zone: &tz::Zone, table: &Value, offsets: &Value) -> bool {
    let start = table.member("start").as_number().expect("the first offset");
    let changes: Vec<(i64, f64)> = table
        .member("changes")
        .as_array()
        .expect("changes")
        .iter()
        .map(|change| {
            let change = change.as_array().expect("a time and an offset");
            (minutes(&change[0]), change[1].as_number().expect("an offset"))
        })
        .collect();
    let recorded = |at: i64| changes.iter().rev().find(|change| change.0 <= at).map_or(start, |change| change.1);
    let hours = (minutes(offsets.member("from"))..minutes(offsets.member("to"))).step_by(3_600_000);
    let edges = changes.iter().flat_map(|change| [change.0, change.0 - 60_000]);
    hours.chain(edges).all(|at| f64::from(zone.offset(at)) == recorded(at))
}
