//! The plan, build and evaluation phases of a change: what each one is given, what it leaves, and how it stalls.

use std::sync::{Arc, Mutex};

use cruntime::{
    BusinessAssessment, Nullable, RuntimeError, RuntimeWorkInput, RuntimeWorkInputPhase as Phase, RuntimeWorkResult,
};
use fingerprint::fingerprint;
use serde_json::{Value, json};

use crate::harness::app_server::Turn;
use crate::harness::host::CodexCall;
use crate::harness::json::{assert_matches, data, plain, typed};
use crate::harness::phases::{phase_work, planned, probes, scenarios, stalled, write_probes};
use crate::harness::work::{
    REQUEST_TITLE, SHA, answer_check, change, digest, work, write_answer, writer_and_checker,
};
use crate::harness::{Action, Harness, Setup, action, directory, files, perform};

const DECISION: &str = "DECISION-TITLE-MARKER";
/// The text of a file that only the evaluated change holds.
const CHANGED_ONLY: &str = "CHANGED-ONLY-MARKER";

/// A phase's work with a decision that must be kept from the evaluator.
fn phase(phase: Phase, balance: &str) -> RuntimeWorkInput {
    let mut work = phase_work(phase, balance);
    work.decisions = typed(json!([
        {"title": DECISION, "body": "DECISION-BODY-MARKER", "verification": ["VERIFICATION-MARKER"]},
    ]));
    work
}

/// The evaluation of the finished ledger, whose probes prove every scenario.
fn evaluation() -> RuntimeWorkInput {
    phase(Phase::Evaluate, "after")
}

/// The evaluation of a build that did not change the balance, with its probes fixed: a judge must choose.
fn unproven() -> RuntimeWorkInput {
    let mut work = phase(Phase::Evaluate, "before");
    work.evaluation_probes = Some(typed(probes()));
    work
}

/// A re-plan of the finished ledger after its evaluation asked for one.
fn replan() -> RuntimeWorkInput {
    let mut work = evaluation();
    work.phase = Some(Phase::Plan);
    work.run.checks.clear();
    work.evaluation_feedback = typed(json!("Test the balance through its command instead."));
    work
}

/// A plan as its model answers it.
fn plan(notes: &str) -> Value {
    json!({"scenarios": planned(), "notes": notes, "scenarioProblems": []})
}

/// What a judge answers whose build must be repaired.
fn rebuild() -> Value {
    json!({"next": "rebuild", "feedback": "The balance still reads before; store after."})
}

async fn carry(work: &RuntimeWorkInput, actions: impl IntoIterator<Item = Action>) -> (RuntimeWorkResult, Harness) {
    let harness = Setup::default().build().follow(work, actions);
    (harness.perform(work).await, harness)
}

/// What no input of the evaluator may hold: the request, the decisions, the repository's other files, what the build
/// changed, and any digest.
fn hidden(work: &RuntimeWorkInput) -> Vec<String> {
    let request = work.request.as_ref().unwrap();
    let texts = [
        REQUEST_TITLE,
        &request.body,
        DECISION,
        "DECISION-BODY-MARKER",
        "VERIFICATION-MARKER",
        "ledger/hidden.md",
        "REPOSITORY-ONLY-TEXT",
        "ledger/extra.md",
        CHANGED_ONLY,
        SHA,
    ];
    let digests = ["before", "notes", "REPOSITORY-ONLY-TEXT"].map(digest);
    let scope = &work.analysis.get().unwrap().work_scope;
    let evidence =
        [fingerprint(&work.run.changes), fingerprint(&work.run.checks), fingerprint(scope)].map(Result::unwrap);
    texts.map(str::to_owned).into_iter().chain(digests).chain(evidence).collect()
}

#[track_caller]
fn assert_hides(work: &RuntimeWorkInput, text: &str) {
    for hidden in hidden(work) {
        assert!(!text.contains(&hidden), "the evaluator is told {hidden:?}");
    }
}

