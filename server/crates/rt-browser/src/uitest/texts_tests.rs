use domain::UiAccountValue;
use rt_process::ExitResult;

use super::texts::{replace_account_values, side_log, untrusted};
use super::{Screen, ScreenStatus, Side, StepPhase, StepRun, TestRun, TestStatus};

const USERNAME: &str = "member@example.test";
const PASSWORD: &str = "s3cret\"påss";

fn accounts() -> [UiAccountValue; 1] {
    [UiAccountValue { name: "member".into(), username: USERNAME.into(), password: PASSWORD.into() }]
}

#[test]
fn a_long_text_is_cut_without_a_part_of_an_account_value() {
    let limit = 256 * 1024;
    for value in [USERNAME, PASSWORD, r#"s3cret\"påss"#] {
        // The cut is after each of the value's bytes in turn, also within a character.
        for kept in 0..value.len() {
            let start = "x".repeat(limit - kept);
            let cut = untrusted(format!("{start}{value} and more"), &accounts());
            assert!(cut.trim_matches('x').is_empty(), "{kept} bytes of {value} before the cut");
        }
        // A whole value stays for the replacement to find, unless its own end may be the start of another.
        let whole = "x".repeat(limit - value.len()) + value;
        let cut = untrusted(format!("{whole} and more"), &accounts());
        assert!(cut == whole || cut.trim_matches('x').is_empty(), "{value}");
        // A text that was not cut stays whole.
        assert!(untrusted(whole.clone(), &accounts()) == whole);
    }
}

#[test]
fn a_log_that_was_cut_starts_without_a_part_of_an_account_value() {
    // The placeholder is so much shorter that the start of the output is still in the log.
    let password: String = (100..160).map(|n| format!("{n}ß")).collect();
    let placeholder = "[account:member.password]";
    // The second password ends as it starts.
    for password in [password.clone(), format!("{password}1")] {
        let accounts = [UiAccountValue { password: password.clone(), ..accounts()[0].clone() }];
        let rest = |value: &str| format!(" seeded {}", format!("{value},").repeat(30));
        for kept in 0..=password.len() {
            // A cut within a character leaves what is no text.
            let start = String::from_utf8_lossy(&password.as_bytes()[password.len() - kept..]);
            let stdout = format!("{start}{}", rest(&password));
            assert!(stdout.len() >= 8000);
            let log = side_log(&ExitResult { stdout, ..Default::default() }, &accounts);
            let whole = kept == password.len() && log == format!("{placeholder}{}", rest(placeholder));
            assert!(whole || log == rest(placeholder), "{kept} bytes after the cut: {log}");
        }
    }
    // The start of a shorter output was not cut.
    let stdout = "test seeded\n".to_owned();
    assert_eq!(side_log(&ExitResult { stdout: stdout.clone(), ..Default::default() }, &accounts()), stdout);
}

#[test]
fn a_log_is_the_last_2000_bytes_of_both_outputs_from_a_whole_character() {
    let (stdout, stderr) = ("ß".repeat(1500), "error".to_owned());
    let log = side_log(&ExitResult { stdout, stderr, ..Default::default() }, &accounts());
    assert_eq!(log, "ß".repeat(997) + "error");
}

#[test]
fn a_browsers_texts_are_cut_to_the_contracts_characters_after_the_values_are_replaced() {
    // The value would be split by a cut before its replacement.
    let long = |chars: usize| "ß".repeat(chars - 10) + USERNAME + "more";
    let cut = |chars: usize| Some("ß".repeat(chars - 10) + "[account:m");
    let step = StepRun {
        observed: Some(long(500)),
        screen: Some(Screen { status: ScreenStatus::Failed, digest: None, path: Some(long(500)) }),
        ..StepRun::skipped(StepPhase::Test)
    };
    let run = TestRun { status: TestStatus::Failed, reason: None, steps: vec![step] };
    let mut side = Side { browser: Some(long(200)), tests: vec![run], ..Default::default() };
    replace_account_values(&mut side, &accounts());
    let step = &side.tests[0].steps[0];
    assert_eq!(side.browser, cut(200));
    assert_eq!(step.observed, cut(500));
    assert_eq!(step.screen.as_ref().unwrap().path, cut(500));
}
