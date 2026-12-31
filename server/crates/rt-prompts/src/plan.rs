use base::Result;
use cruntime::{BusinessScenario, RuntimeWorkInput, RuntimeWorkInputDecision};
use jsjson::{Object, Value};

use crate::BOUNDARY;
use crate::data::{data, line};
use crate::work::stated;

const PLANNING: &str = "Plan phase of a change run. Read the fixed start point in /workspace and never create, change or delete a file. For every scenario in scenarios return exactly one entry {scenarioId, interface, testMethod}. interface is the observable interface the build will provide for the scenario: the commands to run, modules and functions with their signatures, routes, files, inputs and outputs. testMethod is how a test drives the scenario input through that interface and checks the expected outcome, run from the repository root without network, credentials or installed dependencies, with only the runtime image tools and the declared languageTools on PATH; it adds no pass condition the approved scenario does not state. Each scenario carries the verification the analysis fixed, its pre-merge method with the repository basis: plan the interface and testMethod on that method, and for a not_checkable one say in testMethod why it cannot run before merge instead of reporting it in scenarioProblems. The build's registered checks and the tests it adds run separately, in a workspace the hooks prepared with the project's dependencies, so a scenario verified by one of them is executable even when no test can run it without them. Then let testMethod drive what a program without installed dependencies can observe of the outcome, through a module of plain functions the interface provides where the outcome allows one; when nothing of it can be observed that way, say so in testMethod and name the check that covers it: the scenario goes on without this evidence and people review it. A separate evaluator writes the tests from the scenarios with their interface and testMethod alone and never sees the repository, its code, the change of an earlier build or the files it changed, so name in interface and testMethod everything such a test needs and only what the build will provide through the interface: never implementation code, what an earlier build changed or a list of changed files. The approved criterion, input and expected outcome are fixed: never restate, reword or alter them; the scenario behavior (changed or preserved) decides what passing means. When neither its fixed verification nor any test can execute an approved scenario as approved, or it would have to change, report it in scenarioProblems with its scenarioId and the reason instead of planning around it. notes are public notes that go to the build only; the evaluator never receives them. ";

/// What a project whose UI test lane is on adds: the evaluator also writes UI tests from the plan alone, so the
/// interface of a scenario a screen shows names what such a test operates.
const UI_PLANNING: &str = "The project also runs UI tests that the evaluator writes from PLAN.json alone and that a browser drives on the app: for a scenario a screen shows, interface also names its route (path only) and the elements a test operates or checks, by accessible role and name or by data-testid. testMethod is unchanged. Signing in is the administrator's and needs no planning. ";

const REPLANNING: &str = "This is a re-plan. previousPlan is the adopted plan it revises. evaluationFeedback is the evaluation's own claim of what must change in how the scenarios are tested, not evidence; repairEvidence is what the control service established about the last evaluated build. Revise the interfaces and test methods so that every scenario can be executed and judged, and keep what still holds. ";

const REJECTED_PLAN: &str = "planRejection is why the control service did not adopt the previous plan attempt: its own finding, which this plan must resolve. ";

/// The prompt of a change run's plan phase: one read-only process that reads the fixed start point and writes, for every
/// required scenario, the interface the build provides and an offline test method, never the approved wording. Each
/// scenario reaches the planner with its approved wording, whether the request stated it or the analysis supplemented
/// it, and the pre-merge method the analysis fixed; the decisions carry their approved wording alone. The interfaces and
/// test methods go to an evaluator that never sees the code, so they name only what the build provides; the free-text
/// notes go to the build only. When the profile declares both a preview and UI tests, the interfaces also name the
/// routes and elements of the scenarios a screen shows.
pub fn plan_prompt(input: &RuntimeWorkInput) -> Result<String> {
    let factory = input.run.profile.factory.as_ref();
    let scope = input.analysis.get().and_then(|analysis| analysis.work_scope.as_ref());
    let scenarios = scope.map_or(&[][..], |scope| &scope.scenarios);
    let scenarios: Vec<Object> = scenarios.iter().map(scenario).collect::<Result<_>>()?;
    let decisions: Vec<Object> = input.decisions.iter().map(decision).collect();
    let tools = factory.and_then(|factory| factory.tools.as_ref());
    let object = Object::new()
        .with("request", data(&input.request)?)
        .with("scenarios", scenarios)
        .with("decisions", decisions)
        .with("previousPlan", data(&input.plan)?)
        .with("evaluationFeedback", data(&input.evaluation_feedback)?)
        .with("planRejection", data(&input.plan_rejection)?)
        .with("repairEvidence", data(&input.repair_evidence)?)
        .with("languageTools", tools.map_or_else(|| Ok(Object::new().into()), data)?);

    let mut prompt = format!("{BOUNDARY}\n\n{PLANNING}");
    if factory.is_some_and(|factory| factory.preview.is_some() && factory.ui_test.is_some()) {
        prompt.push_str(UI_PLANNING);
    }
    if input.plan.is_value() {
        prompt.push_str(REPLANNING);
    }
    if stated(&input.plan_rejection) {
        prompt.push_str(REJECTED_PLAN);
    }
    prompt.push_str("Return only the structured plan.\n\nPlan input (data):\n");
    prompt.push_str(&line(object)?);
    Ok(prompt)
}

/// A required scenario's approved wording, as the planner and the evaluator receive it.
fn approved_wording(scenario: &BusinessScenario) -> Object {
    Object::new()
        .with("id", &scenario.id)
        .with("criterion", &scenario.criterion)
        .with("input", &scenario.input)
        .with("expectedOutcome", &scenario.expected_outcome)
        .with("behavior", Value::or_null(scenario.behavior.map(|behavior| behavior.as_str())))
}

/// A scenario of the analysis: its approved wording, where the wording comes from and the pre-merge method the analysis
/// fixed.
fn scenario(scenario: &BusinessScenario) -> Result<Object> {
    Ok(approved_wording(scenario)
        .with("source", scenario.source.as_str())
        .with("verification", data(&scenario.verification)?))
}

fn decision(decision: &RuntimeWorkInputDecision) -> Object {
    let required = decision.required_scenarios.iter().flatten().map(approved_wording);
    Object::new()
        .with("title", &decision.title)
        .with("body", &decision.body)
        .with("verification", decision.verification.as_slice())
        .with("requiredScenarios", required.collect::<Vec<_>>())
}