/// The evaluator's plan: each scenario's approved wording with the plan's interface and test method, and no free text.
fn document() -> Value {
    let (approved, planned) = (scenarios(), planned());
    let pairs = approved.as_array().unwrap().iter().zip(planned.as_array().unwrap());
    let scenarios = pairs.map(|(approved, planned)| {
        json!({
            "scenarioId": approved["id"], "criterion": approved["criterion"], "input": approved["input"],
            "expectedOutcome": approved["expectedOutcome"], "behavior": approved["behavior"],
            "interface": planned["interface"], "testMethod": planned["testMethod"],
        })
    });
    json!({"scenarios": scenarios.collect::<Value>()})
}

/// Whether an invocation's quiet time reaches the conductor, which alone judges a stall.
fn is_watched(harness: &Harness, call: &CodexCall) -> bool {
    let wait = call.watch.as_ref().expect("the invocation is watched").begin(|_, _| {});
    let seen = harness.watch.quiet().is_some();
    wait.end();
    seen
}

/// The one invocation of a phase.
fn only_call(harness: &Harness) -> CodexCall {
    let mut calls = harness.host.codex_calls();
    assert_eq!(calls.len(), 1);
    calls.remove(0)
}

const PROBES: [&str; 4] = ["command"; 4];

/// The events of an evaluation: its probes after its writer, if any, and before its judge, if any.
fn evaluated(writer: bool, judge: bool) -> Vec<&'static str> {
    let model = |runs: bool| runs.then_some("model");
    model(writer).into_iter().chain(PROBES).chain(model(judge)).collect()
}

fn assert_no_verdict(assessment: &BusinessAssessment) {
    assert_eq!(assessment.verdict, None);
    assert_eq!((plain(&assessment.probes), assessment.receipts.len()), (probes(), 2));
}

#[test]
fn a_phase_its_plan_and_the_last_feedback_are_carried_and_a_plan_is_a_result() {
    let mut work = phase(Phase::Build, "before");
    work.decisions.clear();
    // The contract asks more of an analysis than its frozen scope.
    work.analysis = Nullable::Null;
    work.evaluation_feedback = typed(json!("Store after, not before."));
    let input = plain(&perform(&work));
    let validate = |input: &Value| cruntime::validate("runtimeInput", input.to_string().as_bytes());
    validate(&input).unwrap();
    assert_eq!(typed::<cruntime::RuntimeInput>(input.clone()), perform(&work));
    for (field, value) in [("phase", "review".to_owned()), ("evaluationFeedback", "x".repeat(8_001))] {
        let mut input = input.clone();
        input["work"][field] = value.into();
        assert!(validate(&input).is_err(), "{field}");
    }

    let result = json!({
        "candidate": change("Planned."), "plan": plan(""), "model": "fixture-model", "toolVersion": "codex",
        "usage": null, "stalled": true, "stalledProcess": "planning",
    });
    cruntime::validate("runtimeWorkResult", result.to_string().as_bytes()).unwrap();
    assert_eq!(plain(&typed::<RuntimeWorkResult>(result.clone())), result);
}

