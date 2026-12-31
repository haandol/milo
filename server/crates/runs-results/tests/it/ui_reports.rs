//! The UI test report an evaluation returns beside its verdict: kept as review evidence, masked, and without a say in
//! what follows.

use std::sync::Arc;

use base::{Result, err};
use cstore::{Screen, UiTestReport};
use futures::FutureExt;
use jsjson::{Object, Value, obj};
use replaytest::{Answer, Case, Records, World, replay};
use runs_results::ui_test_report_id;
use store::{Kind, atomic};
use work_domain::runs::repeated_failure_reason;

use crate::recording::{RECORDING, accepted, is_canonical, is_of_kind, recorded_run, with_argument};
use crate::scene::{Scene, Watched, edit_records, make, results_over};

/// The UI test account that the runs' profiles declare, with its fixture values.
const ACCOUNT: &str = "member";
const USERNAME: &str = "member@example.test";
const PASSWORD: &str = "local-pass-7Qz";

/// The digests of the capture on each side.
const BASE_SHOT: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const CANDIDATE_SHOT: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";

/// How the candidate fared in the UI test of a report. The base passes it.
#[derive(Clone, Copy)]
enum Candidate<'a> {
    Passed,
    /// The page showed this instead.
    Failed(&'a str),
}

/// A recorded evaluation of a change whose judge answered, the plan revision it judged and a scenario of it.
struct Evaluation {
    case: &'static Case,
    plan_revision: f64,
    scenario: String,
}

impl Evaluation {
    /// The first of the kind that ended in the stage. Its run is no replay of a benchmark, and its profile declares no
    /// factory settings.
    fn ended_in(stage: &str, is_stalled: bool) -> Evaluation {
        let case = accepted("acceptEvaluation", |case| {
            let result = case.args.member("result");
            let run = recorded_run(case, case.before).expect("the recorded run");
            let ended_in = recorded_run(case, case.after).expect("the recorded run").text("stage");
            result.member("businessAssessment").truthy()
                && result.member("stalled").truthy() == is_stalled
                && ended_in == stage
                && run.member("benchmark").is_nullish()
                && run.member("profile").member("factory").is_nullish()
                && run.array("attempts").is_some_and(|attempts| !attempts.is_empty())
        });
        let assessment = case.args.member("result").member("businessAssessment");
        let receipts = assessment.member("receipts").as_array().expect("the receipts");
        Evaluation {
            case,
            plan_revision: assessment.member("planRevision").as_number().expect("the plan's revision"),
            scenario: receipts[0].as_object().expect("a receipt").text("scenarioId"),
        }
    }

    fn passed() -> Evaluation {
        Evaluation::ended_in("checks_passed", false)
    }

    fn run_id(&self) -> String {
        self.case.args.text("id")
    }

    /// The records the evaluation began with, on a run whose profile declares the UI test account.
    async fn scene(&self) -> Option<Scene> {
        self.scene_with(|_| {}).await
    }

    /// The same with the run changed further.
    async fn scene_with(&self, edit: impl Fn(&mut Object)) -> Option<Scene> {
        let id = self.run_id();
        let edit = |kind, record: &mut Object| {
            if kind == Kind::Runs && record.text("id") == id {
                let account = obj! { "username" => USERNAME, "password" => PASSWORD };
                let ui_test = obj! { "seed" => ["node", "seed.mjs"], "accounts" => obj! { ACCOUNT => account } };
                record.object_mut("profile").expect("the profile").set("factory", obj! { "uiTest" => ui_test });
                edit(record);
            }
        };
        Scene::edited(self.case, edit).await
    }

    fn with_report(&self, report: Option<&Object>) -> Case {
        with_argument(self.case, "result", |result| {
            if let Some(report) = report {
                result.set("uiReport", report);
            }
        })
    }

