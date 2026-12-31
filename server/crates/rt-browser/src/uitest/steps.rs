//! One side's browser, driven through the side's tests.

use std::collections::BTreeMap;
use std::time::Duration;

use cruntime::{By, FactorySettingsUiTestLogin, PREVIEW_MAX_BYTES, UiStepState, UiTarget, UiTest};
use ctx::Ctx;
use domain::UiAccountValue;
use sha2::{Digest, Sha256};
use tokio::time::Instant;

use super::plan::Act;
use super::texts::untrusted;
use super::{
    LOAD_LIMIT, Launch, STEP_WAIT, Screen, ScreenStatus, StepFailure, StepPhase, StepRun, StepStatus, TestReason,
    TestRun, TestStatus, VIEWPORT_HEIGHT, VIEWPORT_WIDTH, WAIT_FOR_LIMIT,
};
use crate::cdp::{self, Connection, Emulation, Failure, Key, LIFECYCLE_EVENT, Navigation, Node, Quad};

const PNG_SIGNATURE: &[u8] = b"\x89PNG\r\n\x1a\n";

/// The fixed screen and environment every test's page renders with.
const EMULATION: Emulation = Emulation {
    width: VIEWPORT_WIDTH,
    height: VIEWPORT_HEIGHT,
    device_scale_factor: 1.0,
    reduced_motion: true,
    timezone: "UTC",
    locale: "en-US",
};

/// How long a step waits before it looks at the page again.
const POLL: Duration = Duration::from_millis(100);

/// The most nodes a target's lookup measures for a box: a page cannot make one lookup ask the browser for more.
const LOCATE_MAX: usize = 50;

/// The longest duration a step reports.
const DURATION_MAX_MS: u128 = 600_000;

/// Drives one side's browser through its tests.
pub(super) struct Driver<'a> {
    connection: &'a Connection,
    /// The application's own origin.
    origin: String,
    accounts: &'a [UiAccountValue],
    login: Option<&'a FactorySettingsUiTestLogin>,
    /// The captured PNGs by the digest their steps name.
    pub shots: BTreeMap<String, Vec<u8>>,
    /// The connection to the browser ended: no later step or test can run.
    pub lost: bool,
}

/// A test's page.
struct Page {
    session: String,
    target: String,
}

/// Why a step did not pass.
enum Stop {
    Failed {
        failure: StepFailure,
        /// What the page showed instead.
        observed: Option<String>,
    },
    /// The connection to the browser ended.
    Lost,
    /// The side's time for steps ended.
    Exhausted,
}

impl Stop {
    fn failed(failure: StepFailure) -> Stop {
        Stop::Failed { failure, observed: None }
    }

    /// Why a step that ran in the side's time for steps stopped at `error`: as `failure` unless the connection or that
    /// time ended.
    fn at(ctx: &Ctx, error: Failure, failure: StepFailure) -> Stop {
        if error.is_disconnected() {
            Stop::Lost
        } else if ctx.is_ended() {
            Stop::Exhausted
        } else {
            Stop::failed(failure)
        }
    }

    /// The same, with what the page showed.
    fn observing(self, text: String) -> Stop {
        match self {
            Stop::Failed { failure, .. } => {
                Stop::Failed { failure, observed: Some(text).filter(|text| !text.is_empty()) }
            }
            other => other,
        }
    }
}

impl TestRun {
    /// Records why the test's step at `index` did not pass, which ends the test: the steps after it stay skipped.
    fn stop(&mut self, index: usize, stop: Stop, screen: Option<Screen>, duration_ms: i64) {
        let exhausted = matches!(stop, Stop::Exhausted);
        let (failure, observed) = match stop {
            Stop::Failed { failure, observed } => (failure, observed),
            Stop::Lost => (StepFailure::Unavailable, None),
            Stop::Exhausted => (StepFailure::Timeout, None),
        };
        let phase = self.steps[index].phase;
        let status = StepStatus::Failed;
        self.steps[index] = StepRun { phase, status, duration_ms, failure: Some(failure), observed, screen };
        (self.status, self.reason) = match phase {
            _ if exhausted => (TestStatus::NotRun, Some(TestReason::TimeExhausted)),
            StepPhase::Login => (TestStatus::Failed, Some(TestReason::LoginFailed)),
            StepPhase::Test => (TestStatus::Failed, None),
        };
    }
}