#[tokio::test]
async fn a_plan_is_one_read_only_invocation_in_a_fresh_copy_without_hooks_or_the_request_s_workspace() {
    let storage = directory();
    let work = phase(Phase::Plan, "before");
    let plans = action(|turn| {
        assert_eq!(files(&turn.workspace), ["ledger/balance.txt", "ledger/hidden.md", "ledger/notes.md"]);
        let mut answer = plan("No dependency is needed.");
        for scenario in answer["scenarios"].as_array_mut().unwrap() {
            scenario["testMethod"] = format!(" {} ", scenario["testMethod"].as_str().unwrap()).into();
        }
        answer
    });
    let setup = Setup { workspace_cache: Some(storage.path().into()), ..Setup::default() };
    let harness = setup.build().follow(&work, [plans]);
    let result = harness.perform(&work).await;

    let call = only_call(&harness);
    assert!(call.read_only && is_watched(&harness, &call) && !call.workspace.starts_with(storage.path()));
    assert_eq!(call.schema, plain(&cruntime::answer_schema("planOutput").unwrap()));
    // The planner learns where each scenario comes from and how it is judged before a merge, and which language tools a
    // test may use: this profile declares none.
    let mut given = scenarios();
    for scenario in given.as_array_mut().unwrap() {
        let scenario = scenario.as_object_mut().unwrap();
        for field in ["ruleIds", "handoffIds", "checkRefs", "evidence"] {
            scenario.remove(field).unwrap();
        }
    }
    let expected = json!({
        "request": plain(&work.request), "scenarios": given,
        "decisions": [{
            "title": DECISION, "body": "DECISION-BODY-MARKER", "verification": ["VERIFICATION-MARKER"],
            "requiredScenarios": [],
        }],
        "previousPlan": null, "evaluationFeedback": null, "planRejection": null, "repairEvidence": null,
        "languageTools": {},
    });
    assert_eq!(data(&call.input, "Plan input"), expected);

    assert_eq!(plain(&result.plan), plan("No dependency is needed."));
    let summary = result.candidate.summary.clone().expect("a plan is summed up");
    assert_eq!(plain(&result.candidate), change(&summary));
    assert_eq!(plain(&result.usage), json!({"inputTokens": 3, "outputTokens": 5}));
    assert_eq!((result.interrupted, result.isolation_violated), (None, None));
    assert_eq!((&result.business_assessment, &result.hooks, &result.workspace), (&None, &None, &None));
    assert_eq!(harness.host.events(), ["model"]);
    assert_eq!(storage.path().read_dir().unwrap().count(), 0);
}

#[tokio::test]
async fn a_re_plan_reads_the_accepted_change_the_plan_it_revises_and_the_feedback() {
    let work = replan();
    let plans = action(|turn| {
        assert!(files(&turn.workspace).contains(&"ledger/extra.md".to_owned()));
        plan("")
    });
    let (result, harness) = carry(&work, [plans]).await;
    assert_matches(
        &data(&only_call(&harness).input, "Plan input"),
        json!({
            "previousPlan": plain(&work.plan), "evaluationFeedback": "Test the balance through its command instead.",
        }),
    );
    assert_eq!(plain(&result.plan), plan(""));
    // The phase answers the change it planned from, and changes nothing.
    assert_matches(&result.candidate, json!({"kind": "change", "changes": plain(&work.run.changes)}));
}

#[tokio::test]
async fn the_scenarios_a_planner_says_cannot_run_as_approved_are_reported() {
    let mut answer = plan("");
    answer["scenarios"].as_array_mut().unwrap().remove(0);
    answer["scenarioProblems"] =
        json!([{"scenarioId": "balance-after", "reason": "The balance has no observable output."}]);
    let expected = answer.clone();
    let (result, _) = carry(&phase(Phase::Plan, "before"), [action(|_| answer)]).await;
    assert_eq!(plain(&result.plan), expected);
}

#[tokio::test]
async fn a_planner_that_changed_its_workspace_leaves_no_plan_but_a_violation() {
    let writes = action(|turn| {
        turn.write("ledger/balance.txt", "written by the planner");
        plan("")
    });
    let (result, _) = carry(&phase(Phase::Plan, "before"), [writes]).await;
    assert_matches(
        &result,
        json!({"interrupted": true, "isolationViolated": true, "candidate": {"kind": "change", "changes": []}}),
    );
    assert_eq!(result.plan, None);
}

#[tokio::test]
async fn an_answer_outside_the_plan_s_schema_ends_the_phase_without_a_plan() {
    let partial = action(|_| json!({"scenarios": planned()}));
    let (result, _) = carry(&phase(Phase::Plan, "before"), [partial]).await;
    assert_eq!((result.plan, result.interrupted, result.stalled, result.isolation_violated), Default::default());
}