    /// The report of a test of the scenario that ran on both sides, each with a capture, and of a second file that was
    /// refused.
    fn ran(&self, candidate: Candidate) -> Object {
        let passed = |digest: &str| {
            let last = step("test", "passed").with("screen", shot(digest, "/orders"));
            let steps = [step("login", "passed"), step("test", "passed"), step("test", "passed"), last];
            obj! { "status" => "passed", "reason" => Value::Null, "steps" => steps }
        };
        let candidate = match candidate {
            Candidate::Passed => passed(CANDIDATE_SHOT),
            Candidate::Failed(observed) => {
                let failed = step("test", "failed")
                    .with("failure", "mismatch")
                    .with("observed", observed)
                    .with("screen", shot(CANDIDATE_SHOT, &format!("/orders/{USERNAME}")));
                let steps = [step("login", "passed"), step("test", "passed"), failed, step("test", "skipped")];
                obj! { "status" => "failed", "reason" => Value::Null, "steps" => steps }
            }
        };
        obj! {
            "planRevision" => self.plan_revision,
            "status" => "ran",
            "skipReason" => Value::Null,
            "sides" => obj! { "base" => side("seeded"), "candidate" => side("seeded") },
            "tests" => [ui_test(&self.scenario, "orders")],
            "refused" => [refusal(".milo-evaluation/ui/extra.json", "malformed")],
            "results" => [obj! {
                "scenarioId" => &self.scenario,
                "digest" => "fingerprint",
                "base" => passed(BASE_SHOT),
                "candidate" => candidate,
            }],
            "screens" => [
                obj! { "digest" => BASE_SHOT, "png" => "iVBORw0KGgoA" },
                obj! { "digest" => CANDIDATE_SHOT, "png" => "iVBORw0KGgoB" },
            ],
        }
    }

    /// The report of tests that were written and not run.
    fn skipped(&self, reason: &str, tests: Vec<Object>) -> Object {
        let nothing = || Value::Array(Vec::new());
        obj! {
            "planRevision" => self.plan_revision,
            "status" => "skipped",
            "skipReason" => reason,
            "sides" => Value::Null,
            "tests" => tests,
            "refused" => nothing(),
            "results" => nothing(),
            "screens" => nothing(),
        }
    }
}

/// A UI test of the scenario as an evaluator writes it.
fn ui_test(scenario: &str, label: &str) -> Object {
    let expected = obj! { "kind" => "text", "text" => "Orders" };
    obj! {
        "scenarioId" => scenario,
        "account" => ACCOUNT,
        "steps" => [
            obj! { "action" => "goto", "route" => "/orders" },
            obj! { "action" => "expect", "assert" => expected },
            obj! { "action" => "screenshot", "label" => label },
        ],
    }
}

fn step(phase: &str, status: &str) -> Object {
    obj! {
        "phase" => phase,
        "status" => status,
        "durationMs" => 12.0,
        "failure" => Value::Null,
        "observed" => Value::Null,
        "screen" => Value::Null,
    }
}

fn shot(digest: &str, path: &str) -> Object {
    obj! { "status" => "captured", "digest" => digest, "path" => path }
}

/// The start of a side with what its seed command printed.
fn side(log: &str) -> Object {
    obj! {
        "ran" => true,
        "reason" => Value::Null,
        "preparation" => obj! { "status" => "passed", "durationMs" => 40.0 },
        "log" => log,
        "browser" => "Chrome/156.0.8078.149",
    }
}

fn refusal(file: &str, reason: &str) -> Object {
    obj! { "file" => file, "scenarioId" => Value::Null, "reason" => reason }
}

fn is_ui_capture(kind: Kind, record: &Object) -> bool {
    kind == Kind::Screens && !record.member("uiReportId").is_nullish()
}

/// What a scene holds besides the UI tests, their report and its captures.
async fn without_ui_tests(scene: &Scene) -> Records {
    let mut records = Records::default();
    for (kind, mut record) in scene.records().await.all() {
        if kind == Kind::UiTestReports || is_ui_capture(kind, &record) {
            continue;
        }
        if kind == Kind::Runs {
            record.delete("evaluationUiTests");
            record.delete("uiTestReport");
        }
        records.insert(kind, record.text("id"), record.to_json());
    }
    records
}

