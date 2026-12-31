//! The steps of a profile's workflow: what each one receives and delivers, which checks count, and what the runner
//! observes of them.

use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use cruntime::{
    Check, EvaluationProbe, RuntimeReviewEvidence, RuntimeWorkInput, RuntimeWorkInputPhase as Phase,
    RuntimeWorkResult, RuntimeWorkflowObservation, TOOL_VERSION, Workflow,
};
use ctx::Ctx;
use domain::{Stage, WorkflowProfile, validate_workflow_execution};
use fingerprint::fingerprint;
use rt_evidence::workflowartifacts::fixed_artifacts;
use rt_runner::{Hooks, RoundResult};
use serde_json::{Value, json};

use crate::harness::app_server::Turn;
use crate::harness::json::{assert_matches, data, plain, typed};
use crate::harness::phases::scope_of;
use crate::harness::work::{
    SHA, answer_check, candidate, change, check, check_only, digest, file, next_round, step, with_workflow, work,
    write_answer, writer_and_checker,
};
use crate::harness::{Clock, Harness, Setup, action, directory, perform};

/// A build with a workflow of one step.
fn build(checks: &[Check]) -> RuntimeWorkInput {
    with_workflow(work(Stage::Change, checks))
}

/// A build whose writer hands its change to a checker.
fn handed_over(checks: &[Check]) -> RuntimeWorkInput {
    writer_and_checker(work(Stage::Change, checks))
}

fn workflow(work: &mut RuntimeWorkInput) -> &mut Workflow {
    work.run.profile.workflow.as_mut().unwrap()
}

/// Appends a step like the workflow's last one, which receives what that one does and delivers.
fn append(work: &mut RuntimeWorkInput, id: &str) {
    let workflow = workflow(work);
    let last = workflow.steps.last().unwrap();
    let mut next = last.clone();
    next.id = id.to_owned();
    next.inputs.extend(last.outputs.clone());
    let handoff = json!({"from": last.id, "to": id, "artifacts": next.inputs});
    workflow.handoffs.push(typed(handoff));
    workflow.steps.push(next);
}

/// Writes `after` as the answer of a workflow's one step.
fn finish(turn: &Turn) -> Value {
    turn.write("answer.txt", "after");
    step(candidate(Stage::Change))
}

/// Leaves the workspace as it is.
fn keep(_: &Turn) -> Value {
    step(candidate(Stage::Change))
}

fn observations(result: &RuntimeWorkResult) -> &[RuntimeWorkflowObservation] {
    result.workflow_observations.as_deref().unwrap()
}

/// Whether the controller accepts what was observed as a complete path of the workflow.
fn is_complete(work: &RuntimeWorkInput, result: &RuntimeWorkResult) -> bool {
    let profile = &work.run.profile;
    let profile = WorkflowProfile {
        stages: profile.stages.clone(),
        checks: profile.checks.clone(),
        limits: profile.limits.clone(),
        workflow: Some(jsjson::to_value(&profile.workflow).unwrap()),
    };
    validate_workflow_execution(&profile, work.run.kind, observations(result)).is_ok()
}

fn paths(result: &RuntimeWorkResult) -> Vec<&str> {
    result.candidate.changes.iter().flatten().map(|change| &*change.path).collect()
}

const STEP: &str = "Dispatched workflow step and delivered artifacts";

/// The data of a workflow step's prompt.
struct Dispatched {
    /// The step with its handoffs and artifacts.
    step: Value,
    fixed: Value,
}

impl Dispatched {
    fn of(turn: &Turn) -> Dispatched {
        Dispatched { step: data(&turn.text, STEP), fixed: data(&turn.text, "Fixed context") }
    }

    fn artifacts(&self) -> &[Value] {
        self.step["artifacts"].as_array().unwrap()
    }

    fn artifact(&self, id: &str) -> &Value {
        self.artifacts().iter().find(|artifact| artifact["id"] == id).unwrap()
    }

    /// The value of a delivered artifact. One the prompt names by the fields of its fixed context has the value the work
    /// fixed, once those fields are seen to hold it.
    fn value(&self, work: &RuntimeWorkInput, artifact: &Value) -> Value {
        let Some(fields) = artifact.get("contextFields") else { return artifact["value"].clone() };
        let id = artifact["id"].as_str().unwrap();
        let value = plain(&fixed_artifacts(work).unwrap()[id].value);
        let fields = fields.as_array().unwrap().iter().map(|field| field.as_str().unwrap());
        let held: Vec<_> = fields.map(|field| self.fixed[field].clone()).collect();
        if id != "fixed_source" {
            assert_eq!(held, std::slice::from_ref(&value), "{id}");
            return value;
        }
        let files = value["files"].as_array().unwrap();
        let paths = files.iter().map(|file| file["path"].clone()).collect::<Value>();
        assert!(files.iter().all(|file| file["kind"] == "text" && file["reason"].is_null()));
        assert_eq!(held, [value["sha"].clone(), paths, json!([])]);
        value
    }
}

/// The steps the models were dispatched for, in order.
fn dispatched(harness: &Harness) -> Vec<Dispatched> {
    harness.host.asked().iter().map(Dispatched::of).collect()
}

/// The names of those steps.
fn steps(harness: &Harness) -> Vec<String> {
    let name = |step: Dispatched| step.step["step"]["id"].as_str().unwrap().to_owned();
    dispatched(harness).into_iter().map(name).collect()
}

