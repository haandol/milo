//! Sides driven through a stand-in browser that shows a shop. The clock is paused, so every limit is the real one.

use std::collections::BTreeMap;
use std::os::fd::OwnedFd;
use std::path::Path;
use std::sync::Mutex;
use std::time::Duration;

use async_trait::async_trait;
use base::Result;
use cruntime::{
    From, PREVIEW_MAX_BYTES, RuntimeError, RuntimeWorkResultUiReportResultBase,
    RuntimeWorkResultUiReportResultCandidate, UI_LOGIN_STEPS_MAX, UiStep, UiStepKey, UiStepState, UiTest, UiValue,
    UiValueField,
};
use ctx::Ctx;
use domain::accounts_json;
use rt_browser::uitest::{
    BROWSER_START, Launch, SIDE_STEPS, Screen, ScreenStatus, Side, SideReason, StepFailure, StepPhase, StepStatus,
    TestReason, TestRun, TestStatus, run_side, script,
};
use rt_process::{ExitResult, RuntimeFailure};
use rt_sandbox::sandbox::{CommandOptions, Isolation, Options, Tools};
use rt_testkit::browser::{Browser, Element, PNG, Page, State, is_capture_of};
use tokio::time::Instant;

use crate::declared::{
    at, by_name, by_role, by_test_id, click, fill, go_to, hidden, login, member, path, press, screenshot, shows,
    strings, test, test_of_member, text, visible, wait_for,
};

const SECOND: Duration = Duration::from_secs(1);
const PORT: i64 = 4100;

/// Runs a side's command as the stand-in browser on the command's descriptors.
struct Stand {
    browser: Browser,
    /// Ends the command with this before the browser starts, as a side whose application or seed fails does.
    early: Option<ExitResult>,
    /// The command's end once the browser ended; None is a command that goes on until it is stopped.
    end: Option<ExitResult>,
    /// The commands, whose descriptors went to the browser.
    commands: Mutex<Vec<(Vec<String>, CommandOptions)>>,
}

#[async_trait]
impl Isolation for Stand {
    fn options(&self) -> &Options {
        unreachable!("a side only runs its command")
    }

    async fn command(
        &self,
        ctx: &Ctx,
        _workspace: &Path,
        command: &[String],
        mut options: CommandOptions,
    ) -> Result<ExitResult> {
        let pipes = std::mem::take(&mut options.extra_files);
        self.commands.lock().unwrap().push((command.to_vec(), options));
        if let Some(end) = &self.early {
            return Ok(end.clone());
        }
        let [commands, replies] = <[OwnedFd; 2]>::try_from(pipes).expect("the browser's pipe has two ends");
        self.browser.serve(commands, replies).await;
        if let Some(end) = &self.end {
            return Ok(end.clone());
        }
        ctx.done().await;
        Ok(ExitResult { aborted: true, terminated: true, ..Default::default() })
    }
}

fn stand() -> Stand {
    Stand { browser: Browser::new(PORT, shop), early: None, end: Some(ended(0)), commands: Mutex::default() }
}

/// A command that is gone.
fn ended(code: i32) -> ExitResult {
    ExitResult { code: Some(code), terminated: true, ..Default::default() }
}

/// An application with an order list, and a sign-in that only the member's values pass.
fn shop(route: &str, state: &State) -> Page {
    let element = |role, name| Element { role, name, ..Default::default() };
    let sign_in = |typed: &BTreeMap<String, String>, state: &mut State| {
        let member = member();
        if typed.get("Email") != Some(&member.username) || typed.get("Password") != Some(&member.password) {
            return Some("/login?failed=1".to_owned());
        }
        state.cookies.insert("user".to_owned(), member.username);
        Some("/dashboard".to_owned())
    };
    match route.split('?').next().unwrap() {
        "/" => Page {
            texts: strings(&["Orders"]),
            elements: vec![
                Element {
                    test_id: Some("new-order"),
                    click: Some(Box::new(|_, _| Some("/orders/new".to_owned()))),
                    ..element("button", "New order")
                },
                element("button", "Delete"),
                element("button", "Delete"),
                Element { test_id: Some("archive"), hidden: true, ..element("button", "Archive") },
                Element {
                    click: Some(Box::new(|_, _| Some("/elsewhere?from=home".to_owned()))),
                    ..element("link", "Elsewhere")
                },
            ],
            ..Default::default()
        },
        "/orders/new" => Page {
            texts: strings(&["New order", "Saved draft"]),
            elements: vec![element("textbox", "Item")],
            ..Default::default()
        },
        "/login" => Page {
            elements: vec![
                element("textbox", "Email"),
                element("textbox", "Password"),
                Element { click: Some(Box::new(sign_in)), ..element("button", "Sign in") },
            ],
            ..Default::default()
        },
        "/dashboard" => match state.cookies.get("user") {
            None => Page { route: Some("/login".to_owned()), ..shop("/login", state) },
            // It shows who is signed in, also in its address.
            Some(user) => Page {
                route: Some(format!("/dashboard?user={user}")),
                texts: vec![format!("Welcome, {user}")],
                ..Default::default()
            },
        },
        _ => Page { texts: strings(&["Not found"]), ..Default::default() },
    }
}

