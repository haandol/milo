//! Who reviews and revises decisions, and the opinion of a returned one.

use base::Result;
use cstore::{Decision, DecisionStatus, Project, Role, WorkRequest};
use jsjson::{Object, Value, obj};
use records::Entry;
use requests::is_returned;

use crate::support::{ACTOR, Harness, SOURCE_SECRET, failure, recorded_case};

/// A proposed decision that the actor may review.
pub struct Scene {
    pub harness: Harness,
    pub decision: Entry<Decision>,
}

pub async fn scene() -> Option<Scene> {
    let harness = Harness::before(recorded_case("review: approve")).await?;
    let decision = harness.proposed_decision().await;
    Some(Scene { harness, decision })
}

impl Scene {
    pub async fn review(&self, actor_id: &str, review: Object) -> Result<Entry<Decision>> {
        let Decision { id, project_id, .. } = &self.decision.value;
        let Harness { ctx, requests, .. } = &self.harness;
        requests.review_decision(ctx, actor_id, project_id, id, &review.into()).await
    }

    pub async fn stored(&self) -> Entry<Decision> {
        self.harness.record(&self.decision.value.id).await
    }
}

fn verdict(decision: &Entry<Decision>, action: &str) -> Object {
    obj! { "revision" => decision.value.revision, "action" => action }
}

pub fn returned(decision: &Entry<Decision>, action: &str, opinion: impl Into<Value>) -> Object {
    verdict(decision, action).with("opinion", opinion)
}

fn revised(decision: &Entry<Decision>, body: &str) -> Value {
    let prerequisites = decision.value.prerequisites.as_slice();
    obj! {
        "revision" => decision.value.revision,
        "body" => body,
        "verification" => [Value::from("The roles are named.")].into_iter().collect::<Value>(),
        "prerequisites" => prerequisites,
    }
    .into()
}

/// The candidate stays as it was when a return lacks a usable opinion or an approval carries one.
#[tokio::test]
async fn a_return_states_an_opinion() {
    let Some(scene) = scene().await else { return };
    let decision = &scene.decision;
    for (name, review) in [
        ("changes without an opinion", verdict(decision, "request_changes")),
        ("a rejection without an opinion", verdict(decision, "reject")),
        ("a blank opinion", returned(decision, "reject", " \n\t ")),
        ("an opinion that is no text", returned(decision, "request_changes", 3)),
        ("an opinion past its length", returned(decision, "request_changes", "가".repeat(4001))),
        ("an approval with an opinion", returned(decision, "approve", "Looks right.")),
        ("an unknown field in its place", verdict(decision, "reject").with("reason", "Too broad.")),
        ("an unknown action", returned(decision, "postpone", "Later.")),
    ] {
        let refused = scene.review(ACTOR, review).await.expect_err(name);
        assert_eq!(failure(&refused), "invalid_input", "{name}");
        assert_eq!(scene.stored().await.object(), decision.object(), "{name}");
    }
}

/// The record keeps who returned the candidate, how, at which revision and why, without the project's secrets. The
/// opinion stays when a later revision is approved.
#[tokio::test]
async fn a_returned_candidate_keeps_the_opinion() {
    for (action, status) in
        [("request_changes", DecisionStatus::ChangesRequested), ("reject", DecisionStatus::Rejected)]
    {
        let Some(scene) = scene().await else { return };
        let opinion = format!("  Leave {SOURCE_SECRET} out of it.\n");
        let answered = scene.review(ACTOR, returned(&scene.decision, action, opinion)).await.expect("a review");
        let stored = scene.stored().await;
        assert_eq!((stored.value.status, &stored.value.approved_by), (status, &None));
        let opinion = stored.value.opinion.clone().expect("an opinion");
        assert_eq!((opinion.action.as_str(), opinion.actor_id.as_str()), (action, ACTOR));
        assert_eq!(opinion.revision, scene.decision.value.revision);
        let body = &opinion.body;
        assert!(body.starts_with("Leave ") && body.ends_with(" out of it."), "{body}");
        assert!(!body.contains(SOURCE_SECRET), "{body}");
        assert!(is_returned(&answered.value));

        let Harness { ctx, requests, .. } = &scene.harness;
        let Decision { id, project_id, .. } = &stored.value;
        let revision = revised(&stored, "Name each role in the text.");
        let revised = requests.revise_decision(ctx, ACTOR, project_id, id, &revision).await.expect("a revision");
        assert!(!is_returned(&revised.value), "a person revised it");
        scene.review(ACTOR, verdict(&revised, "approve")).await.expect("an approval");
        let approved = scene.stored().await.value;
        assert_eq!((approved.status, approved.opinion), (DecisionStatus::Approved, Some(opinion)));
    }
}

/// The record with the end of a character behind the title wherever a text of it states the title: the half as it was
/// received, or `U+FFFD`, which it is once it was read as a text.
fn with_half(record: &Object, title: &str, half: &str) -> Object {
    let halved = jsjson::parse(record.to_json().replace(title, &format!("{title}{half}"))).expect("a record");
    halved.as_object().expect("a record").clone()
}

