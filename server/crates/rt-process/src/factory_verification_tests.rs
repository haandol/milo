use cruntime::{HookResult, HookResultHook, HookResultStatus};

use super::*;

/// A check that ran to its end with exit code 1.
fn failed() -> ExitResult {
    ExitResult { code: Some(1), terminated: true, ..ExitResult::default() }
}

fn printed(stderr: &str) -> ExitResult {
    ExitResult { stderr: stderr.to_owned(), ..failed() }
}

#[test]
fn how_a_check_ended_is_its_exclusion_reason() {
    let refused =
        r#"psycopg2.OperationalError: connection to server at "localhost", port 5432 failed: Connection refused"#;
    for (result, reason) in [
        (ExitResult { timed_out: true, code: None, ..failed() }, Reason::TimedOut),
        (ExitResult { code: Some(127), ..printed("sh: 1: pytest: not found") }, Reason::ToolMissing),
        (printed("bash: line 1: go: command not found"), Reason::ToolMissing),
        (printed("bwrap: execvp not-installed-anywhere: No such file or directory\n"), Reason::ToolMissing),
        (printed("getaddrinfo ENOTFOUND registry.npmjs.org"), Reason::Network),
        (printed("getaddrinfo EAI_AGAIN db"), Reason::Network),
        (ExitResult { stdout: refused.to_owned(), ..failed() }, Reason::Network),
        (printed("connect ENETUNREACH 127.0.0.1:6379"), Reason::Network),
        (printed("Error: connect ECONNREFUSED 127.0.0.1:5999\n"), Reason::Network),
        (printed("curl: (6) Could not resolve host: example.com"), Reason::Network),
        (printed("Temporary failure in name resolution"), Reason::Network),
        (ExitResult { stdout: "AssertionError: expected 1 to equal 2".to_owned(), ..failed() }, Reason::Failed),
        (ExitResult { code: Some(2), ..failed() }, Reason::Failed),
    ] {
        assert_eq!(check_exclusion(&result), reason, "{}{}", result.stdout, result.stderr);
    }
}

#[test]
fn only_the_bounded_tail_of_the_output_is_read() {
    let filler = "x".repeat(200 * 1024);
    let early = ExitResult { stdout: format!("ECONNREFUSED\n{filler}"), ..failed() };
    assert_eq!(check_exclusion(&early), Reason::Failed);
    let late = ExitResult { stdout: format!("{filler}\nECONNREFUSED"), ..failed() };
    assert_eq!(check_exclusion(&late), Reason::Network);
}

#[test]
fn a_tail_cut_inside_a_character_replaces_what_is_left_of_it_and_keeps_the_rest() {
    let message = "\nconnect ECONNREFUSED 127.0.0.1:5999";
    let cut = tail(&format!("{}{message}", "줄".repeat(OUTPUT_BYTES)));
    // The kept bytes begin with the last byte or the last two of a character of three bytes.
    let broken = (OUTPUT_BYTES - message.len()) % 3;
    assert!(broken > 0);
    assert!(cut.ends_with(message));
    assert!(cut.starts_with(&format!("{}줄", "\u{FFFD}".repeat(broken))));
    assert_eq!(tail("short"), "short");
    assert_eq!(tail(&"x".repeat(OUTPUT_BYTES)).len(), OUTPUT_BYTES);
}

#[test]
fn a_message_is_read_as_the_isolation_and_the_programs_print_it() {
    for (output, reason) in [
        ("bwrap: execvp go: No such file or directory", Reason::ToolMissing),
        ("first\r\nbwrap: execvp go: No such file or directory\r\nlast", Reason::ToolMissing),
        ("first\u{2028}bwrap: execvp go: No such file or directory\u{2029}", Reason::ToolMissing),
        ("x bwrap: execvp go: No such file or directory", Reason::Failed),
        ("bwrap: execvp go: No such file or directory.", Reason::Failed),
        ("bwrap: execvp go\nx: No such file or directory", Reason::Failed),
        ("BWRAP: execvp go: no such file or directory", Reason::Failed),
        ("sh: COMMAND NOT FOUND", Reason::ToolMissing),
        ("econnrefused", Reason::Failed),
        ("XECONNREFUSED", Reason::Failed),
        ("(ECONNREFUSED)", Reason::Network),
        ("줄ECONNREFUSED줄", Reason::Network),
        ("NO ROUTE TO HOST", Reason::Network),
        ("network is unreachable", Reason::Network),
        ("Name or service not known", Reason::Network),
        ("connection re\u{17f}used", Reason::Failed),
        ("name or service not \u{212a}nown", Reason::Failed),
        ("command not found and Temporary failure in name resolution too", Reason::ToolMissing),
    ] {
        assert_eq!(exclusion(Some(1), false, output), reason, "{output}");
    }
    assert_eq!(exclusion(Some(127), true, "ECONNREFUSED"), Reason::TimedOut, "a timeout comes first");
    assert_eq!(exclusion(Some(127), false, "ECONNREFUSED"), Reason::ToolMissing, "a missing program comes second");
}

/// A failed tool installation excludes every check as missing its tools, unless it ran out of time; a failed or slow
/// hook is judged like a check.
#[test]
fn every_check_is_excluded_with_the_failed_preparation_s_reason() {
    use HookResultHook::{AfterCreate, InstallTools};
    use HookResultStatus::{Failed, TimedOut};
    for (hook, status, output, reason) in [
        (InstallTools, Failed, "mise ERROR failed to fetch fakenode@24-unreachable", Reason::ToolMissing),
        (InstallTools, Failed, "connect ECONNREFUSED", Reason::ToolMissing),
        (InstallTools, TimedOut, "", Reason::TimedOut),
        (AfterCreate, Failed, "", Reason::Failed),
        (AfterCreate, TimedOut, "", Reason::TimedOut),
        (AfterCreate, Failed, "npm ERR! getaddrinfo ENOTFOUND registry.npmjs.org", Reason::Network),
        (AfterCreate, Failed, "sh: 1: pip: command not found", Reason::ToolMissing),
    ] {
        let step = HookResult { output: output.to_owned(), ..HookResult::new(hook, status) };
        assert_eq!(preparation_exclusion(&step), reason, "{hook} {status}: {output}");
    }
}

#[test]
fn each_check_gets_fifteen_minutes_by_default() {
    assert_eq!(CHECK_TIMEOUT, Duration::from_secs(15 * 60));
}