/// Whatever a report holds, the same probes and receipts give the run and its request the same records: after an evaluation
/// that passed, one whose scenario failed and one whose judge stalled.
#[tokio::test(flavor = "multi_thread")]
async fn a_report_changes_nothing_that_follows_an_evaluation() {
    let outcomes = [
        ("checks_passed", "no_tests", false),
        ("repairing", "scenario_failed", false),
        ("repairing", "not_run", true),
    ];
    for (stage, skipped, is_stalled) in outcomes {
        let evaluation = Evaluation::ended_in(stage, is_stalled);
        let Some(scene) = evaluation.scene().await else { return };
        scene.make(evaluation.case).await.unwrap();
        assert_eq!(scene.run(evaluation.case).await.text("stage"), stage);
        let expected = without_ui_tests(&scene).await;

        let reports = [
            evaluation.ran(Candidate::Failed("Orders missing")),
            evaluation.ran(Candidate::Passed),
            evaluation.skipped(skipped, vec![ui_test(&evaluation.scenario, "orders")]),
        ];
        for report in &reports {
            let Some(scene) = evaluation.scene().await else { return };
            scene.make(&evaluation.with_report(Some(report))).await.unwrap();
            assert_eq!(scene.listed::<UiTestReport>().await.len(), 1);
            let differences = without_ui_tests(&scene).await.differences(&expected, &RECORDING.kinds);
            assert!(differences.is_empty(), "{stage}: {}", differences.join("\n"));
        }
    }
}

/// The report is a record of its own for the round it judged. Its steps name its captures, which are screen records of the
/// run, each kept once, on the side that first showed it. Markup the page showed stays text, and a secret in it is
/// redacted. The run carries the summary.
#[tokio::test(flavor = "multi_thread")]
async fn an_evaluation_keeps_its_report_with_its_captures() {
    let evaluation = Evaluation::passed();
    let distinct = evaluation.ran(Candidate::Failed("<b>x</b> project-secret-91"));
    let mut shared = distinct.clone();
    let failed = failed_step(&mut shared).expect("the failed step");
    failed.set("screen", shot(BASE_SHOT, "/orders"));

    let candidate_side = ("candidate", CANDIDATE_SHOT);
    for (report, captures, candidate_capture) in [(distinct, 2, candidate_side), (shared, 1, ("base", BASE_SHOT))] {
        let Some(scene) = evaluation.scene().await else { return };
        scene.world.store.register_sensitive_value("project-secret-91");
        let case = evaluation.with_report(Some(&report));
        scene.make(&case).await.unwrap();

        let run = scene.run(&case).await;
        let round = run.array("attempts").and_then(<[Value]>::last).expect("the round").member("round").as_number();
        let round = round.expect("the round's number");
        let report_id = ui_test_report_id(&evaluation.run_id(), round);
        let summary = obj! {
            "reportId" => &report_id,
            "round" => round,
            "planRevision" => evaluation.plan_revision,
            "status" => "ran",
            "skipReason" => Value::Null,
            "scenarios" => [obj! {
                "scenarioId" => &evaluation.scenario,
                "base" => "passed",
                "candidate" => "failed",
                "screenshots" => captures,
            }],
            "refused" => 1,
        };
        assert_eq!(run.member("uiTestReport").to_json(), summary.to_json());

        let [kept]: [UiTestReport; 1] = scene.listed().await.try_into().expect("one report");
        assert_eq!((&*kept.id, &*kept.run_id), (&*report_id, &*evaluation.run_id()));
        assert_eq!((kept.round, kept.plan_revision), (round, evaluation.plan_revision));

        let mut screens: Vec<Screen> = scene.listed().await;
        screens.retain(|screen| screen.ui_report_id.is_some());
        assert_eq!(screens.len(), captures);
        for screen in &screens {
            assert_eq!((&*screen.run_id, screen.round), (&*evaluation.run_id(), round));
            assert_eq!(screen.ui_report_id.as_deref(), Some(&*report_id));
        }
        let shown = |step: &cstore::UiStepRun| {
            let screen = step.screen.as_ref().expect("the step's screen");
            assert_eq!(screen.status.as_str(), "captured");
            let named = screens.iter().find(|kept| Some(&kept.id) == screen.screen_id.as_ref());
            let named = named.expect("the capture the step names");
            (named.side.as_str().to_owned(), named.digest.clone())
        };
        let result = &kept.results[0];
        let base = result.base.steps.last().expect("the base's steps");
        assert_eq!(shown(base), ("base".to_owned(), BASE_SHOT.to_owned()));
        let failed = &result.candidate.steps[2];
        assert_eq!(failed.observed.as_deref(), Some("<b>x</b> [redacted]"));
        let (side, digest) = candidate_capture;
        assert_eq!(shown(failed), (side.to_owned(), digest.to_owned()));
    }
}