/// A title that was cut inside a character ends in half of it. The decision that states such a request is approved,
/// revised and approved again like any other, also one recorded with the half itself in its body.
#[tokio::test]
async fn a_request_that_holds_half_a_character_has_a_decision_that_can_be_approved() {
    const HALF: &str = r"\ud83d";
    for in_body in [HALF, "\u{fffd}"] {
        let Some(scene) = scene().await else { return };
        let harness = &scene.harness;
        let request = harness.record::<WorkRequest>(&scene.decision.value.request_id).await;
        let title = request.value.title.as_str();
        let halved = harness.put::<WorkRequest>(&with_half(request.object(), title, HALF)).await;
        let project = harness.record::<Project>(&request.value.project_id).await.value;
        let basis = harness.context.basis(&harness.ctx, &project, Some(halved.object())).await.expect("a basis");
        let decision = scene.decision.object();
        let body = with_half(&obj! { "body" => decision.member("body") }, title, in_body);
        let decision = with_half(decision, title, HALF).with("body", body.member("body")).with("basis", basis);
        let decision = harness.put::<Decision>(&decision).await;
        let approved = scene.review(ACTOR, verdict(&decision, "approve")).await.expect("an approval");
        assert_eq!(approved.value.status, DecisionStatus::Approved);

        let Harness { ctx, requests, .. } = harness;
        let Decision { id, project_id, .. } = &decision.value;
        // A revision that states the contract as the decision's body shows it keeps it.
        for stated in ["Name each role in the text.", &approved.value.body] {
            let revision = revised(&scene.stored().await, stated);
            let revised = requests.revise_decision(ctx, ACTOR, project_id, id, &revision).await.expect(stated);
            let approved = scene.review(ACTOR, verdict(&revised, "approve")).await.expect("an approval");
            assert_eq!(approved.value.status, DecisionStatus::Approved);
        }
    }
}

#[tokio::test]
async fn a_returned_group_shares_the_opinion() {
    let Some(scene) = scene().await else { return };
    let decision = &scene.decision;
    let other = decision.object().clone().with("id", "another-decision").with("revision", 0);
    let other = scene.harness.put::<Decision>(&other).await;
    let group = [decision, &other]
        .map(|decision| Value::from(obj! { "id" => &decision.value.id, "revision" => decision.value.revision }));
    let review = obj! {
        "decisions" => group.into_iter().collect::<Value>(),
        "action" => "request_changes",
        "opinion" => "Split it by role.",
    };
    let Harness { ctx, requests, .. } = &scene.harness;
    let reviewed = requests.review_decisions(ctx, ACTOR, &decision.value.project_id, &review.into()).await;
    assert_eq!(reviewed.expect("a review").len(), 2);
    for id in [&decision.value.id, "another-decision"] {
        let stored = scene.harness.record::<Decision>(id).await.value;
        assert!(is_returned(&stored), "{id}: {:?}", stored.status);
        assert_eq!(stored.opinion.expect("an opinion").body, "Split it by role.", "{id}");
    }
}

/// The requester, the assignee and an administrator own the request's decisions.
#[tokio::test]
async fn nobody_but_an_owner_reviews_or_revises_a_decision() {
    let Some(scene) = scene().await else { return };
    let Harness { ctx, requests, .. } = &scene.harness;
    let Decision { id, project_id, .. } = &scene.decision.value;
    scene.harness.member("viewer", Role::Viewer).await;
    scene.harness.member("contributor", Role::Contributor).await;
    scene.harness.member("other-admin", Role::Admin).await;
    let request = scene.harness.record::<WorkRequest>(&scene.decision.value.request_id).await;
    for actor_id in ["viewer", "contributor"] {
        for review in [verdict(&scene.decision, "approve"), returned(&scene.decision, "reject", "Too broad.")] {
            let refused = scene.review(actor_id, review).await.expect_err(actor_id);
            assert_eq!(failure(&refused), "forbidden", "{actor_id}");
        }
        let revision = revised(&scene.decision, "Another text.");
        let refused = requests.revise_decision(ctx, actor_id, project_id, id, &revision).await;
        assert_eq!(failure(&refused.expect_err(actor_id)), "forbidden", "{actor_id}");
    }
    assert_eq!(scene.stored().await.object(), scene.decision.object());
    let after = scene.harness.record::<WorkRequest>(&request.value.id).await;
    assert_eq!(after.object(), request.object());
    let approved = scene.review("other-admin", verdict(&scene.decision, "approve")).await.expect("an approval");
    assert_eq!(approved.value.approved_by.as_deref(), Some("other-admin"));
}

#[tokio::test]
async fn an_approval_needs_the_baseline_of_the_current_source() {
    let mut case = recorded_case("review: approve").clone();
    case.move_branch("another-source-version");
    let Some(harness) = Harness::before(&case).await else { return };
    let scene = Scene { decision: harness.proposed_decision().await, harness };
    let refused = scene.review(ACTOR, verdict(&scene.decision, "approve")).await.expect_err("a refusal");
    assert_eq!(failure(&refused), "not_ready");
    assert_eq!(scene.stored().await.object(), scene.decision.object());
    // A return approves nothing, so it does not wait for a baseline.
    scene.review(ACTOR, returned(&scene.decision, "reject", "Too broad.")).await.expect("a return");
}
