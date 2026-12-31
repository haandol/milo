//! The Code Runtime's client of a delivery flow.

#[cfg(test)]
#[path = "runner_tests.rs"]
mod runner_tests;

use std::collections::HashSet;
use std::sync::Arc;

use async_trait::async_trait;
use base::Result;
use cruntime::{AnalysisKind, RuntimeCheckResult, RuntimeDiscard, RuntimeReviewResult};
use ctx::Ctx;
use jsjson::{Object, Value, arr, obj, stringify_string};
use ports::{
    CheckedReadiness, CollectedRounds, Lifecycle, Observation, Recovery, Runner, ToolReadiness, WorkResult,
    WorkspaceOwner,
};
use runtime_client::AgentCoreRunner;

use super::model::{Job, Script, Scripted};
use crate::candidates::Candidates;
use crate::repository::GUIDE_PATH;
use crate::runner::review;
use crate::tree::{items, text};

/// Where the probe writer puts its one probe.
const PROBE_PATH: &str = ".milo-evaluation/guide.mjs";

/// What a ticket says of functionality that no agreed contract covers.
pub const NEW_FUNCTIONALITY: &str = "This is new functionality.";

/// The real client, which tells the substitute of the model what to answer in each work it starts: the fixture's
/// candidate for the work's own input, with what the ticket asks for.
pub struct FlowRunner {
    pub client: Arc<AgentCoreRunner>,
    pub candidates: Arc<Candidates>,
    pub script: Arc<Script>,
}

/// The text a ticket has in the line that begins with the label, such as `Expected: `; empty without one.
fn stated<'a>(body: &'a str, label: &str) -> &'a str {
    body.lines().find_map(|line| line.strip_prefix(label)).unwrap_or_default().trim()
}

/// The text as one word of a shell command.
fn quoted(text: &str) -> String {
    format!("'{}'", text.replace('\'', r"'\''"))
}

/// What the model does in the work with this input.
pub fn answers(candidates: &Candidates, work: &Object) -> Vec<(Job, Scripted)> {
    let kind = text(work.member("run").member("kind"));
    let body = text(work.member("request").member("body"));
    let expected = stated(&body, "Expected: ");
    match (&*kind, &*work.text("phase")) {
        ("change", "plan") => vec![(Job::Plan, plan(work, stated(&body, "Where: ")))],
        ("change", "evaluate") => evaluation(work, expected),
        ("change", _) => {
            let command = format!("printf '%s\\n' {} > {GUIDE_PATH}", quoted(expected));
            of_work(
                Some(command),
                obj! {
                    "kind" => "change", "changes" => arr![], "checks" => arr![],
                    "summary" => "Rewrote the guide as requested.", "scopeChanged" => false,
                },
            )
        }
        _ => of_work(None, candidate(candidates, work, &body, expected)),
    }
}

/// The answer of the runs' work, whether or not it is a step of an explicit workflow.
fn of_work(command: Option<String>, candidate: Object) -> Vec<(Job, Scripted)> {
    let step = obj! { "candidate" => &candidate, "artifacts" => arr![] };
    vec![
        (Job::Work, Scripted { command: command.clone(), last: candidate.into() }),
        (Job::Step, Scripted { command, last: step.into() }),
    ]
}

/// A plan of every scenario, unless the ticket names a file the repository does not have: then each is a problem.
fn plan(work: &Object, place: &str) -> Scripted {
    let scenarios = items(work.member("analysis").member("workScope").member("scenarios"));
    let is_possible = place.is_empty() || place == GUIDE_PATH;
    let planned = |scenario: &Value| {
        obj! {
            "scenarioId" => scenario.member("id"),
            "interface" => format!("{GUIDE_PATH} at the repository root holds the guide as one line of plain text."),
            "testMethod" => format!(
                "Read {GUIDE_PATH} from the repository root and compare it to the expected outcome."
            ),
        }
    };
    let problem = |scenario: &Value| {
        obj! { "scenarioId" => scenario.member("id"), "reason" => format!("The repository has no {place}.") }
    };
    let plan = if is_possible {
        obj! {
            "scenarios" => scenarios.iter().map(planned).collect::<Value>(),
            "notes" => "No dependency is needed to read the guide.",
            "scenarioProblems" => arr![],
        }
    } else {
        obj! {
            "scenarios" => arr![], "notes" => "",
            "scenarioProblems" => scenarios.iter().map(problem).collect::<Value>(),
        }
    };
    Scripted { command: None, last: plan.into() }
}