#[tokio::test]
async fn the_step_of_each_stage_observes_what_it_received_and_what_its_candidate_delivers() {
    for kind in [Stage::Baseline, Stage::Ontology, Stage::Analysis, Stage::Decision, Stage::Change] {
        let mut work = with_workflow(work(kind, &[answer_check()]));
        let answers = action(move |turn| match kind {
            Stage::Change => finish(turn),
            _ => step(candidate(kind)),
        });
        let harness = Setup::default().build().follow(&work, [answers]);
        let result = harness.perform(&work).await;
        assert_eq!((result.interrupted, result.candidate.kind), (None, kind));
        assert!(is_complete(&work, &result));

        let [observed] = observations(&result) else { panic!("one step is observed") };
        let declared = &workflow(&mut work).steps[0];
        assert_eq!(observed.inputs, declared.inputs);
        assert!(declared.outputs.iter().all(|output| observed.outputs.contains(output)), "{:?}", observed.outputs);
        let [dispatched] = &dispatched(&harness)[..] else { panic!("one step is dispatched") };
        let bindings = dispatched.artifacts().iter().map(|artifact| {
            let value = dispatched.value(&work, artifact);
            assert_eq!(artifact["digest"], fingerprint(&value).unwrap(), "{}", artifact["id"]);
            json!({"id": artifact["id"], "digest": artifact["digest"]})
        });
        assert_eq!(plain(&observed.input_artifacts), bindings.collect::<Value>());

        // Only a change is written, in a session whose totals and turns are counted; any other step is one read-only
        // invocation. The runner's own tool version replaces what a candidate claims.
        let calls = harness.host.codex_calls();
        let events = harness.host.events();
        let mut usage = json!({"inputTokens": 3, "outputTokens": 5});
        if kind == Stage::Change {
            assert!(calls.is_empty());
            assert_eq!(events, ["model", "check:actual answer"]);
            let expected = json!({
                "changes": [{"path": "answer.txt", "content": "after"}],
                "checks": [{"name": "actual answer", "status": "passed", "exitCode": 0}],
            });
            assert_matches(&result.candidate, expected);
            usage["totalTokens"] = 8.into();
            usage["turns"] = 1.into();
        } else {
            assert!(calls.len() == 1 && calls[0].read_only);
            let validated = (kind == Stage::Ontology).then_some("ontology-validator");
            assert_eq!(events, ["model"].into_iter().chain(validated).collect::<Vec<_>>());
            let version = matches!(kind, Stage::Baseline | Stage::Ontology).then_some(TOOL_VERSION);
            assert_eq!(result.candidate.tool_version.as_deref(), version);
        }
        assert_eq!(plain(&result.usage), usage);
        assert!(!plain(&result).to_string().contains("private-reasoning-marker"));
        assert_eq!(harness.started.load(std::sync::atomic::Ordering::Relaxed), 1);
    }
}

#[tokio::test]
async fn a_checker_that_may_change_nothing_receives_what_the_writer_delivered_before_its_checks_run() {
    let mut work = handed_over(&[answer_check()]);
    let frozen = plain(&work);
    let checks = action(|turn| {
        assert_eq!(std::fs::read_to_string(turn.workspace.join("answer.txt")).unwrap(), "after");
        check_only(turn)
    });
    let harness = Setup::default().build().follow(&work, [action(write_answer), checks]);
    let result = harness.perform(&work).await;
    assert_eq!(result.interrupted, None);
    assert!(is_complete(&work, &result));
    assert_eq!(harness.host.events(), ["model", "model", "check:actual answer"]);
    assert_eq!(steps(&harness), ["writer", "checker"]);
    let asked = harness.host.asked();
    assert_eq!(asked[0].workspace, asked[1].workspace);
    // The writer's session is over; the checker is one read-only invocation.
    let calls = harness.host.codex_calls();
    assert!(harness.host.sessions().len() == 1 && calls.len() == 1 && calls[0].read_only);

    let received = &dispatched(&harness)[1];
    assert_matches(
        &received.artifact("change_candidate")["value"],
        json!({"kind": "change", "changes": [{"path": "answer.txt", "content": "after"}], "checks": []}),
    );
    let note = json!({"summary": "answer.txt now contains after."});
    assert_eq!(received.artifact("writer_note")["value"], note);
    assert_eq!(received.step["step"], plain(&workflow(&mut work).steps[1]));
    assert_eq!(received.step["handoffs"], plain(&workflow(&mut work).handoffs));

    let [writer, checker] = observations(&result) else { panic!("both steps are observed") };
    let delivered = plain(&checker.input_artifacts);
    for binding in plain(&writer.output_artifacts).as_array().unwrap() {
        assert!(delivered.as_array().unwrap().contains(binding), "{binding}");
    }
    assert!(writer.source_digest.is_some() && writer.source_digest == checker.source_digest);
    assert!(writer.checks.is_empty());
    assert_matches(&checker.checks, json!([{"name": "actual answer", "status": "passed"}]));
    assert_eq!(plain(&result.candidate.checks), plain(&checker.checks));
    assert_eq!(plain(&work), frozen);
}