#[tokio::test]
async fn a_build_receives_the_adopted_plan_and_feedback_but_no_probe_and_is_not_evaluated() {
    // Work without a phase, as a pull request round sends it, builds too.
    for sent in [None, Some(Phase::Build)] {
        let mut work = phase(Phase::Build, "before");
        work.phase = sent;
        work.run.profile.factory = None;
        work.evaluation_feedback = typed(json!("The balance still reads before."));
        work.evaluation_probes = Some(typed(probes()));
        let builds = action(|turn| {
            turn.write("ledger/balance.txt", "after");
            change("Changed.")
        });
        let (result, harness) = carry(&work, [builds]).await;
        assert_eq!((result.business_assessment, result.stalled), (None, None));
        assert_matches(
            &result.candidate,
            json!({
                "kind": "change", "changes": [{"path": "ledger/balance.txt", "content": "after"}],
                "checks": [{"name": "balance", "status": "passed"}],
            }),
        );
        assert_eq!(harness.host.events(), ["model", "check:balance"]);
        assert_eq!((harness.host.sessions().len(), harness.host.codex_calls().len()), (1, 0));
        let prompt = &harness.host.asked()[0].text;
        let plan = plain(&work.plan);
        assert_matches(
            &data(prompt, "Fixed context"),
            json!({
                "adoptedPlan": {"revision": 2, "notes": plan["notes"], "scenarios": plan["scenarios"]},
                "evaluationFeedback": "The balance still reads before.",
            }),
        );
        assert!(!prompt.contains(".milo-evaluation") && !prompt.contains("$(cat ledger/balance.txt)"));
    }
}

#[tokio::test]
async fn the_probes_are_written_from_the_plan_alone_and_then_run_on_the_base_and_the_candidate() {
    let storage = directory();
    let work = evaluation();
    let harness = Setup { workspace_cache: Some(storage.path().into()), ..Setup::default() }.build();
    let (given, root) = (work.clone(), harness.root.path().to_str().unwrap().to_owned());
    let writes = action(move |turn| {
        assert_eq!(files(&turn.workspace), ["PLAN.json"]);
        let plan = std::fs::read_to_string(turn.workspace.join("PLAN.json")).unwrap();
        assert_eq!(serde_json::from_str::<Value>(&plan).unwrap(), document());
        for text in [&turn.text, &plan] {
            assert_hides(&given, text);
            assert!(!text.contains(&root));
        }
        write_probes(turn)
    });
    let harness = harness.follow(&work, [writes]);
    let balances = Arc::new(Mutex::new(Vec::new()));
    let (read, commands) = (balances.clone(), harness.host.command_handler());
    harness.host.on_command(move |host, ctx, command, files| {
        read.lock().unwrap().push(std::fs::read_to_string(command.workspace.join("ledger/balance.txt")).unwrap());
        commands(host, ctx, (command, files))
    });
    let result = harness.perform(&work).await;

    // No probe runs before the writer ended. Each one runs on the base and then on the candidate.
    assert_eq!(harness.host.events(), evaluated(true, false));
    assert_eq!(*balances.lock().unwrap(), ["before", "after", "before", "after"]);
    let writer = only_call(&harness);
    assert!(!writer.read_only && is_watched(&harness, &writer));
    // Every run has a copy of its own, which is not the writer's nor the request's.
    let mut workspaces: Vec<_> = harness.host.commands().into_iter().map(|command| command.workspace).collect();
    assert!(workspaces.iter().all(|workspace| !workspace.starts_with(storage.path()) && !workspace.exists()));
    workspaces.push(writer.workspace);
    workspaces.sort();
    workspaces.dedup();
    assert_eq!(workspaces.len(), 5);

    let assessment = result.business_assessment.unwrap();
    let (balance, notes) = (&assessment.probes[0], &assessment.probes[1]);
    let passed = json!({"status": "passed", "exitCode": 0, "output": ""});
    // The receipts prove every scenario: no judge chooses.
    assert_eq!(
        plain(&assessment),
        json!({
            "sourceSha": SHA, "planRevision": 2, "probes": probes(),
            "scopeDigest": fingerprint(&work.analysis.get().unwrap().work_scope).unwrap(),
            "changeDigest": fingerprint(&work.run.changes).unwrap(),
            "checkDigest": fingerprint(&work.run.checks).unwrap(),
            "receipts": [
                {
                    "scenarioId": "balance-after", "digest": fingerprint(balance).unwrap(),
                    "base": {"status": "failed", "exitCode": 1, "output": ""}, "candidate": passed,
                },
                {
                    "scenarioId": "notes-kept", "digest": fingerprint(notes).unwrap(), "base": passed,
                    "candidate": passed,
                },
            ],
        })
    );
    // The candidate is the build's, with the checks recorded of it.
    let mut candidate = change(&result.candidate.summary.clone().expect("an evaluation is summed up"));
    candidate["changes"] = plain(&work.run.changes);
    candidate["checks"] = plain(&work.run.checks);
    assert_eq!(plain(&result.candidate), candidate);
    assert_eq!(plain(&result.usage), json!({"inputTokens": 3, "outputTokens": 5}));
    assert_eq!((result.hooks, result.workspace, harness.host.sessions().len()), (None, None, 0));
    assert_eq!(storage.path().read_dir().unwrap().count(), 0);
}