/// The candidate's failed step in a report.
fn failed_step(report: &mut Object) -> Option<&mut Object> {
    let result = report.get_mut("results")?.as_array_mut()?.first_mut()?.as_object_mut()?;
    result.object_mut("candidate")?.get_mut("steps")?.as_array_mut()?.get_mut(2)?.as_object_mut()
}

/// A seed command that prints the password, a page and a path that show the username, a refused file named after it and
/// the text of a step leave only the account's placeholders in the report, the run, the captures and the audit. The run's
/// profile declares the values, and its fixed tests run as they were written.
#[tokio::test(flavor = "multi_thread")]
async fn no_text_of_a_report_keeps_an_accounts_values() {
    let evaluation = Evaluation::passed();
    let signed_in = format!("Signed in as {USERNAME}");
    let browser = format!("Chrome {USERNAME}");
    let base = side(&format!("seeded {PASSWORD}")).with("browser", browser);
    let candidate = side(&format!("created {USERNAME} with {PASSWORD}"));
    let report = evaluation
        .ran(Candidate::Failed(&signed_in))
        .with("sides", obj! { "base" => base, "candidate" => candidate })
        .with("refused", [refusal(&format!(".milo-evaluation/ui/{USERNAME}.json"), "unsafe_path")])
        .with("tests", [ui_test(&evaluation.scenario, &format!("signed in as {USERNAME}"))]);
    let Some(scene) = evaluation.scene().await else { return };
    let case = evaluation.with_report(Some(&report));
    scene.make(&case).await.unwrap();

    let mut run = scene.run(&case).await;
    run.delete("profile");
    run.delete("evaluationUiTests");
    let records = scene.records().await;
    let [report] = records.objects(Kind::UiTestReports).try_into().expect("one report");
    let report = report.to_json();
    let mut kept = vec![run.to_json(), report.clone()];
    kept.extend(records.of(Kind::Screens).map(|(_, json)| json.to_owned()));
    kept.extend(scene.world.audits().await);
    for text in kept {
        assert!(!text.contains(USERNAME) && !text.contains(PASSWORD), "{text}");
    }
    for placeholder in ["[account:member.password]", "[account:member.username]"] {
        assert!(report.contains(placeholder), "{report}");
    }
}

/// The first evaluation of a plan revision fixes the UI tests it wrote, also when its judge stalled and they were not run,
/// and a later one keeps them. One whose writer fixed no probe fixes no UI test either, as the next evaluation writes both
/// anew. A report of another plan revision fixes nothing and is not kept.
#[tokio::test(flavor = "multi_thread")]
async fn the_first_evaluation_of_a_plan_revision_fixes_its_ui_tests() {
    let passed = Evaluation::passed();
    let stalled = Evaluation::ended_in("repairing", true);
    let tests = |evaluation: &Evaluation, label: &str| -> Value { [ui_test(&evaluation.scenario, label)].into() };
    let ran = passed.with_report(Some(&passed.ran(Candidate::Passed)));
    let not_run = stalled.skipped("not_run", vec![ui_test(&stalled.scenario, "written")]);
    let not_run = stalled.with_report(Some(&not_run));
    let without_probes = with_argument(&ran, "result", |result| {
        let assessment = result.object_mut("businessAssessment").expect("the assessment");
        assessment.set("probes", Value::Array(Vec::new())).set("receipts", Value::Array(Vec::new()));
    });
    let of_another = passed.ran(Candidate::Passed).with("planRevision", passed.plan_revision + 1.0);
    let of_another = passed.with_report(Some(&of_another));

    let (nothing, fixed) = (Value::Undefined, tests(&passed, "fixed"));
    let evaluations = [
        ("first", &passed, &ran, &nothing, tests(&passed, "orders"), Some("ran")),
        ("first, stalled", &stalled, &not_run, &nothing, tests(&stalled, "written"), Some("skipped")),
        ("first, without a probe", &passed, &without_probes, &nothing, Value::Undefined, Some("ran")),
        ("later", &passed, &ran, &fixed, fixed.clone(), Some("ran")),
        ("of another plan revision", &passed, &of_another, &nothing, Value::Undefined, None),
    ];
    for (name, evaluation, case, before, expected, status) in evaluations {
        let fixed_before = |run: &mut Object| {
            if !before.is_undefined() {
                run.set("evaluationUiTests", before);
            }
        };
        let Some(scene) = evaluation.scene_with(fixed_before).await else { return };
        scene.make(case).await.unwrap();
        let run = scene.run(case).await;
        assert_eq!(run.member("evaluationUiTests"), &expected, "{name}");
        let shown = run.member("uiTestReport").as_object().map(|report| report.text("status"));
        assert_eq!(shown.as_deref(), status, "{name}");
        assert_eq!(scene.listed::<UiTestReport>().await.len(), usize::from(status.is_some()), "{name}");
        if name == "first, without a probe" {
            let probes = run.member("evaluationProbes");
            assert!(probes.is_nullish() || probes.as_array().is_some_and(<[Value]>::is_empty));
        }
    }
}