impl<'a> Driver<'a> {
    pub fn new(connection: &'a Connection, launch: &'a Launch) -> Driver<'a> {
        Driver {
            connection,
            origin: format!("http://127.0.0.1:{}", launch.port),
            accounts: &launch.accounts,
            login: launch.login.as_ref(),
            shots: BTreeMap::new(),
            lost: false,
        }
    }

    /// Runs the tests in order. One that cannot start any more is not run.
    pub async fn run(&mut self, ctx: &Ctx, tests: &'a [UiTest]) -> Vec<TestRun> {
        let mut runs = Vec::with_capacity(tests.len());
        for test in tests {
            runs.push(if self.lost {
                TestRun::not_run(TestReason::SideNotRun)
            } else if ctx.is_ended() {
                TestRun::not_run(TestReason::TimeExhausted)
            } else {
                self.test(ctx, test).await
            });
        }
        runs
    }

    /// Runs one test in a browser context of its own, the declared login first when it names an account. The first step
    /// that does not pass ends it.
    async fn test(&mut self, ctx: &Ctx, test: &'a UiTest) -> TestRun {
        let login = Act::login(test, self.login, self.accounts);
        let signs_in = login.is_some();
        let login = login.unwrap_or_default().into_iter().map(|act| (StepPhase::Login, act));
        let steps = test.steps.iter().map(|step| (StepPhase::Test, Act::of(step, self.accounts)));
        let steps: Vec<_> = login.chain(steps).collect();
        let mut run = TestRun {
            status: TestStatus::Passed,
            reason: None,
            steps: steps.iter().map(|(phase, _)| StepRun::skipped(*phase)).collect(),
        };
        if !signs_in {
            (run.status, run.reason) = (TestStatus::Failed, Some(TestReason::LoginFailed));
            return run;
        }
        if steps.is_empty() {
            return run;
        }

        let opening = ctx.with_timeout(LOAD_LIMIT);
        let context = match self.connection.create_browser_context(&opening).await {
            Ok(context) => context,
            Err(error) => {
                self.stop_unopened(ctx, &mut run, error);
                return run;
            }
        };
        let page = self.attach(&opening, &context).await;
        match &page {
            Ok(page) => match self.prepare(&opening, page).await {
                Ok(()) => self.steps(ctx, page, &steps, &mut run).await,
                Err(error) => self.stop_unopened(ctx, &mut run, error),
            },
            Err(error) => self.stop_unopened(ctx, &mut run, *error),
        }
        self.dispose(ctx, &context, page.ok().as_ref()).await;
        run
    }

    /// Opens an empty page in the browser context and attaches to it.
    async fn attach(&self, ctx: &Ctx, context: &str) -> cdp::Result<Page> {
        let target = self.connection.create_target(ctx, context, "about:blank").await?;
        let session = self.connection.attach(ctx, &target).await?;
        Ok(Page { session, target })
    }

    /// Sets the page up with the fixed emulation.
    async fn prepare(&self, ctx: &Ctx, page: &Page) -> cdp::Result<()> {
        self.connection.enable_page(ctx, &page.session).await?;
        self.connection.emulate(ctx, &page.session, &EMULATION).await
    }

    /// Ends a test whose page did not open at its first step.
    fn stop_unopened(&mut self, ctx: &Ctx, run: &mut TestRun, error: Failure) {
        self.lost |= error.is_disconnected();
        run.stop(0, Stop::at(ctx, error, StepFailure::Unavailable), None, 0);
    }

    /// Runs the steps in the page until one does not pass, whose failure is captured.
    async fn steps(&mut self, ctx: &Ctx, page: &Page, steps: &[(StepPhase, Act<'_>)], run: &mut TestRun) {
        for (index, (_, act)) in steps.iter().enumerate() {
            let began = Instant::now();
            let ended = self.perform(ctx, page, act).await;
            let screen = match &ended {
                Ok(screen) => screen.clone(),
                Err(Stop::Failed { .. }) if !ctx.is_ended() => self.capture(ctx, page).await,
                Err(_) => None,
            };
            let duration_ms = began.elapsed().as_millis().min(DURATION_MAX_MS) as i64;
            match ended {
                Ok(_) => {
                    let step = &mut run.steps[index];
                    *step = StepRun { status: StepStatus::Passed, duration_ms, screen, ..step.clone() };
                }
                Err(stop) => {
                    self.lost |= matches!(stop, Stop::Lost);
                    return run.stop(index, stop, screen, duration_ms);
                }
            }
        }
    }

    /// Closes a test's browser context, with its cookies and storage, and forgets its page's events. It is done also
    /// when the side's time ended.
    async fn dispose(&mut self, ctx: &Ctx, context: &str, page: Option<&Page>) {
        if !self.lost {
            let ctx = ctx.without_cancel().with_timeout(STEP_WAIT);
            let disposed = self.connection.dispose_browser_context(&ctx, context).await;
            self.lost = disposed.is_err_and(Failure::is_disconnected);
        }
        if let Some(page) = page {
            self.connection.forget(&page.session);
        }
    }

    /// Performs one step; Ok is a step that passed, with the capture a screenshot step took.
    async fn perform(&mut self, ctx: &Ctx, page: &Page, act: &Act<'_>) -> Result<Option<Screen>, Stop> {
        match act {
            Act::GoTo(route) => self.go_to(ctx, page, route).await?,
            Act::Settle => self.loaded(ctx, &ctx.with_timeout(LOAD_LIMIT), page, None).await?,
            Act::Click { target, drain } => self.click(ctx, page, target, *drain).await?,
            Act::Fill { target, text } => self.fill(ctx, page, target, text).await?,
            Act::Press(key) => {
                let step = ctx.with_timeout(STEP_WAIT);
                let pressed = self.connection.press(&step, &page.session, key).await;
                pressed.map_err(|error| Stop::at(ctx, error, StepFailure::Unavailable))?;
            }
            Act::WaitFor { target, state } => self.wait_for(ctx, page, target, *state).await?,
            Act::ExpectVisible(target) => self.one(ctx, page, target).await.map(drop)?,
            Act::ExpectHidden(target) => self.expect_hidden(ctx, page, target).await?,
            Act::ExpectText(text) => self.expect_text(ctx, page, text).await?,
            Act::ExpectPath(route) => self.expect_path(ctx, page, route).await?,
            Act::Screenshot => {
                let shot = self.shoot(ctx, page).await;
                return shot.map(Some).map_err(|error| Stop::at(ctx, error, StepFailure::Unavailable));
            }
            Act::Refused => return Err(Stop::failed(StepFailure::Unavailable)),
        }
        Ok(None)
    }

    /// Loads a route of the application and waits for the page's load.
    async fn go_to(&self, ctx: &Ctx, page: &Page, route: &str) -> Result<(), Stop> {
        let step = ctx.with_timeout(LOAD_LIMIT);
        // The route is a path: appended to the application's own origin, it never names another host.
        let url = format!("{}{route}", self.origin);
        match self.connection.navigate(&step, &page.session, &url).await {
            Ok(Navigation::Loading(loader)) => self.loaded(ctx, &step, page, Some(&loader)).await,
            Ok(Navigation::WithinPage) => Ok(()),
            Ok(Navigation::Failed) => Err(Stop::failed(StepFailure::Navigation)),
            Err(error) => Err(Stop::at(ctx, error, StepFailure::Navigation)),
        }
    }

    /// Waits within the step's time for the load of the page: this loader's, or any.
    async fn loaded(&self, ctx: &Ctx, step: &Ctx, page: &Page, loader: Option<&str>) -> Result<(), Stop> {
        let loaded = self.connection.wait_lifecycle(step, &page.session, "load", loader).await;
        loaded.map_err(|error| Stop::at(ctx, error, StepFailure::Timeout))
    }

    /// The nodes the target names that take a box on the page now, at most two: enough to tell one from many.
    async fn locate(&self, ctx: &Ctx, page: &Page, target: &UiTarget) -> cdp::Result<Vec<Node>> {
        let (connection, session) = (self.connection, &page.session);
        let root = connection.document(ctx, session).await?;
        let name = target.name.as_deref().unwrap_or_default();
        let nodes = match target.by {
            By::Role => connection.query_accessible(ctx, session, root, target.role.as_deref(), name).await?,
            By::Name => connection.query_accessible(ctx, session, root, None, name).await?,
            By::TestId => {
                let selector = test_id_selector(target.test_id.as_deref().unwrap_or_default());
                connection.query_selector_all(ctx, session, root, &selector).await?
            }
        };
        let mut found = Vec::new();
        for node in nodes.into_iter().take(LOCATE_MAX) {
            match connection.content_quads(ctx, session, node).await {
                Ok(quads) if quads.iter().any(Quad::takes_room) => found.push(node),
                Err(error) if error.is_disconnected() || ctx.is_ended() => return Err(error),
                // A node without a layout takes no box.
                Ok(_) | Err(_) => {}
            }
            if found.len() == 2 {
                break;
            }
        }
        Ok(found)
    }

    /// Waits for the target to name exactly one node with a box.
    async fn one(&self, ctx: &Ctx, page: &Page, target: &UiTarget) -> Result<Node, Stop> {
        let step = ctx.with_timeout(STEP_WAIT);
        let located = poll(&step, || async {
            let found = self.locate(&step, page, target).await?;
            Ok(if let [node] = found[..] { Ok(node) } else { Err(found.len()) })
        });
        located.await.map_err(|(error, count)| {
            Stop::at(ctx, error, if count > 1 { StepFailure::Ambiguous } else { StepFailure::NotFound })
        })
    }

    /// Clicks the middle of the target's box, once it is scrolled into view.
    async fn click(&self, ctx: &Ctx, page: &Page, target: &UiTarget, drain: bool) -> Result<(), Stop> {
        let (connection, session) = (self.connection, &page.session);
        let node = self.one(ctx, page, target).await?;
        let step = ctx.with_timeout(STEP_WAIT);
        let quads = async {
            connection.scroll_into_view(&step, session, node).await?;
            connection.content_quads(&step, session, node).await
        };
        let quads = quads.await.map_err(|error| Stop::at(ctx, error, StepFailure::NotFound))?;
        let quad = quads.iter().find(|quad| quad.takes_room()).ok_or(Stop::failed(StepFailure::NotFound))?;
        if drain {
            connection.drain(session, LIFECYCLE_EVENT);
        }
        let clicked = connection.click(&step, session, quad.center()).await;
        clicked.map_err(|error| Stop::at(ctx, error, StepFailure::Unavailable))
    }

    async fn fill(&self, ctx: &Ctx, page: &Page, target: &UiTarget, text: &str) -> Result<(), Stop> {
        let (connection, session) = (self.connection, &page.session);
        let node = self.one(ctx, page, target).await?;
        let step = ctx.with_timeout(STEP_WAIT);
        let filled = async {
            connection.focus(&step, session, node).await?;
            connection.press(&step, session, &Key::SELECT_ALL).await?;
            connection.press(&step, session, &Key::BACKSPACE).await?;
            connection.insert_text(&step, session, text).await
        };
        filled.await.map_err(|error| Stop::at(ctx, error, StepFailure::Unavailable))
    }

    /// Waits for the target to show (one node with a box) or to be hidden (none).
    async fn wait_for(&self, ctx: &Ctx, page: &Page, target: &UiTarget, state: UiStepState) -> Result<(), Stop> {
        let wanted = match state {
            UiStepState::Visible => 1,
            UiStepState::Hidden => 0,
        };
        let step = ctx.with_timeout(WAIT_FOR_LIMIT);
        let waited = poll(&step, || async {
            let count = self.locate(&step, page, target).await?.len();
            Ok(if count == wanted { Ok(()) } else { Err(count) })
        });
        waited.await.map_err(|(error, count)| {
            let ambiguous = state == UiStepState::Visible && count > 1;
            Stop::at(ctx, error, if ambiguous { StepFailure::Ambiguous } else { StepFailure::Timeout })
        })
    }

    async fn expect_hidden(&self, ctx: &Ctx, page: &Page, target: &UiTarget) -> Result<(), Stop> {
        let step = ctx.with_timeout(STEP_WAIT);
        let hidden = poll(&step, || async {
            let hidden = self.locate(&step, page, target).await?.is_empty();
            Ok(if hidden { Ok(()) } else { Err(()) })
        });
        hidden.await.map_err(|(error, ())| mismatch(ctx, error, "The element is visible.".to_owned()))
    }

    async fn expect_text(&self, ctx: &Ctx, page: &Page, text: &str) -> Result<(), Stop> {
        let step = ctx.with_timeout(STEP_WAIT);
        let holds = poll(&step, || async {
            let shown = self.connection.accessible_names(&step, &page.session).await?.join("\n");
            Ok(if shown.contains(text) { Ok(()) } else { Err(shown) })
        });
        holds.await.map_err(|(error, shown)| mismatch(ctx, error, untrusted(shown, self.accounts)))
    }

    async fn expect_path(&self, ctx: &Ctx, page: &Page, route: &str) -> Result<(), Stop> {
        let step = ctx.with_timeout(STEP_WAIT);
        let holds = poll(&step, || async {
            let shown = path_of(self.connection.url(&step, &page.target).await?, &self.origin);
            Ok(if same_path(route, &shown) { Ok(()) } else { Err(shown) })
        });
        holds.await.map_err(|(error, shown)| mismatch(ctx, error, untrusted(shown, self.accounts)))
    }

    /// The capture a failed step keeps of the page, or None when the browser cannot take one.
    async fn capture(&mut self, ctx: &Ctx, page: &Page) -> Option<Screen> {
        match self.shoot(ctx, page).await {
            Ok(screen) => Some(screen),
            Err(error) => {
                self.lost |= error.is_disconnected();
                None
            }
        }
    }

    /// Captures the page as a PNG within the size limit. It fails only when the connection or the side's time ended: a
    /// capture that failed or is too large is a screen that says so.
    async fn shoot(&mut self, ctx: &Ctx, page: &Page) -> cdp::Result<Screen> {
        let step = ctx.with_timeout(STEP_WAIT);
        let url = self.connection.url(&step, &page.target).await.ok();
        let path = url.map(|url| untrusted(path_of(url, &self.origin), self.accounts));
        let png = match self.connection.screenshot(&step, &page.session).await {
            Err(error) if error.is_disconnected() || ctx.is_ended() => return Err(error),
            image => image.ok().filter(|image| image.starts_with(PNG_SIGNATURE)),
        };
        Ok(match png {
            None => Screen { status: ScreenStatus::Failed, digest: None, path },
            Some(png) if png.len() > PREVIEW_MAX_BYTES => {
                Screen { status: ScreenStatus::Omitted, digest: None, path }
            }
            Some(png) => {
                let digest = hex::encode(Sha256::digest(&png));
                self.shots.insert(digest.clone(), png);
                Screen { status: ScreenStatus::Captured, digest: Some(digest), path }
            }
        })
    }
}

/// Tries every [`POLL`] until an attempt has the answer or the step's time is over. An attempt without the answer tells
/// what it saw instead. A failed attempt is tried again unless the connection ended. The error is why the last attempt
/// had no answer, and what was seen last.
async fn poll<T, S: Default, A>(step: &Ctx, attempt: impl Fn() -> A) -> Result<T, (Failure, S)>
where
    A: Future<Output = cdp::Result<Result<T, S>>>,
{
    let mut seen = S::default();
    loop {
        let failure = match attempt().await {
            Ok(Ok(answer)) => return Ok(answer),
            Ok(Err(instead)) => {
                seen = instead;
                Failure::Ended
            }
            Err(error) if error.is_disconnected() => return Err((error, seen)),
            Err(error) => error,
        };
        if step.sleep(POLL).await.is_err() {
            return Err((failure, seen));
        }
    }
}

/// Why an assertion about what the page shows stopped at `error`.
fn mismatch(ctx: &Ctx, error: Failure, shown: String) -> Stop {
    Stop::at(ctx, error, StepFailure::Mismatch).observing(shown)
}

/// The address within the application at this origin (its path, query and fragment), or the whole one when it is
/// elsewhere.
pub(super) fn path_of(url: String, origin: &str) -> String {
    match url.strip_prefix(origin) {
        Some("") => "/".to_owned(),
        Some(path) if path.starts_with('/') => path.to_owned(),
        Some(rest) if rest.starts_with(['?', '#']) => format!("/{rest}"),
        _ => url,
    }
}

/// Whether the address the page shows is the route: the same path, and the same query or fragment when the route names
/// one.
pub(super) fn same_path(route: &str, shown: &str) -> bool {
    let (wanted, shown) = (split_address(route), split_address(shown));
    let same = |wanted: &str, shown: &str| wanted.is_empty() || wanted == shown;
    wanted.0 == shown.0 && same(wanted.1, shown.1) && same(wanted.2, shown.2)
}

/// The path of an address, its query and its fragment, the latter two with their mark.
fn split_address(address: &str) -> (&str, &str, &str) {
    let (address, fragment) = address.split_at(address.find('#').unwrap_or(address.len()));
    let (path, query) = address.split_at(address.find('?').unwrap_or(address.len()));
    (path, query, fragment)
}

/// Selects the elements with this `data-testid`. The contract's test ids hold no quote; one is escaped anyway.
pub(super) fn test_id_selector(id: &str) -> String {
    format!(r#"[data-testid="{}"]"#, id.replace('\\', r"\\").replace('"', r#"\""#))
}