#[tokio::test]
async fn an_evaluation_with_fixed_probes_that_prove_every_scenario_needs_no_model() {
    let mut work = evaluation();
    work.evaluation_probes = Some(typed(probes()));
    let (result, harness) = carry(&work, []).await;
    assert_eq!(harness.host.events(), evaluated(false, false));
    let assessment = result.business_assessment.unwrap();
    assert_no_verdict(&assessment);
    for (receipt, probe) in assessment.receipts.iter().zip(&assessment.probes) {
        assert_eq!(receipt.digest, fingerprint(probe).unwrap());
    }
    assert_eq!(plain(&result.usage), json!({"inputTokens": 0, "outputTokens": 0}));
}

#[tokio::test]
async fn a_read_only_judge_of_the_plan_and_the_receipts_chooses_when_they_do_not_prove_every_scenario() {
    let work = unproven();
    let judges = action(|turn| {
        let expected = [".milo-evaluation/balance-after.sh", ".milo-evaluation/notes-kept.sh", "PLAN.json"];
        assert_eq!(files(&turn.workspace), expected);
        rebuild()
    });
    let (result, harness) = carry(&work, [judges]).await;
    assert_eq!(harness.host.events(), evaluated(false, true));
    let judge = only_call(&harness);
    assert!(judge.read_only && is_watched(&harness, &judge));
    assert_hides(&work, &judge.input);
    let side = |status: &str, code: i64| json!({"status": status, "exitCode": code});
    let observed = |scenario: &str, side: Value, evidence: &str| {
        let path = format!(".milo-evaluation/{scenario}.sh");
        json!({
            "scenarioId": scenario, "probe": {"files": [path], "command": ["sh", path]},
            "receipts": {"base": side, "candidate": side}, "evidence": evidence,
        })
    };
    assert_eq!(
        data(&judge.input, "Evaluation"),
        json!({
            "plan": document(),
            "observations": [
                observed("balance-after", side("failed", 1), "failed"),
                observed("notes-kept", side("passed", 0), "executed"),
            ],
        })
    );
    let assessment = result.business_assessment.unwrap();
    assert_eq!(plain(&assessment.verdict), rebuild());
    assert_matches(
        &assessment.receipts,
        json!([{"candidate": {"status": "failed"}}, {"candidate": {"status": "passed"}}]),
    );
    assert_eq!(plain(&result.usage), json!({"inputTokens": 3, "outputTokens": 5}));
}

#[tokio::test]
async fn what_a_probe_prints_is_in_its_receipt_and_never_in_the_judge_s_prompt() {
    let mut work = unproven();
    // It prints a changed file, as a traceback through one does.
    let probe = &mut work.evaluation_probes.as_mut().unwrap()[0];
    probe.files[0].content = "echo \"at ledger/extra.md: $(cat ledger/extra.md)\" >&2; exit 1\n".to_owned();
    let (result, harness) = carry(&work, [action(|_| rebuild())]).await;
    let judge = only_call(&harness);
    assert_hides(&work, &judge.input);
    let failed = json!({"status": "failed", "exitCode": 1});
    let observations = &data(&judge.input, "Evaluation")["observations"];
    assert_eq!(observations[0]["receipts"], json!({"base": failed, "candidate": failed}));
    let assessment = result.business_assessment.unwrap();
    assert!(assessment.receipts[0].candidate.output.contains("at ledger/extra.md: CHANGED-ONLY-MARKER"));
    assert_eq!(plain(&assessment.verdict), rebuild());
}

