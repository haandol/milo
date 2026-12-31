//! An evaluation's UI test lane: the tests its writer wrote, run on the fixed base and on the candidate. Its report is
//! review evidence only: a side that cannot start, a step that fails and a browser that misbehaves are its results.

use std::collections::{BTreeMap, HashSet};
use std::time::Duration;

use base::Result;
use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use cruntime::{
    Change, FactoryHooks, FactorySettingsPreview, FactorySettingsUiTest, HookResult, HookResultHook,
    HookResultStatus, RuntimeError, RuntimeWorkInput, RuntimeWorkResultUiReport as UiReport,
    RuntimeWorkResultUiReportScreen as Capture, RuntimeWorkResultUiReportSkipReason as SkipReason,
    RuntimeWorkResultUiReportStatus as ReportStatus, UI_SCREENS_MAX, UiTest,
};
use ctx::Ctx;
use domain::{FACTORY_HOOK_TIMEOUT_MS, UiAccountValue};
use fingerprint::fingerprint;
use rt_browser::uitest::{
    BROWSER_START, Launch, SIDE_STEPS, ScreenStatus, SideReason, TestReason, TestRun, VIEWPORT_HEIGHT,
    VIEWPORT_WIDTH, run_side,
};
use rt_evidence::evaluationfiles::{UiTestScope, WrittenUiTests};
use rt_process::TERMINATION_GRACE;
use rt_prompts::{UI_TEST_LIMITS, UiAccount, UiViewport};
use rt_sandbox::hooks::{Process, run_hook, timeout};
use rt_workspace::prepare;
use serde::Serialize;
use tokio::time::Instant;

use crate::candidates;
use crate::failure::{failure, is_fatal};
use crate::hooks::script;
use crate::round::Round;
use crate::runner::private_directory;

/// What the lane leaves of the round: the time its processes have to end once stopped, so the evaluation it follows
/// always returns its verdict.
const RESERVE: Duration = Duration::from_millis(2 * TERMINATION_GRACE.as_millis() as u64);

/// The least time a side needs past its application's ready and seed seconds to be started at all.
const SIDE_MINIMUM: Duration = Duration::from_secs(60);

/// What a started side has past its steps' limit, for the browser to start and to close.
const SIDE_SLACK: Duration = Duration::from_secs(BROWSER_START.as_secs() + 30);

/// The account fields a UI test's fill step may name.
const ACCOUNT_FIELDS: [&str; 2] = ["username", "password"];

/// The lane of a profile that declares both a preview, the application the lane starts, and a UI test, its seed,
/// accounts and declared login.
pub(crate) struct UiLane<'w> {
    preview: &'w FactorySettingsPreview,
    test: &'w FactorySettingsUiTest,
    hooks: Option<&'w FactoryHooks>,
    /// The names of the declared test accounts, in name order.
    accounts: Vec<String>,
}

