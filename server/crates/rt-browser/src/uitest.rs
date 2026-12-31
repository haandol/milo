//! Runs one side (the base or the candidate) of a UI test report: the side's application, its seed and headless
//! Chromium in one isolated command, and the declared steps of each test, driven from the runner over the browser's
//! DevTools pipe.
//!
//! The report is review evidence only. Nothing here fails an evaluation: a side that cannot start, a step that fails and a
//! browser that misbehaves are results, and only an unconfirmed process end is an error. The application, the seed and the
//! browser share one isolation, so every byte the browser sends is untrusted. No account value leaves a side: its log,
//! the observed texts and the page addresses it answers name the accounts by placeholder.

mod plan;
mod script;
mod steps;
#[cfg(test)]
mod steps_tests;
mod texts;
#[cfg(test)]
mod texts_tests;

use std::collections::BTreeMap;
use std::fmt;
use std::io;
use std::os::fd::OwnedFd;
use std::path::Path;
use std::time::Duration;

use base::Result;
use cruntime::{FactorySettingsUiTestLogin, RuntimeError, UiTest};
use ctx::Ctx;
use domain::{UI_TEST_SEED_SECONDS, UiAccountValue, accounts_json};
use rt_process::{ExitResult, RuntimeFailure};
use rt_sandbox::sandbox::{CommandOptions, Isolation, Tools};
use serde::Serialize;
use tokio::net::unix::pipe;
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;

use crate::cdp::Connection;
use steps::Driver;

#[doc(hidden)]
pub use script::script;

/// Why a test did not pass or did not run.
pub use cruntime::RuntimeWorkResultUiReportResultEReason as TestReason;
pub use cruntime::RuntimeWorkResultUiReportResultEStatus as TestStatus;
/// Why a step did not pass.
pub use cruntime::RuntimeWorkResultUiReportResultEStepFailure as StepFailure;
/// Whether a step belongs to the declared login or to the test itself.
pub use cruntime::RuntimeWorkResultUiReportResultEStepPhase as StepPhase;
/// What became of a step's capture: captured, omitted as it is over the size limit, or failed.
pub use cruntime::RuntimeWorkResultUiReportResultEStepScreenStatus as ScreenStatus;
pub use cruntime::RuntimeWorkResultUiReportResultEStepStatus as StepStatus;
/// Why a side did not run, or stopped.
pub use cruntime::RuntimeWorkResultUiReportSidesEReason as SideReason;

/// How long a step waits for its target.
const STEP_WAIT: Duration = Duration::from_secs(5);

/// How long a `waitFor` step waits.
const WAIT_FOR_LIMIT: Duration = Duration::from_secs(10);

/// How long a navigation waits for its page's load.
const LOAD_LIMIT: Duration = Duration::from_secs(15);

/// The most the steps of all of a side's tests take together.
pub const SIDE_STEPS: Duration = Duration::from_secs(5 * 60);

/// How long the browser has to answer once the seed ended.
pub const BROWSER_START: Duration = Duration::from_secs(30);

/// How long the side's command has to end once its tests ran.
const CLOSE_LIMIT: Duration = Duration::from_secs(10);

/// The size in CSS pixels of the page every test runs in, as the probe writer is told.
pub const VIEWPORT_WIDTH: i32 = 1280;
pub const VIEWPORT_HEIGHT: i32 = 800;

/// How long a side's application has for its port unless the preview names a time, as for a preview.
pub const READY_SECONDS: i64 = 30;

/// The headless Chromium a side starts: the browser itself, not Debian's `/usr/bin/chromium` launcher, which reads
/// `/etc/chromium.d`, a directory the isolation does not show, and so ends before the browser starts.
pub const BROWSER_EXECUTABLE: &str = "/usr/lib/chromium/chromium";

/// The bound on one message of the browser: room for the largest capture in base64 and for the accessibility tree of a page
/// with some 20,000 elements, of which each takes about 700 bytes.
const MESSAGE_BYTES: usize = 16 * 1024 * 1024;