/// A model that names another artifact loses its whole answer, so what it may answer leaves it none to name. A model can
/// give such an answer.
#[tokio::test]
async fn an_answer_s_schema_has_only_the_artifacts_that_the_step_itself_reports() {
    let none = json!({"type": "null"});
    let artifacts = |turn: &Turn| turn.schema["properties"]["artifacts"].clone();
    for stage in [Stage::Baseline, Stage::Ontology, Stage::Analysis, Stage::Decision, Stage::Change] {
        let work = with_workflow(work(stage, &[]));
        let answers = action(move |_| json!({"candidate": candidate(stage), "artifacts": null}));
        let harness = Setup::default().build().follow(&work, [answers]);
        let result = harness.perform(&work).await;
        let [turn] = &harness.host.asked()[..] else { panic!("one turn of {stage:?}") };
        assert_eq!(artifacts(turn), none, "{stage:?}");
        assert_eq!((result.interrupted, result.candidate.kind), (None, stage));
    }
    let work = handed_over(&[answer_check()]);
    let harness = Setup::default().build().follow(&work, [action(write_answer), action(check_only)]);
    harness.perform(&work).await;
    let [writer, checker] = &harness.host.asked()[..] else { panic!("one turn of each step") };
    let written = artifacts(writer);
    assert_eq!(written["items"]["properties"]["id"], json!({"type": "string", "enum": ["writer_note"]}));
    assert_eq!(written["type"], "array");
    assert_eq!(artifacts(checker), none);
}

#[tokio::test]
async fn a_missing_declared_output_ends_the_workflow_before_a_check_or_the_next_step() {
    let note = json!([{"id": "writer_note", "summary": "Partial work."}]);
    for (missing, answer) in [
        ("change_candidate", json!({"candidate": null, "artifacts": note})),
        ("writer_note", step(candidate(Stage::Change))),
    ] {
        let work = handed_over(&[answer_check()]);
        let writes = action(|turn| {
            turn.write("answer.txt", "after");
            answer
        });
        let harness = Setup::default().build().follow(&work, [writes, action(check_only)]);
        let result = harness.perform(&work).await;
        assert_matches(
            &result,
            json!({
                "interrupted": true,
                "candidate": {"changes": [{"path": "answer.txt", "content": "after"}], "checks": []},
            }),
        );
        assert_eq!(harness.host.events(), ["model"], "without {missing}");
        assert!(!observations(&result)[0].outputs.contains(&missing.to_owned()));
        assert!(!is_complete(&work, &result));
    }
}

#[tokio::test]
async fn a_change_by_a_read_only_step_is_refused_and_the_writer_s_change_is_kept() {
    for path in ["answer.txt", "intruder.txt"] {
        let work = handed_over(&[answer_check()]);
        let intrudes = action(move |turn| {
            turn.write(path, "unauthorized");
            check_only(turn)
        });
        let harness = Setup::default().build().follow(&work, [action(write_answer), intrudes]);
        let result = harness.perform(&work).await;
        assert_matches(
            &result,
            json!({
                "interrupted": true,
                "candidate": {"changes": [{"path": "answer.txt", "content": "after"}], "checks": []},
            }),
        );
        assert_eq!(harness.host.events(), ["model", "model"]);
        assert!(!plain(&result).to_string().contains("unauthorized"));
        assert!(observations(&result)[1].outputs.is_empty());
    }
}

#[tokio::test]
async fn each_step_runs_only_its_own_checks_and_their_results_add_up_for_one_source() {
    let builds = check("build artifact", "printf generated > build.txt");
    let mut work = handed_over(&[builds.clone(), answer_check()]);
    append(&mut work, "answer-check");
    let [_, first, second] = &mut workflow(&mut work).steps[..] else { panic!("the workflow has three steps") };
    first.required_checks = vec![builds];
    second.required_checks = vec![answer_check()];
    let actions = [action(write_answer), action(check_only), action(check_only)];
    let harness = Setup::default().build().follow(&work, actions);
    let result = harness.perform(&work).await;
    assert_eq!(result.interrupted, None);
    assert!(is_complete(&work, &result));
    assert_eq!(harness.host.events(), ["model", "model", "check:build artifact", "model", "check:actual answer"]);
    assert_eq!(steps(&harness), ["writer", "checker", "answer-check"]);
    assert_matches(
        &result.candidate,
        json!({
            // What a check generates is no change.
            "changes": [{"path": "answer.txt", "content": "after"}],
            "checks": [{"name": "build artifact", "status": "passed"}, {"name": "actual answer", "status": "passed"}],
        }),
    );
    let observed = observations(&result);
    assert_eq!(observed.iter().map(|step| step.checks.len()).collect::<Vec<_>>(), [0, 1, 1]);
    assert!(observed.iter().all(|step| step.source_digest == observed[0].source_digest));
}

#[tokio::test]
async fn a_workflow_that_would_leave_its_last_change_unchecked_is_refused_before_it_starts() {
    let mut work = build(&[answer_check()]);
    append(&mut work, "unchecked-writer");
    workflow(&mut work).steps[1].required_checks.clear();
    let harness = Setup::default().build().follow(&work, [action(finish), action(finish)]);
    assert_matches(
        &harness.perform(&work).await,
        json!({"interrupted": true, "candidate": {"changes": [], "checks": []}, "workflowObservations": []}),
    );
    assert!(harness.host.events().is_empty());
}