impl<'w> UiLane<'w> {
    /// The lane of the work; None when the profile declares no preview or no UI test, or the run replays a benchmark
    /// case: a replay compares arms by their assessments alone, so it runs no UI test.
    pub fn of(work: &'w RuntimeWorkInput) -> Option<UiLane<'w>> {
        let factory = work.run.profile.factory.as_ref()?;
        let (preview, test) = (factory.preview.as_ref()?, factory.ui_test.as_ref()?);
        if work.run.benchmark.is_some() {
            return None;
        }
        let mut accounts: Vec<String> =
            test.accounts.iter().flat_map(|accounts| accounts.iter()).map(|(name, _)| name.to_string()).collect();
        accounts.sort_unstable();
        accounts.dedup();
        Some(UiLane { preview, test, hooks: factory.hooks.as_ref(), accounts })
    }

    /// What a UI test may name.
    pub fn scope<'l>(&'l self, scenarios: &'l [String]) -> UiTestScope<'l> {
        UiTestScope { scenarios, accounts: &self.accounts, login: self.test.login.is_some() }
    }

    /// What the probe writer learns of the lane: the routes, the accounts by name and fields, whether a sign-in is
    /// declared, the viewport and the limits. No account value and nothing of the declared sign-in's route or targets is
    /// in it.
    pub fn prompt(&self) -> rt_prompts::UiLane {
        let account =
            |name: &String| UiAccount { name: name.clone(), fields: ACCOUNT_FIELDS.map(Into::into).into() };
        rt_prompts::UiLane {
            routes: self.preview.routes.clone(),
            accounts: self.accounts.iter().map(account).collect(),
            login: self.test.login.is_some(),
            viewport: UiViewport { width: VIEWPORT_WIDTH.unsigned_abs(), height: VIEWPORT_HEIGHT.unsigned_abs() },
            limits: UI_TEST_LIMITS,
        }
    }

    /// How each side starts the preview's application and seeds it.
    fn launch(&self) -> Launch {
        let accounts = self.test.accounts.iter().flat_map(|accounts| accounts.iter());
        let accounts = accounts.map(|(name, account)| UiAccountValue {
            name: name.to_string(),
            username: account.username.clone(),
            password: account.password.clone(),
        });
        let default = Launch::default();
        Launch {
            command: self.preview.command.clone(),
            port: self.preview.port,
            ready_seconds: self.preview.ready_seconds.unwrap_or(default.ready_seconds),
            seed: self.test.seed.clone().unwrap_or_default(),
            seed_seconds: self.test.seed_seconds.unwrap_or(default.seed_seconds),
            accounts: accounts.collect(),
            login: self.test.login.clone(),
            ..default
        }
    }

    /// The declared `afterCreate` script with the hooks' limits, if any.
    fn after_create(&self) -> Option<(&'w FactoryHooks, &'w str)> {
        self.hooks.and_then(|hooks| Some((hooks, script(&hooks.after_create)?)))
    }

    /// The most one side takes: its `afterCreate`, the application's ready and seed seconds, the browser's start, its
    /// steps and its close.
    fn side_budget(&self, launch: &Launch) -> Duration {
        let longest = Duration::from_millis(FACTORY_HOOK_TIMEOUT_MS.max.unsigned_abs());
        let preparation = self.after_create().map(|(hooks, _)| timeout(hooks, longest)).unwrap_or_default();
        launch.start_limit() + SIDE_STEPS + SIDE_SLACK + preparation
    }
}

/// The report of a lane that ran no side, with the tests it was given (the ones the control service keeps for the plan
/// revision) and the files it refused.
pub(crate) fn skipped(revision: i64, reason: SkipReason, ui: WrittenUiTests) -> UiReport {
    UiReport {
        plan_revision: revision,
        skip_reason: Some(reason),
        tests: ui.tests,
        refused: ui.refused,
        ..UiReport::new(ReportStatus::Skipped)
    }
}

/// One side of a UI test report as the contract carries it.
#[derive(Default, Serialize)]
struct Side {
    ran: bool,
    reason: Option<SideReason>,
    /// The side's `afterCreate` without its output.
    preparation: Option<Preparation>,
    log: String,
    browser: Option<String>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Preparation {
    status: HookResultStatus,
    duration_ms: i64,
}

/// What one side ran.
#[derive(Default)]
struct SideRun {
    /// The side was prepared, or was to be; false for one whose time was too short from the start.
    started: bool,
    side: Side,
    tests: Vec<TestRun>,
    shots: BTreeMap<String, Vec<u8>>,
}

impl SideRun {
    /// The side without a run of its tests.
    fn not_run(mut self, reason: SideReason, tests: &[UiTest]) -> SideRun {
        self.side.reason = Some(reason);
        self.tests = tests.iter().map(|_| TestRun::not_run(TestReason::SideNotRun)).collect();
        self
    }
}

#[derive(Serialize)]
struct Sides {
    base: Side,
    candidate: Side,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct TestResult {
    scenario_id: String,
    digest: String,
    base: TestRun,
    candidate: TestRun,
}

/// The runner's own records as the contract's type of the same shape.
fn recast<T: serde::de::DeserializeOwned>(records: &impl Serialize) -> Result<T> {
    Ok(jsjson::from_value(jsjson::to_value(records)?)?)
}

impl Round<'_> {
    /// Runs the tests on the fixed base and on the candidate, each side in a fresh workspace of its own with only the
    /// declared `afterCreate` (its result goes to the report alone, never to the round's hooks), within what remains of
    /// the round less [`RESERVE`]. The only error is an unconfirmed process end, or a cancelled round.
    pub async fn run_ui_tests(
        &self,
        ctx: &Ctx,
        work: &RuntimeWorkInput,
        lane: &UiLane<'_>,
        revision: i64,
        ui: WrittenUiTests,
    ) -> Result<UiReport> {
        let deadline = self.deadline();
        let lane_ctx = ctx.with_deadline(deadline.checked_sub(RESERVE).unwrap_or_else(Instant::now));
        let changes = candidates::start_changes(work);
        let mut base = self.run_ui_side(&lane_ctx, work, lane, "ui-base-", &[], &ui.tests).await?;
        let mut candidate = self.run_ui_side(&lane_ctx, work, lane, "ui-candidate-", &changes, &ui.tests).await?;
        // A cancelled round ends the evaluation as a cancellation always does; the lane's own time never does.
        if ctx.is_ended() {
            return Err(failure(RuntimeError::Cancelled));
        }
        if !base.started && !candidate.started {
            return Ok(skipped(revision, SkipReason::TimeExhausted, ui));
        }
        let screens = carry_captures([&mut base, &mut candidate]);
        let runs = base.tests.into_iter().zip(candidate.tests);
        let results: Vec<TestResult> = ui
            .tests
            .iter()
            .zip(runs)
            .map(|(test, (base, candidate))| {
                Ok(TestResult {
                    scenario_id: test.scenario_id.clone(),
                    digest: fingerprint(test)?,
                    base,
                    candidate,
                })
            })
            .collect::<Result<_>>()?;
        Ok(UiReport {
            plan_revision: revision,
            refused: ui.refused,
            results: recast(&results)?,
            screens,
            sides: recast(&Sides { base: base.side, candidate: candidate.side })?,
            tests: ui.tests,
            ..UiReport::new(ReportStatus::Ran)
        })
    }