#[tokio::test]
async fn a_judge_s_answer_outside_the_schema_is_no_verdict() {
    let answers = action(|_| json!({"next": "pass", "feedback": "It passed."}));
    let (result, harness) = carry(&unproven(), [answers]).await;
    assert_eq!(harness.host.events(), evaluated(false, true));
    assert_eq!(result.interrupted, None);
    assert_no_verdict(&result.business_assessment.unwrap());
}

#[tokio::test]
async fn a_first_evaluation_is_judged_after_its_own_probes_ran() {
    let mut work = unproven();
    work.evaluation_probes = None;
    let judges = action(|turn| {
        assert_eq!(files(&turn.workspace).len(), 3);
        json!({"next": "replan", "feedback": "Read the balance through its command."})
    });
    let (result, harness) = carry(&work, [action(write_probes), judges]).await;
    assert_eq!(harness.host.events(), evaluated(true, true));
    assert_eq!(harness.host.codex_calls().iter().map(|call| call.read_only).collect::<Vec<_>>(), [false, true]);
    assert_matches(&result.business_assessment.unwrap().verdict, json!({"next": "replan"}));
    assert_eq!(plain(&result.usage), json!({"inputTokens": 6, "outputTokens": 10}));
}

#[tokio::test]
async fn a_writer_s_answer_outside_the_schema_gives_no_evaluation_at_all() {
    let answers = action(|_| json!({"probes": [{"scenarioId": "balance-after"}]}));
    let (result, harness) = carry(&evaluation(), [answers]).await;
    assert_eq!(harness.host.events(), ["model"]);
    // Missing probes never read as scenarios that no plan could execute.
    assert_eq!((result.interrupted, result.business_assessment), (None, None));
}

#[tokio::test]
async fn a_writer_that_wrote_outside_its_directory_gives_no_assessment_but_a_violation() {
    for path in ["ledger.txt", "PLAN.json"] {
        let strays = action(move |turn| {
            turn.write(path, "written outside the evaluation directory");
            write_probes(turn)
        });
        let (result, harness) = carry(&evaluation(), [strays]).await;
        assert_matches(&result, json!({"interrupted": true, "isolationViolated": true}));
        assert_eq!(result.business_assessment, None);
        assert_eq!(harness.host.events(), ["model"], "{path}");
    }
}

#[tokio::test]
async fn a_stalled_planner_writer_or_judge_stalls_its_phase_and_keeps_what_was_done_before_it() {
    let stalls = || action(|_| stalled());
    let work = phase(Phase::Plan, "before");
    let (planning, harness) = carry(&work, [stalls()]).await;
    assert_matches(&planning, json!({"stalled": true, "stalledProcess": "planning", "usage": null}));
    assert_eq!((planning.plan, planning.interrupted), (None, None));
    assert_eq!(harness.host.events(), ["model"]);

    let work = evaluation();
    let (writing, harness) = carry(&work, [stalls()]).await;
    let evaluating = json!({
        "stalled": true, "stalledProcess": "evaluating", "usage": null,
        "candidate": {"kind": "change", "changes": plain(&work.run.changes)},
    });
    assert_matches(&writing, evaluating);
    assert_eq!((writing.business_assessment, writing.interrupted), (None, None));
    assert_eq!(harness.host.events(), ["model"]);

    let (judging, harness) = carry(&unproven(), [stalls()]).await;
    assert_matches(&judging, json!({"stalled": true, "stalledProcess": "evaluating", "usage": null}));
    assert_no_verdict(&judging.business_assessment.unwrap());
    assert_eq!(harness.host.events(), evaluated(false, true));
}