/// One probe for every scenario, which compares the guide to what the ticket expects, and the judge's answer to one that
/// failed.
fn evaluation(work: &Object, expected: &str) -> Vec<(Job, Scripted)> {
    let probe = format!(
        "import {{ readFileSync }} from 'node:fs'\n\
         const guide = readFileSync('{GUIDE_PATH}', 'utf8').trim()\n\
         process.exit(guide === {} ? 0 : 1)\n",
        stringify_string(expected),
    );
    let of_scenario = |scenario: &Value| {
        obj! {
            "scenarioId" => scenario.member("id"), "paths" => arr![PROBE_PATH],
            "command" => arr!["node", PROBE_PATH],
        }
    };
    let scenarios = items(work.member("analysis").member("workScope").member("scenarios"));
    let probes = Scripted {
        command: Some(format!("mkdir -p .milo-evaluation && printf '%s' {} > {PROBE_PATH}", quoted(&probe))),
        last: obj! { "probes" => scenarios.iter().map(of_scenario).collect::<Value>() }.into(),
    };
    let judgment = obj! { "next" => "rebuild", "feedback" => "The guide does not hold the expected text." };
    vec![(Job::Probes, probes), (Job::Judge, Scripted { command: None, last: judgment.into() })]
}

/// The fixture's candidate, whose scenario and discrepancy expect what the ticket does. The review of the ticket answers
/// what the ticket says of its reason.
fn candidate(candidates: &Candidates, work: &Object, body: &str, expected: &str) -> Object {
    let is_new = body.contains(NEW_FUNCTIONALITY);
    let analysis = if is_new { AnalysisKind::Feature } else { AnalysisKind::Bug };
    let asked = work.object("ticketReview").filter(|asked| asked.member("fixed").is_nullish());
    let why = stated(body, "Why: ");
    let nothing = || obj! { "source" => "none", "text" => "" };
    let review = asked.map(|_| {
        obj! {
            "intent" => obj! { "present" => !why.is_empty(), "text" => why },
            "goal" => obj! { "present" => true, "text" => format!("The guide reads: {expected}") },
            "kpi" => nothing(),
            "tension" => nothing(),
        }
    });
    let mut candidate = candidates.candidate(work, analysis, review);
    if let Some(analysis) = candidate.object_mut("analysis") {
        let scope = analysis.object_mut("workScope");
        let scenarios = scope.and_then(|scope| scope.get_mut("scenarios"));
        expect_each(scenarios, "expectedOutcome", expected);
        expect_each(analysis.get_mut("discrepancies"), "expected", expected);
    }
    candidate
}

fn expect_each(items: Option<&mut Value>, member: &str, expected: &str) {
    let items = items.and_then(Value::as_array_mut);
    for item in items.into_iter().flatten().filter_map(Value::as_object_mut) {
        item.set(member, expected);
    }
}

#[async_trait]
impl Runner for FlowRunner {
    async fn readiness(&self, ctx: &Ctx) -> Result<ToolReadiness> {
        self.client.readiness(ctx).await
    }

    async fn perform(&self, ctx: &Ctx, input: Object, lifecycle: &Lifecycle) -> Result<WorkResult> {
        if lifecycle.attach.is_none() {
            self.script.expect(answers(&self.candidates, &input));
        }
        self.client.perform(ctx, input, lifecycle).await
    }

    async fn assess(&self, ctx: &Ctx, task: Object, lifecycle: &Lifecycle) -> Result<RuntimeReviewResult> {
        if lifecycle.attach.is_none() {
            self.script.expect([(Job::Assess, Scripted { command: None, last: review(&task).into() })]);
        }
        self.client.assess(ctx, task, lifecycle).await
    }

    async fn check(&self, ctx: &Ctx, task: Object, lifecycle: &Lifecycle) -> Result<RuntimeCheckResult> {
        self.client.check(ctx, task, lifecycle).await
    }

    async fn recover(&self, ctx: &Ctx, followed: &HashSet<String>, collected: CollectedRounds) -> Result<Recovery> {
        self.client.recover(ctx, followed, collected).await
    }

    async fn sweep(
        &self,
        ctx: &Ctx,
        followed: &HashSet<String>,
        older_than_ms: i64,
        collected: CollectedRounds,
    ) -> Result<()> {
        self.client.sweep(ctx, followed, older_than_ms, collected).await
    }

    async fn observe(&self, ctx: &Ctx, run_id: &str, collected: CollectedRounds) -> Result<Observation> {
        self.client.observe(ctx, run_id, collected).await
    }

    async fn recorded_readiness(&self, ctx: &Ctx) -> Result<Option<CheckedReadiness>> {
        self.client.recorded_readiness(ctx).await
    }

    async fn discard_workspace(
        &self,
        ctx: &Ctx,
        owner: &WorkspaceOwner,
        hook: Option<Object>,
    ) -> Result<RuntimeDiscard> {
        self.client.discard_workspace(ctx, owner, hook).await
    }
}
