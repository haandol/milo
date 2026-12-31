//! The prompt of a change's plan phase.

use cruntime::{
    FactorySettings, Nullable, RuntimeReviewEvidenceSessionProfileStage as Kind, RuntimeWorkInput,
    RuntimeWorkInputPhase,
};
use serde_json::{Value, json};

use crate::fixture::{
    PLAN_INPUT, adopted_plan, assert_excludes, assert_includes, assert_matches, building, context, data, plain,
    plan_text, planning, probe, repair_evidence, replanning, scenarios, typed, work, work_text,
};

#[test]
fn plan_input_holds_the_request_the_approved_wording_and_methods_and_no_plan_yet() {
    let prompt = plan_text(&planning());
    let planned: Vec<Value> = scenarios()
        .iter()
        .map(|scenario| {
            json!({
                "id": scenario.id,
                "criterion": scenario.criterion,
                "input": scenario.input,
                "expectedOutcome": scenario.expected_outcome,
                "behavior": scenario.behavior,
                "source": scenario.source,
                "verification": scenario.verification,
            })
        })
        .collect();
    let want = json!({
        "request": {"title": "Change the balance", "body": "REQUEST-BODY-MARKER"},
        "scenarios": planned,
        "decisions": [{
            "title": "DECISION-TITLE-MARKER",
            "body": "DECISION-BODY-MARKER",
            "verification": ["VERIFICATION-MARKER"],
            "requiredScenarios": [],
        }],
        "previousPlan": null,
        "evaluationFeedback": null,
        "planRejection": null,
        "repairEvidence": null,
        // The language tools a test method may use besides the runtime image's; this profile declares none.
        "languageTools": {},
    });
    assert_eq!(data(&prompt, PLAN_INPUT), want);
    assert_eq!(want["scenarios"][1]["source"], "supplemented");
    assert_includes(&prompt, &["scenarioProblems"]);
    assert_excludes(&prompt, &["This is a re-plan.", "planRejection is why"]);
}

#[test]
fn a_replan_carries_the_plan_it_revises_the_feedback_and_the_evaluation_result() {
    let mut input = replanning();
    input.evaluation_feedback = Nullable::Value("The test method reads the wrong file.".into());
    input.repair_evidence = Nullable::Value(repair_evidence("GUIDE-STILL-OLD"));
    let prompt = plan_text(&input);
    let want = json!({
        "previousPlan": plain(&adopted_plan()),
        "evaluationFeedback": "The test method reads the wrong file.",
        "repairEvidence": plain(&repair_evidence("GUIDE-STILL-OLD")),
    });
    assert_matches(&data(&prompt, PLAN_INPUT), &want);
    assert_eq!(want["repairEvidence"]["scenarios"][0]["probe"]["output"], "GUIDE-STILL-OLD");
    assert_includes(&prompt, &["This is a re-plan."]);
}

#[test]
fn a_rejected_attempt_and_the_declared_language_tools_are_stated() {
    let rejection = "계획이 필수 업무 시나리오마다 인터페이스와 테스트 방법을 하나씩 정하지 않았습니다.";
    let mut input = planning();
    input.plan_rejection = Nullable::Value(rejection.into());
    input.run.profile.factory = Some(typed::<FactorySettings>(json!({"tools": {"fakepy": "3.13"}})));
    let prompt = plan_text(&input);
    assert_includes(&prompt, &["planRejection is why the control service did not adopt the previous plan attempt"]);
    assert_matches(
        &data(&prompt, PLAN_INPUT),
        &json!({"planRejection": rejection, "languageTools": {"fakepy": "3.13"}}),
    );
}