/// How a side starts its application and seeds it: the preview's command, port and ready seconds, and the UI test's seed,
/// seed time limit, accounts and declared login.
#[derive(Clone, Debug)]
pub struct Launch {
    pub command: Vec<String>,
    pub port: i64,
    pub ready_seconds: i64,
    /// Without words there is no seed.
    pub seed: Vec<String>,
    pub seed_seconds: i64,
    pub accounts: Vec<UiAccountValue>,
    pub login: Option<FactorySettingsUiTestLogin>,
    pub browser: String,
}

impl Default for Launch {
    /// The default times and browser, and nothing to start.
    fn default() -> Launch {
        Launch {
            command: Vec::new(),
            port: 0,
            ready_seconds: READY_SECONDS,
            seed: Vec::new(),
            seed_seconds: UI_TEST_SEED_SECONDS.default,
            accounts: Vec::new(),
            login: None,
            browser: BROWSER_EXECUTABLE.to_owned(),
        }
    }
}

impl Launch {
    /// The most the application's start and its seed take.
    pub fn start_limit(&self) -> Duration {
        Duration::from_secs(self.ready_seconds.saturating_add(self.seed_seconds).max(0).unsigned_abs())
    }
}

/// What one side of a UI test report ran.
#[derive(Clone, Default, PartialEq)]
pub struct Side {
    /// The browser answered, so its tests could run.
    pub ran: bool,
    pub reason: Option<SideReason>,
    /// The tail of what the seed and the side's script wrote.
    pub log: String,
    /// The browser's name and version.
    pub browser: Option<String>,
    /// One run per test, in order.
    pub tests: Vec<TestRun>,
    /// The captured PNGs by their SHA-256 digest in hexadecimal, which the steps' screens name.
    pub shots: BTreeMap<String, Vec<u8>>,
}

/// One test's run on a side: its declared login's steps, then its own.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct TestRun {
    pub status: TestStatus,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<TestReason>,
    pub steps: Vec<StepRun>,
}

/// One step's result.
#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct StepRun {
    pub phase: StepPhase,
    pub status: StepStatus,
    pub duration_ms: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub failure: Option<StepFailure>,
    /// What the page showed instead, when that helps a reviewer: untrusted text of the application.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub observed: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub screen: Option<Screen>,
}

/// A step's capture.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Screen {
    pub status: ScreenStatus,
    /// Names a captured PNG in [`Side::shots`].
    #[serde(skip_serializing_if = "Option::is_none")]
    pub digest: Option<String>,
    /// The page's address within the application when it was taken.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
}

impl fmt::Debug for Side {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Side")
            .field("ran", &self.ran)
            .field("reason", &self.reason)
            .field("log", &self.log)
            .field("browser", &self.browser)
            .field("tests", &self.tests)
            .field("shots", &self.shots.keys())
            .finish()
    }
}

impl TestRun {
    /// A test that ran no step, for this reason.
    pub fn not_run(reason: TestReason) -> TestRun {
        TestRun { status: TestStatus::NotRun, reason: Some(reason), steps: Vec::new() }
    }
}

impl StepRun {
    fn skipped(phase: StepPhase) -> StepRun {
        let status = StepStatus::Skipped;
        StepRun { phase, status, duration_ms: 0, failure: None, observed: None, screen: None }
    }
}