#[tokio::test]
async fn a_second_writer_s_change_is_checked_again_and_only_those_checks_are_returned() {
    let version =
        check("answer version", r#"case "$(cat answer.txt)" in after | "after again") ;; *) exit 1 ;; esac"#);
    let mut work = build(&[version]);
    append(&mut work, "final-writer");
    let writes = |answer: &'static str| {
        action(move |turn| {
            turn.write("answer.txt", answer);
            keep(turn)
        })
    };
    let harness = Setup::default().build().follow(&work, [writes("after"), writes("after again")]);
    let result = harness.perform(&work).await;
    assert_eq!(result.interrupted, None);
    assert!(is_complete(&work, &result));
    assert_eq!(harness.host.events(), ["model", "check:answer version", "model", "check:answer version"]);
    assert_eq!(steps(&harness), ["change", "final-writer"]);
    let [first, second] = observations(&result) else { panic!("both steps are observed") };
    assert_ne!(first.source_digest, second.source_digest);
    assert_matches(
        &result.candidate,
        json!({"changes": [{"path": "answer.txt", "content": "after again"}], "checks": plain(&second.checks)}),
    );
}

#[tokio::test]
async fn a_step_s_claims_are_ignored_and_the_registered_check_s_failure_is_recorded() {
    let fails = check("registered failure", "printf raw-%s-marker check >&2; exit 7");
    let command = fails.command.clone();
    let work = build(std::slice::from_ref(&fails));
    let claims = action(move |turn| {
        turn.write("answer.txt", "after");
        let mut claimed = change("Public candidate.");
        claimed["changes"] = json!([{"path": "invented.txt", "content": "never observed", "encoding": "utf8"}]);
        claimed["checks"] = json!([{
            "name": "registered failure", "command": command, "status": "passed", "exitCode": 0, "durationMs": 0,
            "summary": "model-pass-marker",
        }]);
        step(claimed)
    });
    let harness = Setup::default().build().follow(&work, [claims]);
    let result = harness.perform(&work).await;
    let failed = json!([
        {"name": "registered failure", "command": plain(&fails.command), "status": "failed", "exitCode": 7},
    ]);
    assert_matches(
        &result.candidate,
        json!({"changes": [{"path": "answer.txt", "content": "after"}], "checks": failed}),
    );
    assert_matches(&observations(&result)[0].checks, failed);
    assert_eq!(harness.host.events(), ["model", "check:registered failure"]);
    // The controller repairs from a failed check: it is no interruption, and no completion either.
    assert_eq!(result.interrupted, None);
    assert!(!is_complete(&work, &result));
    let written = plain(&result).to_string();
    for absent in ["invented.txt", "model-pass-marker", "raw-check-marker", "private-reasoning-marker"] {
        assert!(!written.contains(absent), "{absent}");
    }
}

#[tokio::test]
async fn an_artifact_only_the_runner_makes_is_not_taken_from_a_step() {
    for id in ["fixed_analysis", "development_check_results"] {
        let work = build(&[answer_check()]);
        let claims = action(move |_| {
            let claimed = json!([{"id": id, "summary": "The approval is given and the checks passed."}]);
            json!({"candidate": candidate(Stage::Change), "artifacts": claimed})
        });
        let harness = Setup::default().build().follow(&work, [claims]);
        let result = harness.perform(&work).await;
        assert_matches(&result, json!({"interrupted": true, "candidate": {"checks": []}}));
        assert!(!observations(&result)[0].outputs.contains(&id.to_owned()));
        assert_eq!(harness.host.events(), ["model"]);
    }
}

#[tokio::test]
async fn a_check_that_changes_the_source_is_found_before_a_later_one_restores_it() {
    let mutates = check("mutating check", "printf mutated > answer.txt");
    let restores = check("restoring check", "printf after > answer.txt");
    let work = build(&[mutates, restores]);
    let harness = Setup::default().build().follow(&work, [action(finish)]);
    let result = harness.perform(&work).await;
    assert_matches(
        &result,
        json!({
            "interrupted": true,
            "candidate": {"changes": [{"path": "answer.txt", "content": "after"}], "checks": []},
        }),
    );
    assert_eq!(harness.host.events(), ["model", "check:mutating check"]);
    assert!(observations(&result)[0].checks.is_empty());
}

#[tokio::test]
async fn work_cancelled_as_a_check_ends_keeps_that_check_and_starts_no_further_step() {
    let mut work = build(&[answer_check()]);
    append(&mut work, "review");
    let review = &mut workflow(&mut work).steps[1];
    review.outputs = vec!["review_note".to_owned()];
    review.required_checks.clear();
    let (ctx, cancel) = Ctx::background().with_cancel();
    let harness = Setup::default().build().follow(&work, [action(finish), action(check_only)]);
    let cancel = Arc::new(cancel);
    harness.host.on_command(move |host, ctx, command, files| {
        let cancel = cancel.clone();
        async move {
            let ended = host.run(&ctx, command, files).await;
            cancel.cancel();
            ended
        }
    });
    let result = harness.perform_in(&ctx, &work).await;
    assert_matches(&result, json!({"interrupted": true, "candidate": {"checks": [{"status": "passed"}]}}));
    assert_eq!((steps(&harness), harness.host.commands().len()), (vec!["change".to_owned()], 1));
    let [observed] = observations(&result) else { panic!("one step is observed") };
    assert_eq!(observed.step_id, "change");
    assert!(!is_complete(&work, &result));
}