fn launch() -> Launch {
    Launch { command: strings(&["node", "app.mjs"]), port: PORT, accounts: vec![member()], ..Default::default() }
}

async fn run(stand: &Stand, launch: &Launch, tests: &[UiTest]) -> Side {
    try_run(&Ctx::background(), stand, launch, tests, SIDE_STEPS).await.unwrap()
}

/// Runs a side from a task that may move between threads, as the runner does.
async fn try_run(ctx: &Ctx, stand: &Stand, launch: &Launch, tests: &[UiTest], limit: Duration) -> Result<Side> {
    fn sent<T: Send>(work: T) -> T {
        work
    }
    let tools = tools();
    let side = sent(run_side(ctx, stand, Path::new("/unused"), launch, Some(&tools), tests, limit));
    // Far more than all limits together.
    tokio::time::timeout(3600 * SECOND, side).await.expect("the side ends")
}

/// The language tools a side's command gets.
fn tools() -> Tools {
    Tools { source: "/tools".into(), path: strings(&["/opt/milo-tools/installs/node/24.1.0/bin"]) }
}

/// A step's phase, status and failure, and whether it has a screen.
type Outcome = (StepPhase, StepStatus, Option<StepFailure>, bool);

const PASSED: Outcome = (StepPhase::Test, StepStatus::Passed, None, false);
const SKIPPED: Outcome = (StepPhase::Test, StepStatus::Skipped, None, false);

fn failed(failure: StepFailure) -> Outcome {
    (StepPhase::Test, StepStatus::Failed, Some(failure), true)
}

/// The same outcome of a step of the login.
fn in_login((_, status, failure, screen): Outcome) -> Outcome {
    (StepPhase::Login, status, failure, screen)
}

fn outcomes(run: &TestRun) -> Vec<Outcome> {
    run.steps.iter().map(|step| (step.phase, step.status, step.failure, step.screen.is_some())).collect()
}

/// The image a screen names.
fn image<'a>(side: &'a Side, screen: &Option<Screen>) -> &'a [u8] {
    let screen = screen.as_ref().expect("the step has a screen");
    assert_eq!(screen.status, ScreenStatus::Captured);
    &side.shots[screen.digest.as_ref().expect("a capture has a digest")]
}

