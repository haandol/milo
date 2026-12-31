use std::time::Duration;

use cruntime::Check;

use crate::checks::{DEFAULT_CHECK_TIMEOUT, duration_text, limit_of, tail};

const SECOND: Duration = Duration::from_secs(1);
const MINUTE: Duration = Duration::from_secs(60);

fn check(name: &str, command: &str, timeout_ms: Option<i64>) -> Check {
    Check { name: name.to_owned(), command: vec![command.to_owned()], timeout_ms, ..Check::default() }
}

#[test]
fn a_check_s_limit_is_its_own_or_the_registered_one_s_within_the_definition_s_range() {
    assert_eq!(DEFAULT_CHECK_TIMEOUT, 15 * MINUTE);
    let registered = [check("registered", "c", Some(90_000))];
    let limit = |check: &Check| limit_of(&registered, check, MINUTE);
    assert_eq!(limit(&check("low", "a", Some(1))), SECOND);
    assert_eq!(limit(&check("high", "b", Some(10_000_000))), 60 * MINUTE);
    assert_eq!(limit(&check("registered", "c", None)), 90 * SECOND);
    assert_eq!(limit(&check("registered", "d", None)), MINUTE, "another command is another check");
}

#[test]
fn a_time_limit_is_named_in_its_largest_whole_unit() {
    for (limit, expected) in [
        (SECOND, "1 second"),
        (15 * MINUTE, "15 minutes"),
        (Duration::from_millis(1500), "1500 milliseconds"),
        (90 * SECOND, "90 seconds"),
    ] {
        assert_eq!(duration_text(limit), expected);
    }
}

#[test]
fn a_tail_never_splits_a_character() {
    assert_eq!(tail("abcdef", 4), "cdef");
    assert_eq!(tail("x😀y", 2), "y");
    assert_eq!(tail("x😀y", 3), "😀y");
    assert_eq!(tail(&format!("{}끝", "가".repeat(10_000)), 3), "가가끝");
    assert_eq!((tail("short", 10), tail("any", 0)), ("short", ""));
}