/// What an earlier evaluation left on a run.
#[derive(Clone, Copy)]
struct Earlier {
    has_report: bool,
    has_fixed_tests: bool,
}

impl Earlier {
    /// What the call has to clear from its run: an evaluation and a build the report, and the adoption of a plan the fixed
    /// tests of the plan before. None for another call.
    fn cleared_by(case: &Case) -> Option<Earlier> {
        let run = recorded_run(case, case.before)?;
        let plans = |run: &Object| run.array("plans").map_or(0, <[Value]>::len);
        let is_plan_adopted = || {
            let after = recorded_run(case, case.after);
            run.member("benchmark").is_nullish() && after.is_some_and(|after| plans(&after) > plans(&run))
        };
        let is_plan = match &*case.call {
            "acceptPlan" if is_plan_adopted() => true,
            "acceptEvaluation" => false,
            "accept" if is_of_kind(case, "change") => false,
            _ => return None,
        };
        Some(Earlier { has_report: !is_plan, has_fixed_tests: is_plan })
    }

    fn left_on(self, run: &mut Object) {
        if self.has_report {
            let scenario = obj! {
                "scenarioId" => "earlier",
                "base" => "passed",
                "candidate" => "failed",
                "screenshots" => 1,
            };
            let report = obj! {
                "reportId" => "earlier-report",
                "round" => 1,
                "planRevision" => 1,
                "status" => "ran",
                "skipReason" => Value::Null,
                "scenarios" => [scenario],
                "refused" => 0,
            };
            run.set("uiTestReport", report);
        }
        if self.has_fixed_tests {
            run.set("evaluationUiTests", [ui_test("earlier", "earlier")]);
        }
    }

    /// Changes the call's run among the records.
    fn left(self, case: &Case) -> impl Fn(Kind, &mut Object) {
        let id = case.args.text("id");
        move |kind, record| {
            if kind == Kind::Runs && record.text("id") == id {
                self.left_on(record);
            }
        }
    }
}

/// An evaluation without a report of its own and a build, whatever follows it, leave the run without the earlier report. A
/// plan leaves it without the fixed tests, so that the first evaluation of the new revision fixes its own. Everything
/// else they write is as recorded.
#[tokio::test(flavor = "multi_thread")]
async fn no_earlier_report_outlives_the_work_after_it() {
    for call in ["accept", "acceptPlan", "acceptEvaluation"] {
        accepted(call, |case| Earlier::cleared_by(case).is_some());
    }
    let is_later_work =
        |case: &Case| case.failure.is_none() && is_canonical(case) && Earlier::cleared_by(case).is_some();
    let differences = replay(&RECORDING, is_later_work, |all| all, accept_after_an_evaluation).await;
    assert!(differences.is_empty(), "{} differences\n{}", differences.len(), differences.join("\n"));
}