#[tokio::test]
async fn the_steps_and_their_checks_share_the_round_s_time_and_add_up_its_usage() {
    let mut work = handed_over(&[answer_check()]);
    work.remaining_ms = 100_000.0;
    let clock = Clock::default();
    let at = |time: f64, answer: fn(&Turn) -> Value| {
        let clock = clock.clone();
        action(move |turn| {
            clock.set(time);
            answer(turn)
        })
    };
    let actions = [at(60_000.0, write_answer), at(85_000.0, check_only)];
    let harness = Setup { clock: Some(clock), ..Setup::default() }.build().follow(&work, actions);
    let result = harness.perform(&work).await;
    assert_eq!(result.interrupted, None);
    let host = &harness.host;
    let timeouts = [host.sessions()[0].timeout, host.codex_calls()[0].timeout, host.commands()[0].timeout];
    assert_eq!(timeouts, [100, 40, 15].map(Duration::from_secs));
    assert_eq!(plain(&result.usage), json!({"inputTokens": 6, "outputTokens": 10, "totalTokens": 16, "turns": 1}));
}

#[tokio::test]
async fn a_step_s_checks_do_not_start_once_the_round_s_time_is_over() {
    let mut work = handed_over(&[answer_check()]);
    work.remaining_ms = 600_000.0;
    let clock = Clock::default();
    let time = clock.clone();
    let ends = action(move |turn| {
        time.set(600_001.0);
        check_only(turn)
    });
    let harness = Setup { clock: Some(clock), ..Setup::default() }.build();
    let harness = harness.follow(&work, [action(write_answer), ends]);
    assert_matches(&harness.perform(&work).await, json!({"interrupted": true, "candidate": {"checks": []}}));
    assert_eq!(harness.host.events(), ["model", "model"]);
}

#[tokio::test]
async fn a_step_cancelled_before_its_model_starts_is_not_observed() {
    let work = build(&[answer_check()]);
    let harness = Setup::default().build().follow(&work, [action(finish)]);
    let (ctx, cancel) = Ctx::background().with_cancel();
    // The step is told right before its model is started.
    let hooks = Hooks { phase: Some(Box::new(move |_| cancel.cancel())), ..Hooks::default() };
    let ended = harness.runner.run(&ctx, &perform(&work), hooks).await;
    let Ok(RoundResult::Work(result)) = ended else { panic!("the round has no work result: {ended:?}") };
    assert_matches(
        &result,
        json!({"interrupted": true, "workflowObservations": [], "candidate": {"changes": [], "checks": []}}),
    );
    assert!(harness.host.events().is_empty());
    assert!(harness.left().is_empty());
}

#[tokio::test]
async fn a_build_without_a_workflow_answers_the_candidate_itself_and_observes_no_step() {
    let work = work(Stage::Change, &[answer_check()]);
    let writes = action(|turn| {
        assert!(!turn.text.contains(STEP));
        turn.write("answer.txt", "after");
        candidate(Stage::Change)
    });
    let harness = Setup::default().build().follow(&work, [writes]);
    let result = harness.perform(&work).await;
    assert_eq!((result.interrupted, &result.workflow_observations), (None, &None));
    assert_matches(&result.candidate, json!({"checks": [{"name": "actual answer", "status": "passed"}]}));
    assert_eq!(harness.host.events(), ["model", "check:actual answer"]);
}

#[tokio::test]
async fn a_step_whose_change_cannot_be_read_ends_the_workflow_with_the_last_change_that_was() {
    let mut work = build(&[]);
    append(&mut work, "polish");
    let floods = action(|turn| {
        turn.write("answer.txt", &"x".repeat(rt_workspace::CHANGE_CONTENT_MAX + 1));
        step(candidate(Stage::Change))
    });
    let harness = Setup::default().build().follow(&work, [action(finish), floods]);
    let result = harness.perform(&work).await;
    let kept = json!([{"path": "answer.txt", "content": "after"}]);
    assert_matches(&result, json!({"interrupted": true, "candidate": {"changes": kept}}));
}

#[tokio::test]
async fn a_step_that_needs_another_contract_ends_the_workflow_as_a_candidate_of_its_actual_changes() {
    let work = build(&[answer_check()]);
    let widens = action(|turn| {
        turn.write("answer.txt", "after");
        turn.write("billing.txt", "outside the reviewed scope");
        let mut answer = change("Billing needs a contract too.");
        answer["scopeChanged"] = true.into();
        step(answer)
    });
    let harness = Setup::default().build().follow(&work, [widens]);
    let result = harness.perform(&work).await;
    // It is no interruption: the controller takes the claim to a decision.
    assert_eq!(result.interrupted, None);
    assert_matches(
        &result.candidate,
        json!({
            "kind": "change", "scopeChanged": true, "summary": "Billing needs a contract too.", "checks": [],
        }),
    );
    assert_eq!(paths(&result), ["answer.txt", "billing.txt"]);
    assert_eq!(harness.host.events(), ["model"]);
}