#[test]
fn the_build_carries_the_adopted_plan_and_the_feedback_but_no_probe() {
    // What the control service passes on of a re-build feedback, with the withheld parts marked.
    let feedback =
        "KEEP-BEFORE The guide still shows the old wording. [withheld] KEEP-AFTER Store the corrected wording.";
    for phase in [None, Some(RuntimeWorkInputPhase::Build)] {
        let input = RuntimeWorkInput {
            phase,
            evaluation_feedback: Nullable::Value(feedback.into()),
            // Even probes in the input never reach the build.
            evaluation_probes: Some(vec![probe()]),
            ..building()
        };
        let plan = adopted_plan();
        let want = json!({
            "adoptedPlan": {"revision": 2, "notes": plan.notes, "scenarios": plan.scenarios},
            "evaluationFeedback": feedback,
        });
        assert_matches(&context(&input), &want);
        let prompt = work_text(&input);
        assert_includes(
            &prompt,
            &["adoptedPlan is the evaluation plan", "evaluationFeedback is the latest independent evaluation"],
        );
        assert_excludes(&prompt, &[&probe().files[0].content, ".milo-evaluation", "readFileSync"]);
    }
}

#[test]
fn neither_a_replan_nor_a_build_carries_a_probe() {
    let given = |input: RuntimeWorkInput| RuntimeWorkInput {
        evaluation_feedback: Nullable::Value("KEEP-AFTER Store the corrected wording. [withheld]".into()),
        evaluation_probes: Some(vec![probe()]),
        ..input
    };
    let probe = probe();
    for prompt in [plan_text(&given(replanning())), work_text(&given(building()))] {
        assert_includes(&prompt, &["KEEP-AFTER Store the corrected wording."]);
        assert_excludes(&prompt, &[&probe.files[0].path, &probe.files[0].content, &probe.command.join(" ")]);
    }
}

#[test]
fn a_replan_and_a_build_carry_what_the_failing_probe_printed_on_the_candidate() {
    // The control service already withheld the probe's own lines, path and command from the excerpt.
    let excerpt =
        "Traceback (most recent call last):\n[withheld]\nAssertionError: CANDIDATE-PRINTED still reads teh";
    let given = |input: RuntimeWorkInput| RuntimeWorkInput {
        repair_evidence: Nullable::Value(repair_evidence(excerpt)),
        previous_failure: Some("Fixed the guide within the approved contract.".into()),
        ..input
    };
    let (replan, build) = (given(replanning()), given(building()));
    let evidence = plain(&repair_evidence(excerpt));
    assert_eq!(data(&plan_text(&replan), PLAN_INPUT)["repairEvidence"], evidence);
    assert_eq!(context(&build)["repairEvidence"], evidence);
    assert_includes(&work_text(&build), &["This is a repair round."]);
    for prompt in [plan_text(&replan), work_text(&build)] {
        assert_includes(&prompt, &["Traceback (most recent call last):", "CANDIDATE-PRINTED still reads teh"]);
        assert_excludes(&prompt, &[&probe().files[0].path, ".milo-evaluation/", "process.exit(0)"]);
    }
}

#[test]
fn a_change_has_no_plan_and_no_feedback_before_a_plan_is_adopted() {
    let input = RuntimeWorkInput { evaluation_feedback: Nullable::Value(String::new()), ..work(Kind::Change) };
    // An empty feedback is no feedback for the instructions, and stays as it is in the data.
    assert_matches(&context(&input), &json!({"adoptedPlan": null, "evaluationFeedback": ""}));
    assert_excludes(
        &work_text(&input),
        &["adoptedPlan is the evaluation plan", "evaluationFeedback is the latest independent evaluation"],
    );
    let analysis = context(&work(Kind::Analysis));
    assert_eq!((analysis.get("adoptedPlan"), analysis.get("evaluationFeedback")), (None, None));
}

#[test]
fn the_build_receives_the_plan_notes() {
    let notes = "Earlier builds changed ledger/balance.txt and ledger/extra.md, which holds: CHANGED-ONLY-MARKER";
    let mut input = building();
    input.plan.get_mut().unwrap().notes = notes.into();
    assert_matches(&context(&input), &json!({"adoptedPlan": {"notes": notes}}));
}
