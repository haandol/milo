//! Why a factory definition's check, or the preparation before the checks, is excluded from a baseline's verified
//! checks: it ran out of time, a program it named was missing, the isolation refused a connection it needed, or it
//! simply failed.
//!
//! The judgement reads only how the process ended and a bounded tail of its output; nothing of that output leaves the
//! runner.

use std::sync::LazyLock;
use std::time::Duration;

use cruntime::{HookResult, HookResultHook, HookResultStatus};
use regex::Regex;

use crate::ExitResult;

pub use cruntime::FactoryVerificationOutputCheckReason as Reason;

/// The time limit of a verification check that declares none, always within what remains of the baseline run; a check
/// that declares its own limit runs within that one. Typical test suites end well inside it; a check that hangs, for
/// instance waiting on a service the isolation never lets it reach, is excluded as timed out instead of using up the
/// run, so the other checks and the import still run. Registered checks in a round get the same default.
pub const CHECK_TIMEOUT: Duration = Duration::from_millis(domain::CHECK_TIMEOUT_MS.default as u64);

/// How much of the end of each output stream the classification reads.
pub const OUTPUT_BYTES: usize = 64 * 1024;

/// A program the check or hook named that was not there: the shell's "command not found" (exit 127), or the isolation's
/// failed execvp of an argv check whose program does not exist, on a line of its own. A line ends where a JavaScript
/// multiline `^` and `$` match beside.
static TOOL_MISSING: LazyLock<Regex> = LazyLock::new(|| {
    js::ascii_pattern(
        r"(?i-u:command not found)|(?:\A|[\n\r\x{2028}\x{2029}])bwrap: execvp [^\n]*: No such file or directory(?:[\n\r\x{2028}\x{2029}]|\z)",
    )
});

/// A connection the isolation refused. A check runs in a network namespace of its own whose only interface is its
/// loopback, so a database server, a registry or any other service is unreachable: name resolution fails, and so does a
/// connect, to the loopback too unless the check itself listens there. These are the messages of the C library and of
/// Node, Python, curl and the common database clients; a failure that prints none of them is a plain failure.
///
/// A message is taken in either case of its ASCII letters only: the Kelvin sign is no k and the long s no s.
static NETWORK: LazyLock<Regex> = LazyLock::new(|| {
    js::ascii_pattern(concat!(
        r"\b(?:ENOTFOUND|EAI_AGAIN|ECONNREFUSED|ENETUNREACH|EHOSTUNREACH)\b",
        r"|(?i-u:temporary failure in name resolution|name or service not known|could not resolve host",
        r"|connection refused|network is unreachable|no route to host)",
    ))
});

/// Why a process that did not pass is excluded, from how it ended and the bounded tail of its output: a timeout, then a
/// missing program, then a refused connection; anything else failed.
fn exclusion(code: Option<i32>, timed_out: bool, output: &str) -> Reason {
    if timed_out {
        Reason::TimedOut
    } else if code == Some(127) || TOOL_MISSING.is_match(output) {
        Reason::ToolMissing
    } else if NETWORK.is_match(output) {
        Reason::Network
    } else {
        Reason::Failed
    }
}

/// The reason of a check that ran and did not pass, read from the last [`OUTPUT_BYTES`] of its standard output and of
/// its standard error.
pub fn check_exclusion(result: &ExitResult) -> Reason {
    let output = format!("{}\n{}", tail(&result.stdout), tail(&result.stderr));
    exclusion(result.code, result.timed_out, &output)
}

/// The reason every check gets when a preparation step failed before them. The tool installation failing means the
/// declared tools are missing, unless it ran out of time; the hook is judged like a check, from its kept output.
pub fn preparation_exclusion(step: &HookResult) -> Reason {
    if step.status == HookResultStatus::TimedOut {
        Reason::TimedOut
    } else if step.hook == HookResultHook::InstallTools {
        Reason::ToolMissing
    } else {
        exclusion(None, false, &step.output)
    }
}

/// The last [`OUTPUT_BYTES`] of a stream's UTF-8 bytes, read as text again: each byte the cut left of a character is
/// one U+FFFD.
fn tail(output: &str) -> String {
    let start = output.len().saturating_sub(OUTPUT_BYTES);
    let whole = output.ceil_char_boundary(start);
    let mut tail = String::from(char::REPLACEMENT_CHARACTER).repeat(whole - start);
    tail.push_str(&output[whole..]);
    tail
}

#[cfg(test)]
#[path = "factory_verification_tests.rs"]
mod factory_verification_tests;