    /// Runs one side. A side whose time is too short for its application to start is not prepared at all.
    async fn run_ui_side(
        &self,
        ctx: &Ctx,
        work: &RuntimeWorkInput,
        lane: &UiLane<'_>,
        name: &str,
        changes: &[Change],
        tests: &[UiTest],
    ) -> Result<SideRun> {
        let launch = lane.launch();
        let least = launch.start_limit() + SIDE_MINIMUM;
        let left = self.remaining(ctx).unwrap_or_default().saturating_sub(RESERVE);
        let mut run = SideRun::default();
        if left < least {
            return Ok(run.not_run(SideReason::TimeExhausted, tests));
        }
        run.started = true;
        let ctx = ctx.with_timeout(left.min(lane.side_budget(&launch)));
        // The side's copy and its dependency cache go with it; no later process sees them, and `beforeRemove` belongs to
        // the round's own workspace.
        let Ok(directory) = private_directory(self.root, name) else {
            return Ok(run.not_run(SideReason::PreparationFailed, tests));
        };
        let workspace = match prepare(&ctx, directory.path(), &work.snapshot, changes).await {
            Ok(workspace) => workspace,
            Err(error) if is_fatal(&error) => return Err(error),
            Err(_) if ctx.is_ended() => return Ok(run.not_run(SideReason::TimeExhausted, tests)),
            Err(_) => return Ok(run.not_run(SideReason::PreparationFailed, tests)),
        };
        if let Some((hooks, script)) = lane.after_create() {
            let left = time_left(&ctx);
            if left.is_zero() {
                return Ok(run.not_run(SideReason::TimeExhausted, tests));
            }
            // The hook's proxy socket goes in the task's root, as a round hook's does: a Unix socket path holds at most
            // 107 bytes, and the side's own directory would make it longer than the round's.
            let process = Process {
                root: self.root.into(),
                workspace: workspace.path.clone(),
                script: script.into(),
                timeout: timeout(hooks, left),
                network: self.options.network.clone(),
                tools: self.tools.clone(),
                dependency_cache: true,
                ..Process::default()
            };
            let hook = HookResultHook::AfterCreate;
            let result = match run_hook(&ctx, &*self.options.isolation, hook, process).await {
                Err(error) if is_fatal(&error) => return Err(error),
                Err(_) if ctx.is_ended() => return Ok(run.not_run(SideReason::TimeExhausted, tests)),
                ran => ran.unwrap_or_else(|_| HookResult::new(hook, HookResultStatus::Failed)),
            };
            run.side.preparation = Some(Preparation { status: result.status, duration_ms: result.duration_ms });
            if result.status != HookResultStatus::Passed {
                return Ok(run.not_run(SideReason::PreparationFailed, tests));
            }
        }
        if time_left(&ctx) < least {
            return Ok(run.not_run(SideReason::TimeExhausted, tests));
        }
        let isolation = &*self.options.isolation;
        let ran =
            run_side(&ctx, isolation, &workspace.path, &launch, self.tools.as_ref(), tests, SIDE_STEPS).await?;
        run.side.ran = ran.ran;
        run.side.reason = ran.reason;
        run.side.log = ran.log;
        run.side.browser = ran.browser;
        run.tests = ran.tests;
        run.shots = ran.shots;
        Ok(run)
    }
}

/// What is left until the context's deadline.
fn time_left(ctx: &Ctx) -> Duration {
    let left = ctx.deadline().map(|deadline| deadline.saturating_duration_since(Instant::now()));
    left.unwrap_or_default()
}

/// The captures the report carries, each once however many steps show it and at most [`UI_SCREENS_MAX`]; a step whose
/// capture is left out says so.
fn carry_captures(mut sides: [&mut SideRun; 2]) -> Vec<Capture> {
    let mut screens = Vec::new();
    let mut carried = HashSet::new();
    let tests = sides[0].tests.len();
    for test in 0..tests {
        for side in &mut sides {
            let steps = side.tests.get_mut(test).into_iter().flat_map(|run| &mut run.steps);
            for shot in steps.filter_map(|step| step.screen.as_mut()) {
                let captured = shot.status == ScreenStatus::Captured;
                let Some(digest) = shot.digest.clone().filter(|_| captured) else { continue };
                if carried.contains(&digest) {
                    continue;
                }
                match side.shots.get(&digest) {
                    Some(png) if screens.len() < UI_SCREENS_MAX => {
                        screens.push(Capture { digest: digest.clone(), png: STANDARD.encode(png) });
                        carried.insert(digest);
                    }
                    _ => {
                        shot.status = ScreenStatus::Omitted;
                        shot.digest = None;
                    }
                }
            }
        }
    }
    screens
}
