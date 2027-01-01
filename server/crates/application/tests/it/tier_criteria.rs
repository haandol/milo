//! What the management API shows of a rubric revision.

use apptest::{RECORDING, Setup, get, post};
use jsjson::{arr, obj};

use crate::objects;

/// The draft states which business boundaries and rules are critical and what else is escalated, each under its own name.
#[tokio::test]
async fn a_draft_states_its_critical_business_and_its_further_escalations_before_it_is_activated() {
    let case = RECORDING.find("POST /api/projects/:projectId/policies", "keeps a refused rubric", 200);
    let Some(installation) = RECORDING.start(case, Setup::default()).await else { return };
    let business = obj! { "coreContexts" => arr!["payments", "ledger"], "coreRules" => arr!["refund-limit"] };
    let escalations = arr![obj! { "name" => "billing", "paths" => arr!["billing/**"] }];
    let mut input = case.input();
    let rubric = input.object_mut("rubric").expect("a supplied rubric");
    rubric.set("business", &business).set("extraHigh", &escalations);
    let drafted = installation.send(case.sign(post(case.path())).json(input)).await.expect(200, "").given();

    let state = get(&format!("/projects/{}/state", case.segment(1)));
    let state = installation.send(case.sign(state)).await.expect(200, "").given();
    let shown = objects(&state, "policies").find(|policy| policy.text("id") == drafted.text("id"));
    let shown = shown.expect("the draft");
    assert_eq!(shown.text("status"), "draft");
    let rubric = shown.member("rubric");
    assert_eq!((rubric.member("business"), rubric.member("extraHigh")), (&business.into(), &escalations));
}