async fn accept_after_an_evaluation(case: &Case, world: &World) -> Result<Answer> {
    let earlier = Earlier::cleared_by(case).expect("later work");
    edit_records(world, case, earlier.left(case)).await;
    make(&world.ctx, &results_over(world.store.clone(), case), case).await?;
    Ok(Answer::Compared)
}

/// Its evaluation runs them.
#[tokio::test(flavor = "multi_thread")]
async fn a_build_keeps_the_fixed_ui_tests() {
    let build = accepted("accept", |case| is_of_kind(case, "change"));
    let earlier = Earlier { has_report: true, has_fixed_tests: true };
    let Some(scene) = Scene::edited(build, earlier.left(build)).await else { return };
    scene.make(build).await.unwrap();
    let run = scene.run(build).await;
    assert!(!run.has("uiTestReport"));
    assert_eq!(run.member("evaluationUiTests"), &[ui_test("earlier", "earlier")].into());
}

/// A write of the acceptance that fails leaves no report and no capture either.
#[tokio::test(flavor = "multi_thread")]
async fn a_failed_acceptance_keeps_no_report() {
    let evaluation = Evaluation::passed();
    let Some(scene) = evaluation.scene().await else { return };
    let before = scene.records().await;
    let lost = err!("the connection to the store was lost");
    let losing = {
        let lost = lost.clone();
        move |kind| {
            let written = if kind == Kind::Runs { Err(lost.clone()) } else { Ok(()) };
            std::future::ready(written).boxed()
        }
    };
    let losing = Arc::new(Watched { store: scene.world.store.clone(), before: losing });
    let case = evaluation.with_report(Some(&evaluation.ran(Candidate::Failed("missing"))));
    let failed = make(&scene.world.ctx, &results_over(losing, &case), &case).await;
    assert!(failed.is_err_and(|error| error.same(&lost)));
    scene.assert_holds(&before).await;
}

/// Three evaluations whose rounds failed alike end the run with the repeated failure, also when they differ in their UI
/// test reports.
#[tokio::test(flavor = "multi_thread")]
async fn rounds_that_differ_only_in_their_ui_results_repeat_the_same_failure() {
    let evaluation = Evaluation::ended_in("repairing", false);
    let (failed, skipped) =
        (evaluation.ran(Candidate::Failed("missing")), evaluation.skipped("scenario_failed", Vec::new()));
    let recorded = recorded_run(evaluation.case, evaluation.case.before).expect("the recorded run");
    let build = recorded.array("attempts").and_then(<[Value]>::last).and_then(Value::as_object).expect("a build");
    for reports in [[None, Some(&failed), Some(&skipped)], [None; 3]] {
        let unspent = |run: &mut Object| {
            let limits = obj! { "activeMs" => 86_400_000.0, "rounds" => 10.0 };
            run.object_mut("budget").expect("the budget").set("limits", limits);
        };
        let Some(scene) = evaluation.scene_with(unspent).await else { return };
        for (round, report) in reports.into_iter().enumerate() {
            if round > 0 {
                built_again(&scene, evaluation.case, build).await;
            }
            scene.make(&evaluation.with_report(report)).await.unwrap();
        }
        let run = scene.run(evaluation.case).await;
        assert_eq!((&*run.text("status"), run.text("reason")), ("failed", repeated_failure_reason().to_owned()));
    }
}

/// Gives the run one more round, built as the recorded one, that waits for its evaluation.
async fn built_again(scene: &Scene, case: &Case, build: &Object) {
    let mut run = scene.run(case).await;
    let rounds = run.number("rounds").expect("the rounds") + 1.0;
    let attempts = run.get_mut("attempts").and_then(Value::as_array_mut).expect("the attempts");
    attempts.push(build.clone().with("round", rounds).into());
    let run = run
        .with("rounds", rounds)
        .with("status", "running")
        .with("stage", "evaluating")
        .with("phase", "evaluating")
        .with("reason", Value::Null);
    let revision = run.number("revision").expect("the run's revision") as i64;
    let (store, run) = (&*scene.world.store, &run.to_json());
    let put = |ctx| async move { store.put(&ctx, Kind::Runs, run.as_str().into(), revision).await };
    atomic(store, &scene.world.ctx, put).await.expect("the next round");
}