#[tokio::test(start_paused = true)]
async fn a_side_runs_its_steps_in_order_and_stops_a_test_at_its_first_failure_with_its_capture() {
    let stand = stand();
    let tests = [
        test(
            "orders",
            [
                go_to("/"),
                visible(by_role("button", "New order")),
                hidden(by_test_id("archive")),
                shows("Orders"),
                click(by_test_id("new-order")),
                at("/orders/new"),
                wait_for(by_name("Item"), UiStepState::Visible),
                fill(by_name("Item"), text("Tea")),
                press(UiStepKey::Enter),
                shows("Saved draft"),
                screenshot("draft"),
            ],
        ),
        test("missing", [go_to("/"), click(by_role("button", "Refund")), screenshot("never")]),
    ];
    let launch = launch();
    let side = run(&stand, &launch, &tests).await;
    assert_eq!((side.ran, side.reason, side.browser.as_deref()), (true, None, Some("HeadlessChrome/stand-in")));

    let [orders, missing] = &side.tests[..] else { panic!("a run per test") };
    assert_eq!((orders.status, orders.reason), (TestStatus::Passed, None));
    let draft = &orders.steps[10];
    let captured = (StepPhase::Test, StepStatus::Passed, None, true);
    assert_eq!(outcomes(orders), [&[PASSED; 10][..], &[captured]].concat());
    assert!(is_capture_of(image(&side, &draft.screen), "/orders/new"));
    assert_eq!(draft.screen.as_ref().unwrap().path.as_deref(), Some("/orders/new"));

    assert_eq!((missing.status, missing.reason), (TestStatus::Failed, None));
    assert_eq!(outcomes(missing), [PASSED, failed(StepFailure::NotFound), SKIPPED]);
    assert!(is_capture_of(image(&side, &missing.steps[1].screen), "/"));

    let methods = stand.browser.methods();
    let count = |method: &str| methods.iter().filter(|asked| *asked == method).count();
    assert_eq!(count("Runtime.evaluate"), 0, "no step evaluates script in the page");
    assert_eq!((count("Target.createBrowserContext"), count("Target.disposeBrowserContext")), (2, 2));
    assert_eq!(methods.last().unwrap(), "Browser.close");

    let commands = stand.commands.lock().unwrap();
    let [(command, options)] = &commands[..] else { panic!("one command") };
    assert_eq!(*command, strings(&["bash", "-c", &script(&launch)]));
    assert_eq!(options.input, accounts_json(&launch.accounts));
    assert_eq!(options.tools, Some(tools()));
    assert!(options.loopback && options.dependency_cache && options.mounts.is_empty() && options.env.is_empty());
    // The application's 30 seconds, the seed's 60, the browser's 30, the tests' 5 minutes, and 10 to close.
    assert_eq!(options.timeout, 430 * SECOND);
}

#[tokio::test(start_paused = true)]
async fn a_target_of_no_element_is_not_found_and_of_many_is_ambiguous() {
    let new_order = || by_role("button", "New order");
    let delete = || by_role("button", "Delete");
    let cases = [
        (click(delete()), StepFailure::Ambiguous),
        (visible(delete()), StepFailure::Ambiguous),
        (click(by_test_id("archive")), StepFailure::NotFound),
        (wait_for(delete(), UiStepState::Visible), StepFailure::Ambiguous),
        (wait_for(new_order(), UiStepState::Hidden), StepFailure::Timeout),
        (hidden(new_order()), StepFailure::Mismatch),
    ];
    let tests: Vec<_> = cases.iter().map(|(step, _)| test("s", [go_to("/"), step.clone()])).collect();
    let side = run(&stand(), &launch(), &tests).await;
    for (run, (_, failure)) in side.tests.iter().zip(cases) {
        assert_eq!(outcomes(run), [PASSED, failed(failure)]);
    }
}