#[tokio::test]
async fn an_evaluation_without_a_plan_or_with_a_scenario_nobody_approved_is_refused_before_it_starts() {
    let faults: [fn(&mut RuntimeWorkInput); 2] = [
        |work| work.plan = Nullable::Null,
        |work| {
            let mut plan = plain(&work.plan);
            let unknown = json!({"scenarioId": "unknown", "interface": "None.", "testMethod": "None."});
            plan["scenarios"].as_array_mut().unwrap().push(unknown);
            work.plan = typed(plan);
        },
    ];
    for fault in faults {
        let mut work = evaluation();
        fault(&mut work);
        let harness = Setup::default().build().follow(&work, []);
        assert_eq!(harness.fail(&work).await, RuntimeError::InvalidInput);
        assert!(harness.host.events().is_empty());
    }
}

#[tokio::test]
async fn what_a_re_plan_notes_about_the_candidate_reaches_the_next_build_and_never_its_evaluator() {
    let notes = action(|turn: &Turn| {
        let changed = std::fs::read_to_string(turn.workspace.join("ledger/extra.md")).unwrap();
        plan(&format!("Earlier builds changed ledger/extra.md, which holds: {changed}"))
    });
    let (result, _) = carry(&replan(), [notes]).await;
    let planned = result.plan.unwrap();
    assert!(planned.notes.contains(CHANGED_ONLY));
    let adopted = json!({
        "revision": 3, "scenarios": plain(&planned.scenarios), "notes": planned.notes, "createdAt": 2,
    });

    let mut evaluation = phase(Phase::Evaluate, "before");
    evaluation.plan = typed(adopted.clone());
    let written = action(|turn: &Turn| {
        let plan = std::fs::read_to_string(turn.workspace.join("PLAN.json")).unwrap();
        assert_eq!(serde_json::from_str::<Value>(&plan).unwrap(), document());
        write_probes(turn)
    });
    let (result, harness) = carry(&evaluation, [written, action(|_| rebuild())]).await;
    assert_eq!(plain(&result.business_assessment.unwrap().verdict), rebuild());
    for call in harness.host.codex_calls() {
        assert_hides(&evaluation, &call.input);
        assert!(!call.input.contains("Earlier builds changed"));
    }
    assert_eq!(data(&harness.host.codex_calls()[1].input, "Evaluation")["plan"], document());

    let mut build = phase(Phase::Build, "before");
    build.plan = typed(adopted);
    build.run.profile.factory = None;
    let (_, harness) = carry(&build, [action(|_| change("Changed."))]).await;
    let context = data(&harness.host.asked()[0].text, "Fixed context");
    assert_eq!(context["adoptedPlan"]["notes"], planned.notes);
}

#[tokio::test]
async fn a_stalled_checker_keeps_the_writer_s_change_and_one_that_also_wrote_is_a_violation() {
    let work = writer_and_checker(work(domain::Stage::Change, &[answer_check()]));
    let candidate =
        json!({"kind": "change", "changes": [{"path": "answer.txt", "content": "after"}], "checks": []});
    let (result, harness) = carry(&work, [action(write_answer), action(|_| stalled())]).await;
    let checker = only_call(&harness);
    assert!(checker.read_only && is_watched(&harness, &checker));
    // What the finished writer used stays known, so the request's count does.
    assert_matches(
        &result,
        json!({
            "stalled": true, "stalledProcess": "evaluating", "usage": {"inputTokens": 3, "outputTokens": 5},
            "candidate": candidate,
        }),
    );
    assert_eq!((result.interrupted, result.isolation_violated), (None, None));
    assert_eq!(harness.host.events(), ["model", "model"]);

    let plants = action(|turn| {
        turn.write("planted.txt", "written by a read-only step");
        stalled()
    });
    let (result, _) = carry(&work, [action(write_answer), plants]).await;
    assert_matches(&result, json!({"interrupted": true, "isolationViolated": true, "candidate": candidate}));
    assert_eq!(result.stalled, None);
    assert!(!plain(&result).to_string().contains("read-only step"));
}