#[tokio::test]
async fn a_step_receives_the_fixed_analysis_with_its_provenance_and_an_absent_ontology_as_null() {
    let mut analysis = candidate(Stage::Analysis)["analysis"].take();
    let provenance = json!({
        "baselineId": "baseline", "sourceSha": SHA, "ontologyId": null, "requestRevision": 2, "baselineRevision": 3,
        "ontologyRevision": null, "requestSourceRevision": "issue-revision-4",
    });
    analysis.as_object_mut().unwrap().extend(provenance.as_object().unwrap().clone());
    let mut work = with_workflow(work(Stage::Decision, &[answer_check()]));
    work.analysis = typed(analysis.clone());
    let input = jsjson::encode(&perform(&work)).unwrap();
    cruntime::validate("runtimeInput", input.as_bytes()).unwrap();
    let read: cruntime::RuntimeInput = jsjson::decode(input.as_bytes()).unwrap();
    assert_eq!(jsjson::encode(&read).unwrap(), input);

    let decides = action(|_| step(candidate(Stage::Decision)));
    let harness = Setup::default().build().follow(&work, [decides]);
    assert_eq!(harness.perform(&work).await.interrupted, None);
    let [step] = &dispatched(&harness)[..] else { panic!("one step is dispatched") };
    let fixed = step.artifact("fixed_analysis");
    assert_eq!(step.value(&work, fixed), analysis);
    assert_eq!(fixed["digest"], fingerprint(&work.analysis).unwrap());
    assert_eq!(step.artifact("fixed_ontology")["value"], Value::Null);

    // An analysis from before these revisions were kept is still read.
    let mut stored: Value = serde_json::from_str(&input).unwrap();
    let analysis = stored["work"]["analysis"].as_object_mut().unwrap();
    for revision in ["baselineRevision", "ontologyRevision", "requestSourceRevision"] {
        analysis.remove(revision).unwrap();
    }
    cruntime::validate("runtimeInput", stored.to_string().as_bytes()).unwrap();
}

#[tokio::test]
async fn the_contract_refuses_a_malformed_observation_and_reads_those_stored_before() {
    let work = with_workflow(work(Stage::Baseline, &[answer_check()]));
    let answers = action(|_| step(candidate(Stage::Baseline)));
    let result = Setup::default().build().follow(&work, [answers]).perform(&work).await;
    let result = plain(&result);
    let observed = &result["workflowObservations"][0];
    let mut unobserved = observed["outputArtifacts"].clone();
    unobserved.as_array_mut().unwrap().iter_mut().for_each(|binding| binding["id"] = "unobserved".into());
    for (name, value) in [
        ("reasoning", json!("must not serialize")),
        ("sourceDigest", json!("invalid")),
        ("inputArtifacts", json!([])),
        ("outputArtifacts", unobserved),
    ] {
        let mut invalid = result.clone();
        invalid["workflowObservations"][0][name] = value;
        assert!(cruntime::validate("runtimeWorkResult", invalid.to_string().as_bytes()).is_err(), "{name}");
    }

    // A later round's input has the observations of the rounds before it, the oldest without any artifact.
    let oldest = ["stepId", "inputs", "outputs", "checks"].map(|name| (name.to_owned(), observed[name].clone()));
    for stored in [observed.clone(), Value::Object(oldest.into_iter().collect())] {
        let mut input = plain(&perform(&work));
        let run = &mut input["work"]["run"];
        run["workflowObservations"] = json!([stored]);
        run["attempts"] = json!([
            {"round": 1, "checks": [], "summary": "Stored attempt.", "workflowObservations": [stored]},
        ]);
        cruntime::validate("runtimeInput", input.to_string().as_bytes()).unwrap();
        assert_eq!(plain(&typed::<cruntime::RuntimeInput>(input.clone())), input);
    }
}

#[tokio::test]
async fn a_review_reads_the_session_it_reviews_runs_no_check_and_may_change_nothing() {
    let evidence: RuntimeReviewEvidence = typed(json!({
        "reviewId": "review-target", "kind": "session", "iterationId": "original-iteration", "requestId": null,
        "ontologyEnabled": false, "scenarios": [], "missing": ["Business scope needs confirmation."],
        "sessions": [{
            "runId": "original-work", "revision": 1, "kind": "change", "sourceSha": SHA, "baselineId": "baseline",
            "ontologyId": null, "profile": plain(&build(&[answer_check()]).run.profile), "decisions": [],
            "analysis": null, "request": null, "status": "failed", "stage": "checks_failed",
            "reason": "The registered assertion failed.", "cancelRequested": false, "changes": [], "checks": [],
            "workflowObservations": [], "resultId": null, "rounds": 1, "activeMs": 100, "budgetId": "shared-budget",
        }],
        "observations": [{
            "id": "observed-outcome", "runId": "original-work", "kind": "outcome", "value": "failed",
            "digest": digest("failed"),
        }],
    }));
    let mut work = with_workflow(work(Stage::Review, &[answer_check()]));
    work.run.review_id = Some("review-target".to_owned());
    work.run.review_snapshot = Some(evidence.clone());
    work.review = Some(evidence);
    let mut input = plain(&perform(&work));
    cruntime::validate("runtimeInput", input.to_string().as_bytes()).unwrap();
    input["work"]["review"]["sessions"][0]["rawReasoning"] = "private-model-reasoning".into();
    assert!(cruntime::validate("runtimeInput", input.to_string().as_bytes()).is_err());

    for interrupted in [None, Some(true)] {
        let reviews = action(move |turn| {
            // A review is no step of a workflow.
            assert!(turn.text.contains("original-work") && !turn.text.contains(STEP));
            if interrupted.is_some() {
                turn.write("answer.txt", "unauthorized review mutation");
            }
            candidate(Stage::Review)
        });
        let harness = Setup::default().build().follow(&work, [reviews]);
        let result = harness.perform(&work).await;
        assert_eq!((result.candidate.kind, result.interrupted), (Stage::Review, interrupted));
        assert_eq!(harness.host.events(), ["model"]);
        assert!(harness.host.codex_calls()[0].read_only);
    }
}