#[tokio::test(start_paused = true)]
async fn a_step_that_waits_in_vain_fails_after_its_own_time() {
    let cases: [(UiStep, &'static str, StepFailure, u64); 7] = [
        (go_to("/"), "Page.navigate", StepFailure::Navigation, 15),
        (click(by_name("Refund")), "", StepFailure::NotFound, 5),
        (shows("Refunds"), "", StepFailure::Mismatch, 5),
        (at("/orders"), "", StepFailure::Mismatch, 5),
        (hidden(by_name("New order")), "", StepFailure::Mismatch, 5),
        (wait_for(by_name("Refund"), UiStepState::Visible), "", StepFailure::Timeout, 10),
        (press(UiStepKey::Tab), "Input.dispatchKeyEvent", StepFailure::Unavailable, 5),
    ];
    for (step, hangs, failure, seconds) in cases {
        let mut stand = stand();
        stand.browser.hang = vec![hangs];
        // The page of a test that navigates nowhere is empty.
        let steps = if hangs == "Page.navigate" { vec![step] } else { vec![go_to("/"), step] };
        let side = run(&stand, &launch(), &[test("s", steps)]).await;
        let last = side.tests[0].steps.last().unwrap();
        assert_eq!(last.failure, Some(failure));
        // The capture of the failure is part of the step.
        let whole = i64::try_from(seconds * 1000).unwrap();
        assert!((whole..whole + 100).contains(&last.duration_ms), "{failure:?} after {} ms", last.duration_ms);
    }
}

#[tokio::test(start_paused = true)]
async fn one_look_for_a_target_measures_at_most_50_nodes() {
    let crowded = |_: &str, _: &State| {
        let hidden = || Element { test_id: Some("row"), hidden: true, ..Default::default() };
        Page { elements: std::iter::repeat_with(hidden).take(60).collect(), ..Default::default() }
    };
    let stand = Stand { browser: Browser::new(PORT, crowded), ..stand() };
    let side = run(&stand, &launch(), &[test("s", [go_to("/"), click(by_test_id("row"))])]).await;
    assert_eq!(outcomes(&side.tests[0]), [PASSED, failed(StepFailure::NotFound)]);
    let methods = stand.browser.methods();
    let looks: Vec<_> = methods.split(|method| method == "DOM.querySelectorAll").skip(1).collect();
    assert!(looks.len() > 1);
    for look in &looks[..looks.len() - 1] {
        assert_eq!(look.iter().filter(|method| *method == "DOM.getContentQuads").count(), 50);
    }
}

#[tokio::test(start_paused = true)]
async fn a_route_outside_the_application_is_not_loaded() {
    // Appended to the application's origin, such a route names another host.
    let side = run(&stand(), &launch(), &[test("s", [go_to(".example.test/")])]).await;
    assert_eq!(outcomes(&side.tests[0]), [failed(StepFailure::Navigation)]);
}

#[tokio::test(start_paused = true)]
async fn a_path_that_differs_is_a_mismatch_that_tells_the_path_shown() {
    let elsewhere = || click(by_role("link", "Elsewhere"));
    let tests = [
        test("path", [go_to("/"), elsewhere(), at("/orders")]),
        test("query", [go_to("/"), elsewhere(), at("/elsewhere?from=here")]),
        test("same", [go_to("/"), elsewhere(), at("/elsewhere?from=home"), at("/elsewhere")]),
    ];
    let side = run(&stand(), &launch(), &tests).await;
    for differs in &side.tests[..2] {
        let step = &differs.steps[2];
        assert_eq!(step.failure, Some(StepFailure::Mismatch));
        assert_eq!(step.observed.as_deref(), Some("/elsewhere?from=home"));
    }
    assert_eq!(side.tests[2].status, TestStatus::Passed, "a route without a query leaves the query open");
}

#[tokio::test(start_paused = true)]
async fn a_test_past_the_sides_time_is_not_run() {
    let mut stand = stand();
    // The page never tells what it shows, so the text step outlasts the side's time.
    stand.browser.hang = vec!["Accessibility.getFullAXTree"];
    let tests = [test("slow", [go_to("/"), shows("Orders"), screenshot("never")]), test("later", [go_to("/")])];
    let side = try_run(&Ctx::background(), &stand, &launch(), &tests, SECOND).await.unwrap();
    assert_eq!((side.ran, side.reason), (true, None));

    let slow = &side.tests[0];
    assert_eq!((slow.status, slow.reason), (TestStatus::NotRun, Some(TestReason::TimeExhausted)));
    let statuses: Vec<_> = slow.steps.iter().map(|step| step.status).collect();
    assert_eq!(statuses, [StepStatus::Passed, StepStatus::Failed, StepStatus::Skipped]);
    assert_eq!(slow.steps[1].failure, Some(StepFailure::Timeout));
    assert_eq!(side.tests[1], TestRun::not_run(TestReason::TimeExhausted));
}

#[tokio::test(start_paused = true)]
async fn a_signed_in_test_runs_the_declared_login_before_its_steps() {
    for success in [None, Some(path("/dashboard"))] {
        let launch = Launch { login: Some(login(success)), ..launch() };
        let tests = [
            test_of_member("dashboard", [at("/dashboard"), shows("Welcome")]),
            // Each test starts without cookies: this one is not signed in.
            test("anonymous", [go_to("/dashboard"), at("/login")]),
        ];
        let side = run(&stand(), &launch, &tests).await;
        let [signed_in, anonymous] = &side.tests[..] else { panic!("a run per test") };
        assert_eq!((signed_in.status, signed_in.reason), (TestStatus::Passed, None));
        assert_eq!(outcomes(signed_in), [&[in_login(PASSED); UI_LOGIN_STEPS_MAX][..], &[PASSED; 2]].concat());
        assert_eq!(anonymous.status, TestStatus::Passed);
    }
}

#[tokio::test(start_paused = true)]
async fn a_login_that_fails_fails_the_test_as_login_failed_and_skips_its_steps() {
    let tests = [test_of_member("dashboard", [at("/dashboard"), shows("Welcome")])];
    let mut missing = login(None);
    missing.submit = by_role("button", "Log in");
    let mut launch = Launch { login: Some(missing), ..launch() };
    let side = run(&stand(), &launch, &tests).await;
    let not_found = in_login(failed(StepFailure::NotFound));
    let steps = [&[in_login(PASSED); 3][..], &[not_found, in_login(SKIPPED), SKIPPED, SKIPPED]].concat();
    assert_eq!((side.tests[0].status, side.tests[0].reason), (TestStatus::Failed, Some(TestReason::LoginFailed)));
    assert_eq!(outcomes(&side.tests[0]), steps);

    // Without a declared success check, the login is done only when its click loaded a page.
    let mut idle = login(None);
    idle.submit = by_name("Email");
    launch.login = Some(idle);
    let side = run(&stand(), &launch, &tests).await;
    let timed_out = in_login(failed(StepFailure::Timeout));
    assert_eq!(side.tests[0].reason, Some(TestReason::LoginFailed));
    assert_eq!(outcomes(&side.tests[0]), [&[in_login(PASSED); 4][..], &[timed_out, SKIPPED, SKIPPED]].concat());

    // The side cannot sign in at all: no login is declared, or no account has the name.
    launch.login = None;
    let undeclared = run(&stand(), &launch, &tests).await;
    let unknown = Launch { login: Some(login(None)), accounts: Vec::new(), ..launch };
    let unknown = run(&stand(), &unknown, &tests).await;
    for side in [undeclared, unknown] {
        assert_eq!(
            (side.tests[0].status, side.tests[0].reason),
            (TestStatus::Failed, Some(TestReason::LoginFailed))
        );
        assert_eq!(outcomes(&side.tests[0]), [SKIPPED; 2]);
    }
}

#[tokio::test(start_paused = true)]
async fn no_account_value_leaves_a_side() {
    let account = member();
    let mut stand = stand();
    // The seed echoes both values, and the application shows the username in its text and its address.
    let stdout = format!("created {} with password {}\n", account.username, account.password);
    stand.end = Some(ExitResult { stdout, ..ended(0) });
    let launch = Launch { login: Some(login(None)), ..launch() };
    let password = UiValue {
        account: Some("member".to_owned()),
        field: Some(UiValueField::Password),
        ..UiValue::new(From::Account)
    };
    let tests = [
        test_of_member("dashboard", [shows("Goodbye")]),
        test("typed", [go_to("/login"), fill(by_name("Password"), password), screenshot("form")]),
    ];
    let side = run(&stand, &launch, &tests).await;

    let step = &side.tests[0].steps[UI_LOGIN_STEPS_MAX];
    assert_eq!(step.failure, Some(StepFailure::Mismatch));
    assert!(step.observed.as_ref().unwrap().contains("Welcome, [account:member.username]"));
    let address = step.screen.as_ref().unwrap().path.as_deref();
    assert_eq!(address, Some("/dashboard?user=[account:member.username]"));
    assert_eq!(side.tests[1].status, TestStatus::Passed);
    assert_eq!(side.log, "created [account:member.username] with password [account:member.password]\n");
    assert!(!side.shots.is_empty());
    let all = format!("{side:?}");
    assert!(all.contains("Welcome, "), "the texts are there");
    assert!(!all.contains(&account.username) && !all.contains(&account.password));
}

#[tokio::test(start_paused = true)]
async fn a_side_ignores_junk_the_browser_sends() {
    let mut stand = stand();
    stand.browser.noise = true;
    let steps = [go_to("/"), click(by_role("button", "New order")), at("/orders/new"), shows("Saved draft")];
    let side = run(&stand, &launch(), &[test("orders", steps)]).await;
    assert_eq!((side.ran, side.reason, side.tests[0].status), (true, None, TestStatus::Passed));
}

#[tokio::test(start_paused = true)]
async fn a_capture_that_is_too_large_or_no_png_leaves_its_step_passed() {
    let padded = |size: usize| [PNG, &vec![0; size - PNG.len()]].concat();
    for (capture, status) in [
        (padded(PREVIEW_MAX_BYTES), ScreenStatus::Captured),
        (padded(PREVIEW_MAX_BYTES + 1), ScreenStatus::Omitted),
        (b"GIF89a".to_vec(), ScreenStatus::Failed),
        (Vec::new(), ScreenStatus::Failed),
    ] {
        let mut stand = stand();
        stand.browser.capture = Some(Box::new(move |_| capture.clone()));
        let side = run(&stand, &launch(), &[test("shot", [go_to("/"), screenshot("home")])]).await;
        let step = &side.tests[0].steps[1];
        let screen = step.screen.as_ref().unwrap();
        assert_eq!((step.status, screen.status, screen.path.as_deref()), (StepStatus::Passed, status, Some("/")));
        assert_eq!(
            (side.shots.len(), screen.digest.is_some()),
            if status == ScreenStatus::Captured { (1, true) } else { (0, false) }
        );
    }
}

#[tokio::test(start_paused = true)]
async fn a_browser_that_ends_midway_leaves_the_rest_not_run() {
    let mut stand = stand();
    stand.browser.crash = vec!["Input.dispatchMouseEvent"];
    let tests = [
        test("crash", [go_to("/"), click(by_role("button", "New order")), shows("Saved draft")]),
        test("after", [go_to("/")]),
    ];
    let side = run(&stand, &launch(), &tests).await;
    assert_eq!((side.ran, side.reason), (true, Some(SideReason::BrowserFailed)));
    let crash = &side.tests[0];
    let statuses: Vec<_> = crash.steps.iter().map(|step| step.status).collect();
    assert_eq!((crash.status, crash.reason), (TestStatus::Failed, None));
    assert_eq!(statuses, [StepStatus::Passed, StepStatus::Failed, StepStatus::Skipped]);
    assert_eq!(crash.steps[1].failure, Some(StepFailure::Unavailable));
    assert_eq!(side.tests[1], TestRun::not_run(TestReason::SideNotRun));
}

#[tokio::test(start_paused = true)]
async fn a_page_that_does_not_open_fails_its_test_and_not_the_next_ones_chance() {
    for refused in ["Target.createBrowserContext", "Target.attachToTarget", "Emulation.setTimezoneOverride"] {
        let mut stand = stand();
        stand.browser.fail = vec![refused];
        let tests = [test("s1", [go_to("/"), shows("Orders")]), test("s2", [go_to("/")])];
        let side = run(&stand, &launch(), &tests).await;
        assert_eq!((side.ran, side.reason), (true, None), "{refused}");
        let unavailable = (StepPhase::Test, StepStatus::Failed, Some(StepFailure::Unavailable), false);
        assert_eq!(outcomes(&side.tests[0]), [unavailable, SKIPPED]);
        assert_eq!(outcomes(&side.tests[1]), [unavailable]);
        let created = refused != "Target.createBrowserContext";
        let methods = stand.browser.methods();
        assert_eq!(methods.iter().any(|method| method == "Target.disposeBrowserContext"), created);
    }
}

#[tokio::test(start_paused = true)]
async fn a_browser_that_never_answers_or_never_closes_is_stopped_with_its_command() {
    let mut silent = Stand { end: None, ..stand() };
    silent.browser.hang = vec!["Browser.getVersion"];
    let tests = [test("s1", [go_to("/")])];
    let began = Instant::now();
    let launch = launch();
    let side = run(&silent, &launch, &tests).await;
    assert_eq!((side.ran, side.reason), (false, Some(SideReason::BrowserFailed)));
    assert_eq!(side.tests, [TestRun::not_run(TestReason::SideNotRun)]);
    let start = launch.start_limit() + BROWSER_START;
    assert!((start..start + SECOND).contains(&began.elapsed()));

    let mut open = Stand { end: None, ..stand() };
    open.browser.hang = vec!["Browser.close"];
    let began = Instant::now();
    let side = run(&open, &launch, &tests).await;
    assert_eq!((side.ran, side.reason, side.tests[0].status), (true, None, TestStatus::Passed));
    assert!((10 * SECOND..11 * SECOND).contains(&began.elapsed()));
}

#[tokio::test(start_paused = true)]
async fn a_command_that_ended_early_tells_why_the_side_did_not_run() {
    let tests = [test("s1", [go_to("/")])];
    for (end, reason) in [
        (ended(64), SideReason::NotReady),
        (ended(65), SideReason::SeedFailed),
        (ended(66), SideReason::SeedTimedOut),
        (ended(1), SideReason::BrowserFailed),
        (ExitResult { timed_out: true, terminated: true, ..Default::default() }, SideReason::TimedOut),
    ] {
        let stand = Stand { early: Some(end), ..stand() };
        let side = run(&stand, &launch(), &tests).await;
        assert_eq!((side.ran, side.reason, side.browser), (false, Some(reason), None));
        assert_eq!(side.tests, [TestRun::not_run(TestReason::SideNotRun)]);
    }
}

#[tokio::test(start_paused = true)]
async fn a_command_whose_end_is_not_confirmed_is_an_error() {
    let tests = [test("s1", [go_to("/")])];
    let before = Stand { early: Some(ExitResult::default()), ..stand() };
    let after = Stand { end: Some(ExitResult { terminated: false, ..ended(0) }), ..stand() };
    for stand in [before, after] {
        let error = try_run(&Ctx::background(), &stand, &launch(), &tests, SIDE_STEPS).await.unwrap_err();
        assert_eq!(RuntimeFailure::code_of(&error), Some(RuntimeError::OutcomeUnknown));
    }
}

#[tokio::test(start_paused = true)]
async fn a_sides_time_ends_with_the_contexts() {
    let tests = [test("s1", [go_to("/"), shows("Refunds")])];
    // No time is left: the command does not start.
    let late = stand();
    let past = Ctx::background().with_timeout(Duration::ZERO);
    let side = try_run(&past, &late, &launch(), &tests, SIDE_STEPS).await.unwrap();
    assert_eq!((side.ran, side.reason), (false, Some(SideReason::TimeExhausted)));
    assert_eq!(side.tests, [TestRun::not_run(TestReason::SideNotRun)]);
    assert!(late.commands.lock().unwrap().is_empty());

    // It ends while a step waits: the command had no more than the context's time.
    let cut = stand();
    let short = Ctx::background().with_timeout(2 * SECOND);
    let side = try_run(&short, &cut, &launch(), &tests, SIDE_STEPS).await.unwrap();
    assert_eq!(cut.commands.lock().unwrap()[0].1.timeout, 2 * SECOND);
    assert_eq!((side.tests[0].status, side.tests[0].reason), (TestStatus::NotRun, Some(TestReason::TimeExhausted)));
}

#[tokio::test(start_paused = true)]
async fn a_run_reads_as_the_contracts_run_of_a_side() {
    let tests = [
        test("s1", [go_to("/"), at("/orders"), screenshot("never")]),
        test_of_member("s2", [go_to("/")]),
        test("s3", []),
    ];
    let side = run(&stand(), &launch(), &tests).await;
    for run in &side.tests {
        let value = jsjson::to_value(run).unwrap();
        let base: RuntimeWorkResultUiReportResultBase = jsjson::from_value(value.clone()).unwrap();
        let candidate: RuntimeWorkResultUiReportResultCandidate = jsjson::from_value(value).unwrap();
        assert_eq!((base.status, base.reason, base.steps.len()), (run.status, run.reason, run.steps.len()));
        assert_eq!(jsjson::to_value(&candidate).unwrap(), jsjson::to_value(&base).unwrap());
        for (step, read) in run.steps.iter().zip(&base.steps) {
            assert_eq!((step.phase, step.status, step.failure), (read.phase, read.status, read.failure));
            assert_eq!((step.duration_ms, &step.observed), (read.duration_ms, &read.observed));
            let screen = step.screen.as_ref().map(|screen| (screen.status, &screen.digest, &screen.path));
            assert_eq!(screen, read.screen.as_ref().map(|screen| (screen.status, &screen.digest, &screen.path)));
        }
    }
}
