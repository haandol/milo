use std::collections::{HashMap, HashSet};

use base::Result;
use cstore::{Run, UiStepRunScreenStatus, UiTestReport};
use ctx::Ctx;
use domain::{UiAccountValue, without_account_values};
use jsjson::{JsStr, Object, Value, obj};
use platform::Context;
use records::{put, stored};
use store::Redactor;

use crate::screens::put_screen;
use crate::values::{derived_id, items, or_null, text};

/// The members of a UI test step, and of its target, value and assertion, that hold free text; the others name a kind, an
/// account or a key the contract enumerates.
const STEP_TEXTS: [&str; 6] = ["route", "role", "name", "testId", "text", "label"];

/// The id of the UI test report of the run's evaluation that judged the round.
pub fn ui_test_report_id(run_id: &str, round: f64) -> String {
    derived_id(obj! { "uiTestReport" => run_id, "round" => round })
}

/// Keeps the UI test report an evaluation of the run returned for the round it judged, and answers the summary the run
/// carries. The writes are the caller's transaction's.
///
/// The report is review evidence only: nothing of it reaches the evaluation's verdict, what follows it, the next build's
/// input or a pull request's eligibility. Its captures become screen records of their own, each once by its digest, on the
/// side that first showed it; its steps name them by id.
///
/// The texts the app, the seed command and the browser produced (a side's log and browser, a step's observed text and
/// path, the texts of a test's steps, a refused file's name) are untrusted: each account's username and password become
/// the account's placeholder (see [`without_account_values`]) and the project's secrets are redacted before anything is
/// stored.
pub(crate) async fn record_ui_test_report(
    ctx: &Ctx,
    context: &Context,
    run: &Run,
    round: f64,
    plan_revision: f64,
    report: &Object,
) -> Result<Object> {
    let store = &*context.store;
    let id = ui_test_report_id(&run.id, round);
    let mask = Mask { redactor: store.redactor(ctx, &run.project_id).await?, accounts: accounts_of(run) };
    let mut recorder =
        Recorder { ctx, context, run, round, report_id: &id, mask, pngs: pngs(report), kept: HashMap::new() };

    let (mut results, mut scenarios) = (Vec::new(), Vec::new());
    for result in items(report.member("results")) {
        let base = recorder.side_run(result.member("base"), "base").await?;
        let candidate = recorder.side_run(result.member("candidate"), "candidate").await?;
        scenarios.push(obj! {
            "scenarioId" => result.member("scenarioId"),
            "base" => base.member("status"),
            "candidate" => candidate.member("status"),
            "screenshots" => shown_screens([&base, &candidate]),
        });
        results.push(obj! {
            "scenarioId" => result.member("scenarioId"),
            "base" => base,
            "candidate" => candidate,
        });
    }

    let mask = &recorder.mask;
    let sides = report.object("sides").map(|sides| {
        obj! { "base" => mask.side(sides.member("base")), "candidate" => mask.side(sides.member("candidate")) }
    });
    let refused = items(report.member("refused"));
    let (status, skip_reason) = (report.member("status"), or_null(report.member("skipReason")));
    let earlier = stored::<UiTestReport>(ctx, store, &id).await?;
    let record = context
        .entity(&run.project_id, &id)
        .object()
        .with("runId", &run.id)
        .with("round", round)
        .with("planRevision", plan_revision)
        .with("status", status)
        .with("skipReason", &skip_reason)
        .with("sides", Value::or_null(sides))
        .with("tests", items(report.member("tests")).iter().map(|test| mask.test(test)).collect::<Value>())
        .with("refused", refused.iter().map(|refusal| mask.refusal(refusal)).collect::<Value>())
        .with("results", results);
    put::<UiTestReport>(ctx, store, record, earlier.map_or(0.0, |earlier| earlier.value.revision)).await?;
    Ok(obj! {
        "reportId" => id.as_str(),
        "round" => round,
        "planRevision" => plan_revision,
        "status" => status,
        "skipReason" => skip_reason,
        "scenarios" => scenarios,
        "refused" => refused.len(),
    })
}

/// The test accounts of the run's fixed profile with their fixture values: a UI test report shows them by name only.
fn accounts_of(run: &Run) -> Vec<UiAccountValue> {
    let accounts = run.profile.factory.as_ref().and_then(|factory| factory.ui_test.as_ref()?.accounts.as_ref());
    let account = |(name, account): (&String, &cstore::ProfileFactoryUiTestAccountsValue)| UiAccountValue {
        name: name.clone(),
        username: account.username.clone(),
        password: account.password.clone(),
    };
    accounts.into_iter().flat_map(|accounts| accounts.iter()).map(account).collect()
}

/// The PNG of each capture the report carries, by its digest.
fn pngs(report: &Object) -> HashMap<&JsStr, &JsStr> {
    fn capture(screen: &Value) -> Option<(&JsStr, &JsStr)> {
        let filled = |member| screen.member(member).as_js().filter(|text| !text.is_empty());
        Some((filled("digest")?, filled("png")?))
    }
    items(report.member("screens")).iter().filter_map(capture).collect()
}

/// How many different captures the steps of the runs show.
fn shown_screens(runs: [&Object; 2]) -> usize {
    let steps = runs.into_iter().flat_map(|run| items(run.member("steps")));
    steps.filter_map(|step| step.member("screen").member("screenId").as_js()).collect::<HashSet<&JsStr>>().len()
}

