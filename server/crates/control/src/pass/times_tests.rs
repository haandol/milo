use std::time::Duration;

use crate::pass::times::PassTimes;

const NO_LIMIT: i64 = i64::MAX;

#[test]
fn a_pass_is_timed_by_the_scheduled_instant_it_runs_and_the_next_one() {
    // The instant, the next pass, the handoff and the end.
    for (name, is_scheduled, phase, started, limit, times) in [
        ("at its instant", true, 0, 0, NO_LIMIT, [0, 60_000, 55_000, 60_000]),
        ("started late", true, 0, 12_000, NO_LIMIT, [0, 60_000, 55_000, 60_000]),
        ("started a minute late", true, 0, 72_000, NO_LIMIT, [60_000, 120_000, 115_000, 120_000]),
        ("at its limit", true, 0, 0, 20_000, [0, 60_000, 20_000, 20_000]),
        ("notified", false, 7_000, 7_000, NO_LIMIT, [7_000, 67_000, 62_000, 42_000]),
        ("notified at its limit", false, 7_000, 7_000, 10_000, [7_000, 67_000, 10_000, 10_000]),
    ] {
        let pass = PassTimes::new(is_scheduled, phase, started, limit);
        assert_eq!([pass.instant, pass.next, pass.handoff, pass.end()], times, "{name}");
    }
}

#[test]
fn the_next_scheduled_pass_judges_what_is_due_by_its_handoff() {
    let times = PassTimes::new(true, 0, 0, NO_LIMIT);
    assert_eq!([0, 59_999, 60_000].map(|now| times.horizon(now)), [65_000, 65_000, 125_000]);
}

#[test]
fn a_notified_pass_that_learns_of_a_stop_stays_until_a_scheduled_pass_judged_it_too() {
    let end = |is_scheduled, limit, told: &[(Option<i64>, i64)]| {
        let times = PassTimes::new(is_scheduled, 0, 0, limit);
        for (stop, now) in told {
            times.expect_stop(*stop, *now);
        }
        times.end()
    };
    assert_eq!(end(false, NO_LIMIT, &[(None, 1_000)]), 35_000);
    assert_eq!(end(false, NO_LIMIT, &[(Some(20_000), 1_000)]), 66_000);
    // A later judgement without one does not shorten it.
    assert_eq!(end(false, NO_LIMIT, &[(Some(20_000), 1_000), (None, 20_000)]), 66_000);
    // It stays one interval past its own stay at most, and never past its limit.
    assert_eq!(end(false, NO_LIMIT, &[(Some(99_000), 90_000)]), 100_000);
    assert_eq!(end(false, 50_000, &[(Some(20_000), 1_000)]), 50_000);
    // The next scheduled pass judges what a scheduled one leaves.
    assert_eq!(end(true, NO_LIMIT, &[(Some(70_000), 1_000)]), 60_000);
}

#[test]
fn stops_are_judged_when_one_comes_and_at_least_so_often() {
    let times = PassTimes::new(true, 0, 0, NO_LIMIT);
    let every = Duration::from_secs(10);
    assert_eq!(times.judge_wait(every, 1_000), every);
    assert_eq!([times.next_judgement(50_000, 1_000), times.next_judgement(5_000, 1_000)], [11_000, 5_000]);
    times.expect_stop(Some(4_000), 1_000);
    assert_eq!(times.judge_wait(every, 1_000), Duration::from_secs(3));
    assert_eq!([times.next_judgement(50_000, 1_000), times.next_judgement(3_000, 1_000)], [4_000, 3_000]);
    // One that came already is judged at once, and never in a loop without a wait.
    assert_eq!(times.judge_wait(every, 4_000), Duration::from_millis(1));
    assert_eq!(times.next_judgement(50_000, 6_000), 6_000);
    times.expect_stop(Some(40_000), 6_000);
    assert_eq!(times.judge_wait(every, 6_000), every);
}
