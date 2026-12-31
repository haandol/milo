use cruntime::{RuntimeWorkResultRateLimits, RuntimeWorkResultRateLimitsWindow, RuntimeWorkResultUsage};
use jsjson::{Object, Value, obj};
use rt_codex::output::{Output, ThreadTokenTotals, merge_rate_limits, parse};

fn lines(events: impl IntoIterator<Item = Object>) -> String {
    events.into_iter().map(|event| event.to_json() + "\n").collect()
}

fn json(text: &str) -> Value {
    jsjson::parse(text).unwrap()
}

fn item(kind: &str, text: impl Into<Value>) -> Object {
    obj! { "type" => "item.completed", "item" => obj! { "type" => kind, "text" => text } }
}

fn turn(input: impl Into<Value>, output: impl Into<Value>) -> Object {
    obj! { "type" => "turn.completed", "usage" => obj! { "input_tokens" => input, "output_tokens" => output } }
}

fn usage(input_tokens: i64, output_tokens: i64) -> Option<RuntimeWorkResultUsage> {
    Some(RuntimeWorkResultUsage { input_tokens, output_tokens, ..Default::default() })
}

#[test]
fn streamed_reasoning_is_kept_out_and_malformed_final_data_rejected() {
    let output = lines([item("reasoning", "never-return-this")]) + "malformed\n" + &lines([turn(-1, 2)]);
    assert_eq!(parse(&output), Output::default());
}

#[test]
fn the_final_answer_and_the_turn_s_usage_are_read() {
    let answer = r#"{"kind":"change","summary":"Answer updated."}"#;
    let output = parse(&lines([item("agent_message", answer), turn(5, 7)]));
    assert_eq!(output, Output { text: answer.to_owned(), usage: usage(5, 7) });
}

#[test]
fn the_last_answer_and_the_last_valid_usage_are_kept() {
    let output = lines([item("agent_message", "first"), turn(3, 5)])
        + "\n   \n[\"item.completed\"]\nnull\n\"text\"\n"
        + &lines([
            item("agent_message", "second"),
            // A message without text, a usage that is not a count and a non-object usage change nothing.
            item("agent_message", 3),
            obj! { "type" => "item.completed", "item" => "agent_message" },
            turn(1.5, 2),
            turn(9_007_199_254_740_992.0, 2),
            turn("4", 2),
            obj! { "type" => "turn.completed", "usage" => "4" },
            obj! { "type" => "turn.completed" },
        ])
        + "{\"type\":\"turn.completed\",\"usage\":{\"input_tokens\":1e400,\"output_tokens\":2}}\n"
        + &lines([
            obj! { "type" => "item.started", "item" => obj! { "type" => "agent_message", "text" => "partial" } },
        ])
        + "\r\n";
    assert_eq!(parse(&output), Output { text: "second".to_owned(), usage: usage(3, 5) });
}

