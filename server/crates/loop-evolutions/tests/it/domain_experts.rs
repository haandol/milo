//! What a domain expert of the project, who is no administrator, activates.

use cstore::{Baseline, Decision, DecisionStatus, Evolution, EvolutionStatus, Membership, Project, WorkRequest};
use domain::Code;
use jsjson::{Object, Value, arr, obj};
use platform::hash;
use records::required;
use replaytest::{World, failure};
use requests::{decision_contract, preserve_decision_criteria};
use store::Kind;

use crate::evolutions::answer;
use crate::recording::{RECORDING, evolutions_of};
use crate::review_rules::with_decision_basis;
use crate::support::{all, save};

const EXPERT: &str = "iteration-owner";

/// Makes the request a feature and puts the decision it then needs in the place of the bundle's profile; answers the
/// decision's id.
async fn replace_the_profile_by_a_decision(world: &World, bundle: &mut Object) -> String {
    let (ctx, store) = (&world.ctx, &*world.store);
    let request = required::<WorkRequest>(ctx, store, &bundle.text("requestId")).await.expect("a request");
    save(world, Kind::Requests, &request.object().clone().with("decisionIds", arr!["a-decision"])).await;
    let preview = bundle.object_mut("analysisPreview").expect("a preview");
    preview.set("kind", "feature");
    let analysed = request.object().clone().with("analysis", preview.clone().with("baselineRevision", 1));
    let scope = obj! {
        "contextIds" => arr!["orders"],
        "ruleIds" => arr!["authorized-lookup"],
        "handoffIds" => arr![],
        "scenarioIds" => arr!["own-order"],
        "owner" => obj! {
            "path" => "docs/adr/orders/0001-order.md",
            "question" => "Who may read an order?",
            "boundary" => "orders/order-lookup",
            "mode" => "amend",
            "rationale" => Value::Null,
            "branchOf" => Value::Null,
        },
    };
    let contract = decision_contract(&analysed, &scope.into()).expect("the contract of the request");
    let mut decision = world.context.entity(&request.value.project_id, "a-decision".to_owned()).object();
    decision.extend(obj! {
        "requestId" => &request.value.id,
        "title" => "Order privacy",
        "body" => preserve_decision_criteria("# Decision", &contract).expect("a body"),
        "verification" => arr!["Only its customer reads an order."],
        "prerequisites" => arr![],
        "basis" => "",
        "adoptionPrerequisites" => arr![],
        "status" => "proposed",
        "approvedBy" => Value::Null,
        "approvedPrerequisites" => arr![],
    });
    decision.extend(contract.recorded());
    save(world, Kind::Decisions, &decision).await;
    let decision = required::<Decision>(ctx, store, "a-decision").await.expect("the decision");
    bundle.get_mut("targets").and_then(Value::as_array_mut).expect("the targets")[1] = obj! {
        "kind" => "decision",
        "id" => &decision.value.id,
        "revision" => decision.value.revision,
        "digest" => hash(decision.object()),
    }
    .into();
    decision.value.id
}

#[tokio::test]
async fn a_domain_expert_activates_a_model_and_a_decision_but_no_bundle_with_a_profile() {
    let calls = &RECORDING.calls;
    let recorded = calls.find("carries an observed authorization failure", "activate", 1);
    let Some(world) = World::start(calls, recorded, with_decision_basis).await else { return };
    let (ctx, store) = (&world.ctx, &*world.store);
    for member in all::<Membership>(&world).await.iter().filter(|member| member.value.user_id == EXPERT) {
        save(&world, Kind::Memberships, &member.object().clone().with("domainExpert", true)).await;
    }
    let (evolutions, _) = evolutions_of(recorded, &world);
    let mut case = recorded.clone();
    case.args.object_mut("actor").expect("an actor").set("id", EXPERT);
    let (project_id, id) = (case.args.text("projectId"), case.args.text("id"));
    let project = required::<Project>(ctx, store, &project_id).await.expect("a project").value;

    let before = world.records(&calls.kinds).await;
    let refusal = answer(&evolutions, &case, ctx).await.expect_err("a bundle with a profile");
    assert_eq!(failure(&refusal), Code::Forbidden.to_string());
    assert_eq!(world.records(&calls.kinds).await, before);

    let mut bundle = required::<Evolution>(ctx, store, &id).await.expect("a bundle").object().clone();
    let model_id = bundle.array("targets").expect("the targets")[0].member("id").clone();
    let decision_id = replace_the_profile_by_a_decision(&world, &mut bundle).await;
    save(&world, Kind::Evolutions, &bundle.with("approvals", arr![])).await;
    let confirmation = obj! { "revision" => 4, "targetIds" => arr![&model_id, &decision_id] };
    evolutions.confirm(ctx, EXPERT, &project_id, &id, &confirmation.into()).await.expect("both confirmations");
    case.args.object_mut("raw").expect("an activation").set("revision", 5);
    answer(&evolutions, &case, ctx).await.expect("an adopted bundle");

    let adopted = required::<Evolution>(ctx, store, &id).await.expect("the bundle").value;
    assert_eq!((adopted.status, adopted.adopted_by.as_deref()), (EvolutionStatus::Adopted, Some(EXPERT)));
    let decision = required::<Decision>(ctx, store, &decision_id).await.expect("the decision").value;
    assert_eq!(decision.status, DecisionStatus::Approved);
    let after = required::<Project>(ctx, store, &project_id).await.expect("the project").value;
    assert_eq!(after.profile_id, project.profile_id);
    let baseline = required::<Baseline>(ctx, store, &after.baseline_id.expect("a baseline")).await;
    assert_eq!(baseline.expect("the baseline").object().member("ontologyId"), &model_id);
}