/// Keeps the captures of a report as its steps come to show them.
struct Recorder<'a> {
    ctx: &'a Ctx,
    context: &'a Context,
    run: &'a Run,
    round: f64,
    report_id: &'a str,
    mask: Mask,
    pngs: HashMap<&'a JsStr, &'a JsStr>,
    /// The screen record of each digest that was kept.
    kept: HashMap<String, String>,
}

impl Recorder<'_> {
    /// One UI test's run on one side.
    async fn side_run(&mut self, run: &Value, side: &str) -> Result<Object> {
        let mut steps = Vec::new();
        for step in items(run.member("steps")) {
            let screen = match step.member("screen").as_object() {
                Some(shown) => self.screen(shown, side).await?.into(),
                None => Value::Null,
            };
            steps.push(obj! {
                "phase" => step.member("phase"),
                "status" => step.member("status"),
                "durationMs" => step.member("durationMs"),
                "failure" => or_null(step.member("failure")),
                "observed" => self.mask.shown(step.member("observed")),
                "screen" => screen,
            });
        }
        Ok(obj! { "status" => run.member("status"), "reason" => or_null(run.member("reason")), "steps" => steps })
    }

    async fn screen(&mut self, shown: &Object, side: &str) -> Result<Object> {
        let path = self.mask.shown(shown.member("path"));
        let mut status = text(shown.member("status"));
        let mut screen_id = None;
        if status == UiStepRunScreenStatus::Captured.as_str() {
            screen_id = self.keep(shown.member("digest"), side, &path).await?;
            if screen_id.is_none() {
                // A capture the evaluation did not carry is kept as one it left out.
                status = UiStepRunScreenStatus::Omitted.as_str().to_owned();
            }
        }
        Ok(obj! { "status" => status, "screenId" => Value::or_null(screen_id), "path" => path })
    }

    /// Keeps the capture with the digest and answers its screen's id; None when the report does not carry it.
    async fn keep(&mut self, digest: &Value, side: &str, path: &Value) -> Result<Option<String>> {
        let Some(png) = digest.as_js().and_then(|digest| self.pngs.get(digest)).copied() else { return Ok(None) };
        let digest = text(digest);
        if let Some(id) = self.kept.get(&digest) {
            return Ok(Some(id.clone()));
        }
        let id = derived_id(obj! { "uiScreen" => &self.run.id, "round" => self.round, "digest" => &digest });
        let screen = self
            .context
            .entity(&self.run.project_id, &id)
            .object()
            .with("runId", &self.run.id)
            .with("round", self.round)
            .with("route", if path.truthy() { path.clone() } else { "/".into() })
            .with("side", side)
            .with("digest", &digest)
            .with("png", png)
            .with("uiReportId", self.report_id);
        put_screen(self.ctx, self.context, &id, screen).await?;
        self.kept.insert(digest, id.clone());
        Ok(Some(id))
    }
}

/// Takes the values of the test accounts and the project's secrets out of a report's untrusted texts.
struct Mask {
    redactor: Redactor,
    accounts: Vec<UiAccountValue>,
}

impl Mask {
    fn masked(&self, text: &str) -> String {
        self.redactor.redact(&without_account_values(text, &self.accounts))
    }

    /// A reported text without what it must not show; null for anything that is no text.
    fn shown(&self, value: &Value) -> Value {
        Value::or_null(value.as_js().map(|text| self.masked(&text.well_formed())))
    }

    /// One side's start as the report keeps it.
    fn side(&self, side: &Value) -> Object {
        let preparation = side.member("preparation").as_object().map(|prepared| {
            obj! { "status" => prepared.member("status"), "durationMs" => prepared.member("durationMs") }
        });
        obj! {
            "ran" => side.member("ran"),
            "reason" => or_null(side.member("reason")),
            "preparation" => Value::or_null(preparation),
            "log" => self.shown(side.member("log")),
            "browser" => self.shown(side.member("browser")),
        }
    }

    /// A test as the evaluator wrote it, but for any account value or secret a text of its steps holds.
    fn test(&self, test: &Value) -> Value {
        match test.as_object() {
            Some(written) => written.clone().with("steps", self.steps(written.member("steps"))).into(),
            None => test.clone(),
        }
    }

    fn steps(&self, value: &Value) -> Value {
        match value {
            Value::Array(values) => values.iter().map(|value| self.steps(value)).collect(),
            Value::Object(object) => {
                let member = |(key, value): (&JsStr, &Value)| {
                    let is_text = value.as_js().is_some();
                    let is_free = STEP_TEXTS.iter().any(|name| *key == **name);
                    let value = match (is_text, is_free) {
                        (true, true) => self.shown(value),
                        (true, false) => value.clone(),
                        (false, _) => self.steps(value),
                    };
                    (key.to_owned(), value)
                };
                Value::Object(object.iter().map(member).collect())
            }
            _ => value.clone(),
        }
    }

    fn refusal(&self, refusal: &Value) -> Object {
        obj! {
            "file" => self.shown(refusal.member("file")),
            "scenarioId" => or_null(refusal.member("scenarioId")),
            "reason" => refusal.member("reason"),
        }
    }
}