#[test]
fn a_count_is_any_safe_integer_and_cached_input_only_a_part_of_the_input() {
    for (reported, expected) in [
        // The largest safe integer is a count; an exponent that names an integer is one too.
        (r#""input_tokens":9007199254740991,"output_tokens":1e3"#, usage(9_007_199_254_740_991, 1000)),
        (
            r#""input_tokens":30,"cached_input_tokens":12,"output_tokens":4"#,
            usage(30, 4).map(|usage| RuntimeWorkResultUsage { cached_input_tokens: Some(12), ..usage }),
        ),
        (r#""input_tokens":3,"cached_input_tokens":12,"output_tokens":4"#, usage(3, 4)),
    ] {
        let line = format!("{{\"type\":\"turn.completed\",\"usage\":{{{reported}}}}}\r");
        assert_eq!(parse(&line).usage, expected, "{reported}");
    }
}

/// A thread report whose totals name a fifth of the input as cached input.
fn token_usage(input: i64, output: i64) -> Value {
    let total = obj! {
        "inputTokens" => input, "outputTokens" => output, "totalTokens" => input + output,
        "cachedInputTokens" => input / 5, "reasoningOutputTokens" => 0,
    };
    let last = obj! {
        "inputTokens" => 1, "outputTokens" => 1, "totalTokens" => 2, "cachedInputTokens" => 0,
        "reasoningOutputTokens" => 0,
    };
    obj! { "total" => total, "last" => last }.into()
}

fn totals(input_tokens: i64, output_tokens: i64, total_tokens: i64, cached: Option<i64>) -> ThreadTokenTotals {
    ThreadTokenTotals { input_tokens, output_tokens, total_tokens, cached_input_tokens: cached }
}

/// A thread's reports in order, as the session counts them.
fn counted(reports: &[(i64, i64)]) -> ThreadTokenTotals {
    let read = |(input, output): &(i64, i64)| ThreadTokenTotals::read(&token_usage(*input, *output)).unwrap();
    reports.iter().map(read).reduce(ThreadTokenTotals::fold).unwrap()
}

#[test]
fn a_thread_s_absolute_totals_are_counted_not_the_last_response() {
    assert_eq!(counted(&[(10, 3)]), totals(10, 3, 13, Some(2)));
    // Two turns of one thread report their running totals; the last report holds the whole thread.
    assert_eq!(counted(&[(10, 3), (25, 7)]), totals(25, 7, 32, Some(5)));
}

#[test]
fn absolute_totals_are_counted_once_however_often_or_late_they_are_reported() {
    assert_eq!(counted(&[(10, 3), (10, 3), (40, 9), (40, 9), (25, 7)]), totals(40, 9, 49, Some(8)));
    let mixed = totals(5, 1, 6, None).fold(totals(4, 2, 6, None));
    assert_eq!(mixed, totals(5, 2, 6, None), "each total grows on its own");
}

/// A report without cached input, or of more than the input, or of one that is no count, names none; the fold keeps the
/// largest seen and never more than the input.
#[test]
fn cached_input_stays_within_the_input() {
    for (cached, expected) in [
        ("", None),
        (r#","cachedInputTokens":11"#, None),
        (r#","cachedInputTokens":-1"#, None),
        (r#","cachedInputTokens":"4""#, None),
        (r#","cachedInputTokens":10"#, Some(10)),
        (r#","cachedInputTokens":0"#, Some(0)),
    ] {
        let report = format!(r#"{{"total":{{"inputTokens":10,"outputTokens":2,"totalTokens":12{cached}}}}}"#);
        assert_eq!(ThreadTokenTotals::read(&json(&report)), Some(totals(10, 2, 12, expected)), "{report}");
    }
    let cached = totals(10, 1, 11, Some(6));
    let without = totals(12, 1, 13, None);
    assert_eq!(cached.fold(without).cached_input_tokens, Some(6));
    assert_eq!(without.fold(cached).cached_input_tokens, Some(6));
}

#[test]
fn a_malformed_thread_report_is_refused() {
    for report in [
        "null",
        r#""total""#,
        "{}",
        r#"{"total":null}"#,
        r#"{"total":3}"#,
        r#"{"total":[]}"#,
        r#"{"total":{"inputTokens":1,"outputTokens":2}}"#,
        r#"{"total":{"inputTokens":-1,"outputTokens":2,"totalTokens":1}}"#,
        r#"{"total":{"inputTokens":1.5,"outputTokens":2,"totalTokens":3}}"#,
        r#"{"total":{"inputTokens":"1","outputTokens":2,"totalTokens":3}}"#,
        r#"{"last":{"inputTokens":1,"outputTokens":2,"totalTokens":3}}"#,
    ] {
        assert_eq!(ThreadTokenTotals::read(&json(report)), None, "{report}");
    }
    assert_eq!(ThreadTokenTotals::read(&Value::Undefined), None);
}

fn window(name: &str, used: f64) -> RuntimeWorkResultRateLimitsWindow {
    RuntimeWorkResultRateLimitsWindow { name: name.to_owned(), used_percent: Some(used), ..Default::default() }
}

fn merged(previous: &RuntimeWorkResultRateLimits, update: &str, at: i64) -> RuntimeWorkResultRateLimits {
    merge_rate_limits(Some(previous.clone()), &json(update), at).unwrap()
}

fn first(update: &str) -> RuntimeWorkResultRateLimits {
    merge_rate_limits(None, &json(update), 1).unwrap()
}

#[test]
fn the_latest_rate_limit_windows_are_recorded() {
    let update = r#"{"limitId":"codex","primary":{"usedPercent":42,"windowDurationMins":300,"resetsAt":1800000000},
        "secondary":null}"#;
    let expected = RuntimeWorkResultRateLimitsWindow {
        window_minutes: Some(300),
        resets_at: Some(1_800_000_000_000),
        ..window("codex.primary", 42.0)
    };
    let limits = merge_rate_limits(None, &json(update), 1234);
    assert_eq!(limits, Some(RuntimeWorkResultRateLimits { observed_at: 1234, windows: vec![expected] }));
}

#[test]
fn an_update_replaces_the_windows_of_the_same_name_and_keeps_the_others() {
    let snapshot = first(
        r#"{"limitName":"plus","limitId":"codex","primary":{"usedPercent":10},
            "secondary":{"usedPercent":20,"windowDurationMins":10080}}"#,
    );
    let secondary =
        RuntimeWorkResultRateLimitsWindow { window_minutes: Some(10080), ..window("plus.secondary", 20.0) };
    assert_eq!(snapshot.windows, [window("plus.primary", 10.0), secondary.clone()]);
    // A sparse update replaces only its own window, in the place it had.
    let update = r#"{"limitName":"plus","primary":{"usedPercent":150,"windowDurationMins":-1,"resetsAt":1.5}}"#;
    let snapshot = merged(&snapshot, update, 2);
    assert_eq!(snapshot.observed_at, 2);
    assert_eq!(snapshot.windows, [window("plus.primary", 100.0), secondary]);
    // Another limit adds its windows after the ones already recorded; a negative share is none used.
    let snapshot = merged(&snapshot, r#"{"limitName":"","limitId":"other","secondary":{"usedPercent":-5}}"#, 3);
    assert_eq!(snapshot.windows[2..], [window("other.secondary", 0.0)]);
    // An update without any readable window keeps the recorded windows, observed again.
    for update in [r#"{"primary":{"usedPercent":"10"}}"#, r#"{"primary":{"usedPercent":1e400}}"#, "[]"] {
        let again = merged(&snapshot, update, 4);
        assert_eq!((again.observed_at, &again.windows), (4, &snapshot.windows), "{update}");
    }
}

#[test]
fn no_snapshot_is_recorded_without_a_window_and_none_changed_by_an_update_that_is_no_object() {
    let windowless = r#"{"primary":null,"secondary":{"windowDurationMins":5}}"#;
    for update in ["null", r#""limits""#, "7", "{}", windowless, "[]"] {
        assert_eq!(merge_rate_limits(None, &json(update), 1), None, "{update}");
    }
    let previous = first(r#"{"primary":{"usedPercent":1}}"#);
    for update in [json(r#""limits""#), json("null"), Value::Undefined] {
        assert_eq!(merge_rate_limits(Some(previous.clone()), &update, 2), Some(previous.clone()));
    }
}

#[test]
fn names_windows_and_reset_times_are_bounded() {
    let limited =
        |name: &str| first(&obj! { "limitName" => name, "primary" => obj! { "usedPercent" => 1 } }.to_json());
    assert_eq!(limited(&"l".repeat(95)).windows[0].name, "l".repeat(90) + ".primary");
    // A name is bounded in UTF-16 units, and a character the bound would split is left out whole.
    assert_eq!(limited(&"😀".repeat(50)).windows[0].name, "😀".repeat(45) + ".primary");
    assert_eq!(
        limited(&("l".to_owned() + &"😀".repeat(50))).windows[0].name,
        "l".to_owned() + &"😀".repeat(44) + ".primary"
    );
    // A reset time whose milliseconds are not a safe integer is unknown.
    let reset = |seconds: i64| {
        let update = obj! { "primary" => obj! { "usedPercent" => 1, "resetsAt" => seconds } };
        first(&update.to_json()).windows[0].resets_at
    };
    assert_eq!(reset(9_007_199_254_741), None);
    assert_eq!(reset(9_007_199_254_740_991), None);
    assert_eq!(reset(9_007_199_254), Some(9_007_199_254_000));
    // Only the latest sixteen windows are kept.
    let mut snapshot = None;
    for (at, limit) in ('a'..='j').enumerate() {
        let used = |percent: i64| obj! { "usedPercent" => percent };
        let update = obj! { "limitId" => format!("limit-{limit}"), "primary" => used(1), "secondary" => used(2) };
        snapshot = merge_rate_limits(snapshot, &update.into(), at as i64);
    }
    let windows = snapshot.unwrap().windows;
    assert_eq!(windows.len(), 16);
    assert_eq!((&*windows[0].name, &*windows[15].name), ("limit-c.primary", "limit-j.secondary"));
}