/// Runs the tests on one side: the launch's application, seed and browser start in the workspace in one command with only
/// a loopback, the side's dependency cache and the tools, and with the browser's pipe on the descriptors 3 and 4. Once the
/// browser answered, each test runs in a browser context of its own, the declared login first for a test that names an
/// account. The steps of all tests take at most `limit`; a test that cannot start in it is not run for `time_exhausted`.
/// The side's time ends with the context's deadline.
///
/// A side that never reached its browser did not run and has its reason. The only error is `outcome_unknown`, for a command
/// whose end was not confirmed. It is awaited to its end: the command is only over then.
pub async fn run_side(
    ctx: &Ctx,
    isolation: &dyn Isolation,
    workspace: &Path,
    launch: &Launch,
    tools: Option<&Tools>,
    tests: &[UiTest],
    limit: Duration,
) -> Result<Side> {
    let not_started = |reason, log| Side {
        reason: Some(reason),
        log,
        tests: tests.iter().map(|_| TestRun::not_run(TestReason::SideNotRun)).collect(),
        ..Side::default()
    };
    let start = launch.start_limit() + BROWSER_START;
    let left = ctx.deadline().map(|deadline| deadline.saturating_duration_since(Instant::now()));
    let timeout = left.unwrap_or(Duration::MAX).min(start + limit + CLOSE_LIMIT);
    if ctx.is_ended() || timeout.is_zero() {
        return Ok(not_started(SideReason::TimeExhausted, String::new()));
    }
    let Ok((connection, extra_files)) = browser_pipes() else {
        return Ok(not_started(SideReason::BrowserFailed, String::new()));
    };

    let (command_ctx, stop) = ctx.with_cancel();
    let ended = CancellationToken::new();
    let command = async {
        let command = ["bash", "-c", &script(launch)].map(str::to_owned);
        let options = CommandOptions {
            timeout,
            loopback: true,
            tools: tools.cloned(),
            dependency_cache: true,
            input: accounts_json(&launch.accounts),
            extra_files,
            ..CommandOptions::default()
        };
        let end = isolation.command(&command_ctx, workspace, &command, options).await;
        ended.cancel();
        end
    };
    let drive = async {
        let Ok(browser) = connection.product(&ctx.with_timeout(start)).await else {
            stop.cancel();
            connection.close();
            return None;
        };
        let mut driver = Driver::new(&connection, launch);
        let tests = driver.run(&ctx.with_timeout(limit), tests).await;
        let closing = ctx.without_cancel().with_timeout(CLOSE_LIMIT);
        if !driver.lost {
            // A browser that does not close is stopped with the command.
            let _ = connection.close_browser(&closing).await;
        }
        if closing.run(ended.cancelled()).await.is_err() {
            stop.cancel();
        }
        connection.close();
        Some((browser, tests, driver))
    };
    let (end, driven) = tokio::join!(command, drive);

    let end = match end {
        Err(error) if RuntimeFailure::code_of(&error) == Some(RuntimeError::OutcomeUnknown) => return Err(error),
        Ok(result) if !result.terminated => return Err(RuntimeFailure(RuntimeError::OutcomeUnknown).into()),
        end => end,
    };
    let log = end.as_ref().map(|result| texts::side_log(result, &launch.accounts)).unwrap_or_default();
    let Some((browser, tests, driver)) = driven else {
        return Ok(not_started(not_started_reason(ctx, &end), log));
    };
    let mut side = Side {
        ran: true,
        reason: driver.lost.then(|| lost_reason(ctx, &end)),
        log,
        browser: Some(texts::untrusted(browser, &launch.accounts)).filter(|browser| !browser.is_empty()),
        tests,
        shots: driver.shots,
    };
    texts::replace_account_values(&mut side, &launch.accounts);
    Ok(side)
}

/// A connection to a browser that has not started, and the ends of its pipes the browser is started with: it reads
/// commands from the first and answers on the second.
fn browser_pipes() -> io::Result<(Connection, Vec<OwnedFd>)> {
    let (command_reader, command_writer) = io::pipe()?;
    let (reply_reader, reply_writer) = io::pipe()?;
    let commands = pipe::Sender::from_owned_fd(command_writer.into())?;
    let replies = pipe::Receiver::from_owned_fd(reply_reader.into())?;
    let connection = Connection::open(commands, replies, MESSAGE_BYTES);
    Ok((connection, vec![command_reader.into(), reply_writer.into()]))
}

/// Why a side whose browser never answered did not run.
fn not_started_reason(ctx: &Ctx, end: &Result<ExitResult>) -> SideReason {
    match end {
        Err(error) => match RuntimeFailure::code_of(error) {
            Some(RuntimeError::BudgetExhausted | RuntimeError::Cancelled) => SideReason::TimeExhausted,
            _ => SideReason::BrowserFailed,
        },
        Ok(result) => result.code.and_then(script::ended_early).unwrap_or_else(|| lost_reason(ctx, end)),
    }
}

/// Why a side's browser was gone before its time. The side's command ends with the context's deadline at the latest: a
/// side cut by it ran out of the evaluation's time rather than its own.
fn lost_reason(ctx: &Ctx, end: &Result<ExitResult>) -> SideReason {
    if ctx.is_ended() {
        SideReason::TimeExhausted
    } else if end.as_ref().is_ok_and(|result| result.timed_out) {
        SideReason::TimedOut
    } else {
        SideReason::BrowserFailed
    }
}
