//! The next revision of a decision candidate that a person returned with an opinion.

use cstore::{Decision, DecisionStatus, WorkRequest, WorkRequestState};
use domain::{Code, code_of};
use jsjson::{Object, Value, obj};
use replaytest::Case;
use store::Kind;

use crate::recording::{RECORDING, with_argument};
use crate::scene::Scene;

/// A decision run whose candidate states the request's scope in another order than its decision does.
const REORDERED: &str = "preserves the reviewed revision when candidate scope identifiers are merely reordered";
/// One whose candidate leaves out a rule the request fixed.
const WITHOUT_RULES: &str = "rejects omitted ruleIds";

/// The recorded result of a decision run whose request already has its one decision, and that decision.
fn redraft(test: &str) -> (&'static Case, Object) {
    let cases = RECORDING.cases.iter().filter(|case| case.test.contains(test));
    let mut redrafts = cases.filter_map(|case| {
        let [decision] = RECORDING.records(case.before).objects(Kind::Decisions).try_into().ok()?;
        Some((case, decision))
    });
    redrafts.next().unwrap_or_else(|| panic!("no recorded redraft in {test:?}"))
}

/// The call after its decision was returned with an opinion, as the redraft of that return; `edit` changes the records
/// further.
async fn returned(case: &Case, decision: &Object, edit: impl Fn(Kind, &mut Object)) -> Option<Scene> {
    let revision = decision.number("revision").expect("the decision's revision");
    let opinion = obj! {
        "action" => "request_changes",
        "body" => "Name the roles.",
        "actorId" => "admin",
        "at" => 1.0,
        "revision" => revision - 1.0,
    };
    Scene::edited(case, |kind, record| {
        match kind {
            Kind::Decisions => {
                record.set("status", "changes_requested").set("approvedBy", Value::Null).set("opinion", &opinion);
            }
            Kind::Requests => {
                record.set("state", "needs_decision");
            }
            Kind::Runs if record.text("id") == case.args.text("id") => {
                record.set("redraft", obj! { "decisionId" => decision.text("id"), "revision" => revision });
            }
            _ => {}
        }
        edit(kind, record);
    })
    .await
}

async fn only_decision(scene: &Scene) -> Decision {
    let [decision] = scene.listed().await.try_into().expect("one decision");
    decision
}

/// Also when its text stayed the same, a redraft waits for confirmation with the opinion it took up: the opinion approves
/// nothing, and the request starts no code.
#[tokio::test(flavor = "multi_thread")]
async fn a_redraft_is_proposed_with_the_opinion_it_took_up() {
    let (case, decision) = redraft(REORDERED);
    let Some(scene) = returned(case, &decision, |_, _| {}).await else { return };
    let before = only_decision(&scene).await;
    scene.make(case).await.unwrap();
    let after = only_decision(&scene).await;
    assert_eq!((after.status, after.revision), (DecisionStatus::Proposed, before.revision + 1.0));
    assert_eq!(after.approved_by, None);
    assert!(after.opinion.is_some());
    assert_eq!(after.opinion, before.opinion);
    let requests: Vec<WorkRequest> = scene.listed().await;
    let request = requests.into_iter().find(|request| request.id == after.request_id).unwrap();
    assert_eq!((request.state, request.decision_ids), (WorkRequestState::NeedsDecision, vec![after.id]));
}

/// It stays the same decision of the request.
#[tokio::test(flavor = "multi_thread")]
async fn a_redraft_may_move_the_candidate_to_another_owning_document() {
    let (case, decision) = redraft(REORDERED);
    let Some(scene) = returned(case, &decision, |_, _| {}).await else { return };
    let path = "docs/adr/orders/0009-lookup.md";
    let moved = with_argument(case, "candidate", |candidate| {
        let owner = candidate.object_mut("scope").and_then(|scope| scope.object_mut("owner")).expect("an owner");
        owner
            .set("path", path)
            .set("mode", "new")
            .set("rationale", "The reviewer asked for a document of its own.");
    });
    scene.make(&moved).await.unwrap();
    let after = only_decision(&scene).await;
    assert_eq!((after.id, after.scope.unwrap().owner.path), (decision.text("id"), path.to_owned()));
}

/// The new candidate states every required scenario in full whatever its text left out.
#[tokio::test(flavor = "multi_thread")]
async fn a_redraft_keeps_the_required_scenarios() {
    let (case, decision) = redraft(REORDERED);
    let Some(scene) = returned(case, &decision, |_, _| {}).await else { return };
    let required = only_decision(&scene).await.required_scenarios.unwrap();
    assert!(!required.is_empty());
    let shortened = with_argument(case, "candidate", |candidate| {
        let body = "# Decision\n\nThe reviewer asked to drop a scenario; the request has to change for that.";
        candidate.set("body", body);
    });
    scene.make(&shortened).await.unwrap();
    let after = only_decision(&scene).await;
    assert_eq!(after.required_scenarios.map(|scenarios| scenarios.len()), Some(required.len()));
    for scenario in required {
        for part in [scenario.id, scenario.criterion, scenario.input, scenario.expected_outcome] {
            assert!(after.body.contains(&part), "the body lacks {part:?}");
        }
    }
}

/// A redraft that leaves out what the request fixed, or whose return is no longer the current one, changes nothing: the
/// returned candidate and its opinion stay.
#[tokio::test(flavor = "multi_thread")]
async fn a_refused_redraft_leaves_the_returned_candidate() {
    let (without_rules, reordered) = (redraft(WITHOUT_RULES), redraft(REORDERED));
    let without_scenarios = with_argument(reordered.0, "candidate", |candidate| {
        candidate.object_mut("scope").expect("a scope").set("scenarioIds", Value::Array(Vec::new()));
    });
    let nothing: fn(Kind, &mut Object) = |_, _| {};
    let earlier_return: fn(Kind, &mut Object) = |kind, record| {
        let redraft = record.object_mut("redraft").filter(|_| kind == Kind::Runs);
        if let Some(redraft) = redraft {
            let revision = redraft.number("revision").expect("the returned revision");
            redraft.set("revision", revision - 1.0);
        }
    };
    let approval: fn(Kind, &mut Object) = |kind, record| {
        if kind == Kind::Decisions {
            record.set("status", "approved").set("approvedBy", "admin");
        }
    };
    let refused = [
        ("leaves out a rule", without_rules.0, &without_rules.1, nothing, Code::InvalidInput),
        ("leaves out a scenario", &without_scenarios, &reordered.1, nothing, Code::InvalidInput),
        ("after an earlier return", reordered.0, &reordered.1, earlier_return, Code::Conflict),
        ("after an approval", reordered.0, &reordered.1, approval, Code::Conflict),
    ];
    for (name, case, decision, edit, code) in refused {
        let Some(scene) = returned(case, decision, edit).await else { return };
        let before = scene.records().await;
        assert_eq!(code_of(&scene.make(case).await.expect_err(name)), code, "{name}");
        scene.assert_holds(&before).await;
    }
}