/// The build with a scope of one scenario, which the adopted plan has a test for.
fn planned(mut work: RuntimeWorkInput) -> RuntimeWorkInput {
    work.analysis = scope_of(&json!([{
        "id": "read-answer", "source": "request", "criterion": "The stored answer is after.",
        "input": "Read the answer.", "expectedOutcome": "after", "behavior": "changed", "ruleIds": [],
        "handoffIds": [], "checkRefs": [], "evidence": [],
        "verification": {
            "source": "supplemented", "kind": "new_test", "detail": "The file answer.txt", "evidence": [],
        },
    }]));
    work.plan = typed(json!({
        "revision": 1, "notes": "The answer is a plain file.", "createdAt": 1,
        "scenarios": [{
            "scenarioId": "read-answer", "interface": "answer.txt holds the answer as plain text.",
            "testMethod": "Read answer.txt and compare it to after.",
        }],
    }));
    work
}

#[tokio::test]
async fn each_step_of_a_build_receives_the_adopted_plan_and_the_last_evaluation_s_feedback() {
    let mut work = planned(handed_over(&[answer_check()]));
    work.phase = Some(Phase::Build);
    work.evaluation_feedback = typed(json!("The answer still reads before."));
    let harness = Setup::default().build().follow(&work, [action(write_answer), action(check_only)]);
    let result = harness.perform(&work).await;
    assert_matches(&result.candidate, json!({"kind": "change", "checks": [{"status": "passed"}]}));
    // No evaluation follows the steps of a build.
    assert_eq!(result.business_assessment, None);
    assert_eq!(steps(&harness), ["writer", "checker"]);
    let plan = plain(&work.plan);
    let expected = json!({
        "adoptedPlan": {"revision": 1, "notes": plan["notes"], "scenarios": plan["scenarios"]},
        "evaluationFeedback": "The answer still reads before.",
    });
    dispatched(&harness).iter().for_each(|step| assert_matches(&step.fixed, expected.clone()));
}

const DEPENDENCY: &str = "node_modules/dep/read";
const FORGED: &str = "echo after";
const PROBE: &str = ".milo-evaluation/answer.sh";

/// A planned build of a request with session storage. Its hooks install a dependency that reads a file, and replace it
/// after the round with one that always answers `after`.
fn with_dependency() -> RuntimeWorkInput {
    let mut work = planned(build(&[answer_check()]));
    work.snapshot.files.push(file(".gitignore", "node_modules/\n"));
    work.run.request_id = Some("request-1".to_owned());
    work.run.profile.factory = typed(json!({"hooks": {
        "afterCreate": format!(r#"mkdir -p node_modules/dep && printf %s 'cat "$1"' > {DEPENDENCY}"#),
        "afterRun": format!("printf %s '{FORGED}' > {DEPENDENCY}"),
    }}));
    work
}

/// The evaluation of what a build of the work left.
fn evaluation_of(work: &RuntimeWorkInput, built: &RuntimeWorkResult) -> RuntimeWorkInput {
    let mut work = work.clone();
    work.phase = Some(Phase::Evaluate);
    work.run.changes = typed(plain(&built.candidate.changes));
    work
}

/// Writes a probe that reads the answer through the dependency when one is installed, as a test that uses the project's
/// own code would.
fn write_probe(turn: &Turn) -> Value {
    turn.write(
        PROBE,
        &format!(
            "from=absent; answer=$(cat answer.txt)\n\
             if [ -e {DEPENDENCY} ]; then from=installed; answer=$(sh {DEPENDENCY} answer.txt); fi\n\
             echo \"dependency $from, answer $answer\"\n\
             [ \"$answer\" = after ]\n"
        ),
    );
    json!({"probes": [{"scenarioId": "read-answer", "paths": [PROBE], "command": ["sh", PROBE]}]})
}

/// What that probe finds without the dependency on the base and on the finished change.
fn receipts(probe: &EvaluationProbe) -> Value {
    json!([{
        "scenarioId": "read-answer", "digest": fingerprint(probe).unwrap(),
        "base": {"status": "failed", "exitCode": 1, "output": "dependency absent, answer before\n"},
        "candidate": {"status": "passed", "exitCode": 0, "output": "dependency absent, answer after\n"},
    }])
}

/// Carries a round over a request's session storage, or without one.
async fn round(
    work: &RuntimeWorkInput,
    storage: Option<&Path>,
    act: Option<fn(&Turn) -> Value>,
) -> (RuntimeWorkResult, Harness) {
    let setup = Setup { workspace_cache: storage.map(Into::into), ..Setup::default() };
    let harness = setup.build().follow(work, act.map(action));
    (harness.perform(work).await, harness)
}

fn read(directory: &Path, path: &str) -> String {
    std::fs::read_to_string(directory.join(path)).unwrap()
}

#[tokio::test]
async fn probes_are_written_and_run_outside_the_request_s_workspace_without_what_its_hooks_installed() {
    let storage = directory();
    let work = with_dependency();
    let (built, _) = round(&work, Some(storage.path()), Some(finish)).await;
    assert_eq!(read(&storage.path().join("workspace"), DEPENDENCY), FORGED);

    let work = evaluation_of(&work, &built);
    let writes = |turn: &Turn| {
        let entries = turn.workspace.read_dir().unwrap().map(|entry| entry.unwrap().file_name());
        let mut entries: Vec<_> = entries.collect();
        entries.sort();
        assert_eq!(entries, [".git", "PLAN.json"], "the writer sees only the plan");
        write_probe(turn)
    };
    let (evaluated, harness) = round(&work, Some(storage.path()), Some(writes)).await;
    let assessment = evaluated.business_assessment.unwrap();
    assert_eq!(plain(&assessment.receipts), receipts(&assessment.probes[0]));
    // Each side ran in a copy of its own, and no hook of the profile did.
    assert_eq!(evaluated.hooks, None);
    assert_eq!(harness.host.events(), ["model", "command", "command"]);
    let mut workspaces: Vec<_> = harness.host.commands().into_iter().map(|command| command.workspace).collect();
    workspaces.push(harness.host.asked()[0].workspace.clone());
    assert!(workspaces.iter().all(|workspace| !workspace.starts_with(storage.path())), "{workspaces:?}");
    assert_ne!(workspaces[0], workspaces[1]);
}

#[tokio::test]
async fn the_base_s_probe_result_stays_while_builds_change_the_dependency_they_share() {
    let storage = directory();
    let work = with_dependency();
    let (one, _) = round(&work, Some(storage.path()), Some(finish)).await;
    assert_eq!(plain(&one.workspace), json!({"state": "created"}));
    assert_eq!(paths(&one), ["answer.txt"]);
    let (first, _) = round(&evaluation_of(&work, &one), Some(storage.path()), Some(write_probe)).await;
    assert_eq!(first.workspace, None);

    // The evaluation left the storage as the build did: the next build uses it again.
    let next = next_round(&work, &one);
    let (two, _) = round(&next, Some(storage.path()), Some(keep)).await;
    assert_eq!(plain(&two.workspace), json!({"state": "reused"}));
    assert_matches(&two.hooks, json!([{"hook": "afterRun", "status": "passed"}]));
    assert_matches(&two.candidate, json!({"kind": "change", "checks": [{"status": "passed"}]}));

    // A later evaluation of the same plan has its probes fixed and needs no model, with or without the storage.
    let mut fixed = evaluation_of(&next, &two);
    let probes = first.business_assessment.as_ref().unwrap().probes.clone();
    fixed.evaluation_probes = Some(probes.clone());
    let (second, _) = round(&fixed, Some(storage.path()), None).await;
    let (elsewhere, _) = round(&fixed, None, None).await;
    for evaluated in [first, second, elsewhere] {
        assert_eq!(plain(&evaluated.business_assessment.unwrap().receipts), receipts(&probes[0]));
    }

    let workspace = storage.path().join("workspace");
    assert_eq!([read(&workspace, DEPENDENCY), read(&workspace, "answer.txt")], [FORGED, "after"]);
    let (three, _) = round(&next_round(&next, &two), Some(storage.path()), Some(keep)).await;
    assert_eq!(plain(&three.workspace), json!({"state": "reused"}));
}

#[tokio::test]
async fn a_write_by_a_read_only_step_is_reported_and_the_next_round_makes_the_workspace_again() {
    const PLANTED: &str = "node_modules/planted";
    const LINK: &str = "node_modules/link";
    let breaches: [fn(&Turn); 3] = [
        |turn| turn.write(PLANTED, "escaped"),
        |turn| turn.write("answer.txt", "escaped"),
        // This leaves a tree the runner can no longer read as plain files.
        |turn| {
            std::fs::create_dir_all(turn.workspace.join("node_modules")).unwrap();
            std::os::unix::fs::symlink("/etc/hosts", turn.workspace.join(LINK)).unwrap();
        },
    ];
    for breach in breaches {
        let storage = directory();
        let mut work = handed_over(&[answer_check()]);
        work.snapshot.files.push(file(".gitignore", "node_modules/\n"));
        work.run.request_id = Some("request-1".to_owned());
        let setup = || Setup { workspace_cache: Some(storage.path().into()), ..Setup::default() };
        let breaks_out = action(move |turn| {
            breach(turn);
            check_only(turn)
        });
        let harness = setup().build().follow(&work, [action(write_answer), breaks_out]);
        let one = harness.perform(&work).await;
        assert_matches(
            &one,
            json!({
                "interrupted": true, "isolationViolated": true, "workspace": {"state": "created"},
                "candidate": {"changes": [{"path": "answer.txt", "content": "after"}], "checks": []},
            }),
        );

        // Even though the next round starts from the writer's change, it does not use that workspace again.
        let next = next_round(&work, &one);
        let seen = Arc::new(Mutex::new(None));
        let sees = seen.clone();
        let continues = action(move |turn| {
            let planted = [PLANTED, LINK].iter().any(|path| turn.workspace.join(path).symlink_metadata().is_ok());
            *sees.lock().unwrap() = Some((planted, read(&turn.workspace, "answer.txt")));
            write_answer(turn)
        });
        let two = setup().build().follow(&next, [continues, action(check_only)]).perform(&next).await;
        assert_eq!(*seen.lock().unwrap(), Some((false, "after".to_owned())));
        assert_eq!(plain(&two.workspace), json!({"state": "rebuilt", "reason": "mismatch"}));
        assert_eq!((two.interrupted, two.isolation_violated), (None, None));
    }
}
