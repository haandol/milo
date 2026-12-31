//! What approved decisions carry, and what a changed one ends.

use std::sync::Arc;

use async_trait::async_trait;
use base::{Error, Result, err};
use cstore::{
    Decision, DecisionAdoptionPrerequisiteKind, DecisionStatus, FrozenDecision, Profile, Project, Run, WorkRequest,
};
use ctx::Ctx;
use domain::Code;
use jsjson::{Object, Raw, Value, obj};
use platform::StateStore;
use projects::DecisionApprovals;
use records::Entry;
use requests::{AdoptionReference, Approvals, adoption_prerequisite_object, decision_adoptions};
use store::{Boxed, Kind, Transactions, atomic};

use crate::support::{World, at, document, edit_record, failure, recorded_id, recording};

impl World {
    fn approvals(&self) -> DecisionApprovals {
        DecisionApprovals::new(self.context.clone())
    }

    /// The frozen decision of the recorded dependent decision, or the code it is refused with.
    async fn approved_child(&self, require_adoptions: bool) -> Result<Vec<FrozenDecision>, String> {
        self.approved(&self.project, "child", require_adoptions).await
    }

    async fn approved(
        &self,
        project: &str,
        name: &str,
        require_adoptions: bool,
    ) -> Result<Vec<FrozenDecision>, String> {
        let ids = [recorded_id(name)];
        let approved = self.approvals().approved_decisions(&self.ctx, project, &ids, require_adoptions).await;
        approved.map_err(|error| failure(&error))
    }

    async fn invalidate(&self, name: &str, producing_run: Option<&str>) {
        let (approvals, id) = (&self.approvals(), &recorded_id(name));
        let invalidated = atomic(&*self.context.store, &self.ctx, |ctx| async move {
            approvals.invalidate_dependents(&ctx, &self.project, id, producing_run).await
        });
        invalidated.await.expect("the changed decision");
    }
}

/// The records of the kind, by the recording's order.
fn recorded_records(kind: &str) -> Vec<String> {
    at(recording(), &["invalidated", kind]).as_array().expect("records").iter().map(Value::to_json).collect()
}

fn stored_records<T>(records: &[Entry<T>]) -> Vec<String> {
    records.iter().map(|record| record.object().to_json()).collect()
}

/// A decision and what it rests on are frozen at their approved revisions with the fingerprints of the stored records,
/// ordered by id, once each.
#[tokio::test]
async fn approved_decisions_are_frozen_with_the_recorded_revisions_and_digests() {
    let Some(world) = World::create().await else { return };
    let approvals = world.approvals();
    for (name, decisions, require_adoptions) in [
        ("child", &["child"][..], true),
        ("parent", &["parent"], true),
        ("both", &["child", "parent", "child"], true),
        ("withoutAdoptions", &["child"], false),
    ] {
        let ids: Vec<String> = decisions.iter().map(|name| recorded_id(name)).collect();
        let frozen = approvals.approved_decisions(&world.ctx, &world.project, &ids, require_adoptions).await;
        let recorded: Vec<FrozenDecision> =
            jsjson::from_value(at(recording(), &["approved", name]).clone()).unwrap();
        assert_eq!(frozen.unwrap(), recorded, "{name}");
    }
}

/// An approval is usable only while each decision it rests on is the project's, approved, with the prerequisites it was
/// approved with, without a cycle, and with its scope standing.
#[tokio::test]
async fn approved_decisions_refuse_what_no_longer_stands() {
    let (child, parent) = (recorded_id("child"), recorded_id("parent"));
    let another_revision = |child: &mut Object| {
        let mut prerequisites = child.array("approvedPrerequisites").unwrap().to_vec();
        let prerequisite = prerequisites[0].as_object_mut().unwrap();
        prerequisite.set("revision", prerequisite.number("revision").unwrap() + 1.0);
        child.set("approvedPrerequisites", Value::Array(prerequisites));
    };
    type Edit = Box<dyn Fn(&mut Object)>;
    let set = |key: &'static str, value: Value| -> Edit {
        Box::new(move |record| {
            record.set(key, value.clone());
        })
    };
    let cases: [(&str, &String, Edit, Code); 9] = [
        ("a prerequisite not approved", &parent, set("status", "proposed".into()), Code::NotReady),
        ("a decision of another project", &parent, set("projectId", "other-project".into()), Code::NotFound),
        ("a prerequisite at another revision", &child, Box::new(another_revision), Code::NotReady),
        (
            "a prerequisite with another digest",
            &parent,
            set("verification", Value::from_iter(["Another check."])),
            Code::NotReady,
        ),
        (
            "a prerequisite added since",
            &child,
            set("approvedPrerequisites", Value::Array(Vec::new())),
            Code::NotReady,
        ),
        ("a cycle", &parent, set("prerequisites", Value::from_iter([&child])), Code::InvalidInput),
        ("a scope that no longer stands", &child, set("basis", "another basis".into()), Code::Conflict),
        ("a prerequisite's scope", &parent, set("basis", "another basis".into()), Code::Conflict),
        ("a body that states no contract", &parent, set("body", "Changed behavior".into()), Code::NotReady),
    ];
    for (name, id, edit, refusal) in cases {
        let Some(world) = World::edited(edit_record("decisions", id.clone(), edit)).await else { return };
        assert_eq!(world.approved_child(true).await, Err(refusal.to_string()), "{name}");
    }
    let Some(world) = World::create().await else { return };
    assert_eq!(world.approved("other-project", "child", true).await, Err(Code::NotFound.to_string()));
    let missing = ["missing".to_owned()];
    let missing = world.approvals().approved_decisions(&world.ctx, &world.project, &missing, true).await;
    assert_eq!(failure(&missing.unwrap_err()), Code::NotFound.to_string());
}

/// The recorded records, with a prerequisite that needs a profile adopted which is not the active one.
async fn waiting_for_adoption() -> Option<World> {
    let world = World::create().await?;
    let active = world.record::<Project>(&world.project).await.value.profile_id;
    let profile = world.record::<Profile>(&active).await.object().clone().with("id", "profile-next");
    world.table.write(&[document("profiles", &profile)]).await;
    let reference = AdoptionReference {
        kind: DecisionAdoptionPrerequisiteKind::Profile,
        id: "profile-next".to_owned(),
        revision: profile.number("revision").unwrap(),
        impact: "The work runs the new checks.".to_owned(),
    };
    let adoptions = decision_adoptions(&world.ctx, &*world.context.store, &world.project, &[reference]).await;
    let adoptions: Value = adoptions.unwrap().iter().map(adoption_prerequisite_object).collect();

    let parent = world.record::<Decision>(&recorded_id("parent")).await;
    let parent = parent.object().clone().with("adoptionPrerequisites", adoptions);
    world.table.write(&[document("decisions", &parent)]).await;
    // The dependent decision was approved with the prerequisite as it is now.
    let frozen = world.approved(&world.project, "parent", false).await.unwrap();
    let [frozen] = &frozen[..] else { panic!("{frozen:?}") };
    let frozen = obj! { "id" => &frozen.id, "revision" => frozen.revision, "digest" => &frozen.digest };
    let child = world.record::<Decision>(&recorded_id("child")).await;
    let child = child.object().clone().with("approvedPrerequisites", Value::from_iter([frozen]));
    world.table.write(&[document("decisions", &child)]).await;
    Some(world)
}

#[tokio::test]
async fn approved_decisions_wait_for_the_adoptions_they_need_when_these_are_required() {
    let Some(world) = waiting_for_adoption().await else { return };
    assert_eq!(world.approved_child(true).await, Err(Code::NotReady.to_string()));
    world.approved_child(false).await.unwrap();

    let project = world.record::<Project>(&world.project).await;
    let project = project.object().clone().with("profileId", "profile-next");
    world.table.write(&[document("projects", &project)]).await;
    world.approved_child(true).await.unwrap();
}

#[tokio::test]
async fn approved_decisions_wait_for_a_proposed_evolution_of_one_when_adoptions_are_required() {
    for status in ["proposed", "adopted"] {
        let Some(world) = World::create().await else { return };
        let evolution = obj! {
            "id" => "evolution-1", "projectId" => &world.project, "revision" => 1, "createdAt" => 1, "updatedAt" => 1,
            "activation" => Value::Null, "adoptedAt" => Value::Null, "adoptedBy" => Value::Null,
            "analysisPreview" => Value::Null, "approvals" => Value::Array(Vec::new()),
            "before" => obj! {
                "baselineId" => Value::Null, "digest" => "d", "ontologyId" => Value::Null, "profileId" => "profile",
                "sourceSha" => "s",
            },
            "evidenceDigest" => "e", "humanRework" => Value::Array(Vec::new()), "preparationDigest" => "p",
            "proposalIds" => Value::Array(Vec::new()), "reflections" => Value::Array(Vec::new()),
            "requestBasis" => Value::Null, "requestId" => Value::Null, "reviewId" => "review", "reviewRevision" => 1,
            "scenarios" => Value::Array(Vec::new()), "status" => status,
            "targets" => Value::from_iter([obj! {
                "kind" => "decision", "id" => recorded_id("parent"), "revision" => 2, "digest" => "d",
            }]),
        };
        world.table.write(&[document("evolutions", &evolution)]).await;
        let approved = world.approved_child(true).await;
        if status == "proposed" {
            assert_eq!(approved, Err(Code::NotReady.to_string()));
        } else {
            approved.unwrap();
        }
        world.approved_child(false).await.unwrap();
    }
}

/// The store, but that it cannot list evolutions.
struct Unlisted {
    store: Arc<dyn StateStore>,
    failure: Error,
}

#[async_trait]
impl StateStore for Unlisted {
    fn inner(&self) -> &dyn StateStore {
        &*self.store
    }

    async fn list(&self, ctx: &Ctx, kind: Kind, project: Option<&str>) -> Result<Vec<Raw>> {
        if kind == Kind::Evolutions {
            return Err(self.failure.clone());
        }
        self.store.list(ctx, kind, project).await
    }
}

impl Transactions for Unlisted {
    fn atomic_dyn<'a>(
        &'a self,
        ctx: &'a Ctx,
        operation: &'a (dyn Fn(Ctx) -> Boxed<'a, Result<()>> + Send + Sync),
    ) -> Boxed<'a, Result<()>> {
        self.store.atomic_dyn(ctx, operation)
    }
}

/// The request, read from its record as `edit` leaves it.
async fn dependent_request(world: &World, edit: impl FnOnce(&mut Object)) -> Entry<WorkRequest> {
    let request = world.record::<WorkRequest>(&recorded_id("childRequest")).await;
    let mut request = request.object().clone();
    edit(&mut request);
    Entry::read(request.to_json().into()).expect("a request")
}

#[tokio::test]
async fn a_request_is_ready_while_its_decisions_are_approved_and_cover_its_work() {
    let Some(world) = World::create().await else { return };
    let ready = async |world: &World, request: &Entry<WorkRequest>| {
        world.approvals().request_decisions_ready(&world.ctx, request).await
    };
    let request = dependent_request(&world, |_| {}).await;
    assert_eq!(Some(ready(&world, &request).await.unwrap()), recording().bool("ready"));

    let undecided = dependent_request(&world, |request| {
        request.set("decisionIds", Value::Array(Vec::new()));
    });
    assert!(!ready(&world, &undecided.await).await.unwrap(), "a request without decisions");

    let rename_scenario = |request: &mut Object| {
        let scope = request.object_mut("analysis").unwrap().object_mut("workScope").unwrap();
        let scenarios = scope.get_mut("scenarios").unwrap().as_array_mut().unwrap();
        scenarios[0].as_object_mut().unwrap().set("id", "another-scenario");
    };
    let uncovered = dependent_request(&world, rename_scenario).await;
    assert!(!ready(&world, &uncovered).await.unwrap(), "a scenario no decision covers");

    let edit = edit_record("decisions", recorded_id("child"), |child| {
        child.set("basis", "another basis");
    });
    let Some(changed) = World::edited(edit).await else { return };
    assert!(!ready(&changed, &request).await.unwrap(), "a decision whose scope no longer stands");

    let failure = err!("the store is away");
    let layer = |store| -> Arc<dyn StateStore> { Arc::new(Unlisted { store, failure: failure.clone() }) };
    let Some(broken) = World::over(layer, |_, _| {}).await else { return };
    assert!(ready(&broken, &request).await.unwrap_err().same(&failure), "a failure that is no refusal");
}

/// Code work runs only on the revisions it froze.
#[tokio::test]
async fn a_run_keeps_working_only_on_the_revisions_it_froze() {
    let Some(world) = World::create().await else { return };
    let approvals = world.approvals();
    let run = world.record::<Run>(&recorded_id("change")).await.value;
    approvals.assert_frozen_decisions(&world.ctx, &run).await.unwrap();

    let refusal = async |run: &Run| {
        let refused = approvals.assert_frozen_decisions(&world.ctx, run).await;
        failure(&refused.unwrap_err())
    };
    let mut moved = run.clone();
    moved.decision_revisions[0].revision += 1.0;
    assert_eq!(refusal(&moved).await, Code::Conflict.to_string(), "another revision");
    let mut short = run.clone();
    short.decision_revisions.truncate(1);
    assert_eq!(refusal(&short).await, Code::Conflict.to_string(), "a missing prerequisite");

    let Some(waiting) = waiting_for_adoption().await else { return };
    let refused = waiting.approvals().assert_frozen_decisions(&waiting.ctx, &run).await;
    assert_eq!(failure(&refused.unwrap_err()), Code::NotReady.to_string(), "adoptions not in effect");
}

#[tokio::test]
async fn a_decision_never_becomes_its_own_prerequisite() {
    let Some(world) = World::create().await else { return };
    let (project, child, parent) = (&*world.project, recorded_id("child"), recorded_id("parent"));
    let approvals = world.approvals();
    let assert_acyclic = async |project: &str, id: &str, prerequisite: &str| {
        approvals
            .assert_acyclic_decision(&world.ctx, project, id, &[prerequisite.to_owned()])
            .await
            .map_err(|error| failure(&error))
    };
    assert_eq!(assert_acyclic(project, &child, &parent).await, Ok(()));
    for (name, project, id, prerequisite, refusal) in [
        ("a cycle", project, &*parent, &*child, Code::InvalidInput),
        ("itself", project, &parent, &parent, Code::InvalidInput),
        ("a missing decision", project, &parent, "missing", Code::NotFound),
        ("another project's", "other-project", "new", &child, Code::NotFound),
    ] {
        assert_eq!(assert_acyclic(project, id, prerequisite).await, Err(refusal.to_string()), "{name}");
    }
}

/// The dependent decision is proposed again without approver or approved prerequisites, both requests wait for a
/// decision and the dependent's code work is asked to stop.
#[tokio::test]
async fn a_changed_prerequisite_ends_the_dependent_work_as_recorded() {
    let Some(world) = World::create().await else { return };
    world.invalidate("parent", None).await;
    assert_eq!(stored_records(&world.records::<Decision>().await), recorded_records("decisions"));
    assert_eq!(stored_records(&world.records::<WorkRequest>().await), recorded_records("requests"));
    assert_eq!(stored_records(&world.records::<Run>().await), recorded_records("runs"));
}

/// What rests on the changed decision through another one ends too.
#[tokio::test]
async fn a_changed_prerequisite_ends_the_approval_of_every_decision_above_it() {
    let Some(world) = World::create().await else { return };
    let child = world.record::<Decision>(&recorded_id("child")).await;
    let above = |id: &str, prerequisite: &str| {
        let decision = child.object().clone().with("id", id);
        document("decisions", &decision.with("prerequisites", Value::from_iter([prerequisite])))
    };
    // Listed before what it rests on, whichever way the store lists them.
    let decisions = [above("0-top", "z-middle"), above("z-middle", &child.value.id), above("z-top", "0-middle")];
    world.table.write(&decisions).await;
    world.table.write(&[above("0-middle", &child.value.id)]).await;
    world.invalidate("parent", None).await;
    for id in ["0-top", "z-middle", "z-top", "0-middle"] {
        let decision = world.record::<Decision>(id).await.value;
        assert_eq!((decision.status, decision.approved_by), (DecisionStatus::Proposed, None), "{id}");
    }
}

#[tokio::test]
async fn a_changed_decision_spares_the_producing_run_and_cancelled_requests() {
    let edit = edit_record("requests", recorded_id("childRequest"), |request| {
        request.set("state", "cancelled");
    });
    let Some(world) = World::edited(edit).await else { return };
    let producing = recorded_id("change");
    let before = world.record::<Run>(&producing).await;
    world.invalidate("parent", Some(&producing)).await;
    assert_eq!(world.record::<Run>(&producing).await.raw(), before.raw());
    let request = world.record::<WorkRequest>(&recorded_id("childRequest")).await;
    assert_eq!(request.object().text("state"), "cancelled");
}

/// The termination deadline counts from the first request to stop. The prerequisite of the changed decision keeps its
/// approval.
#[tokio::test]
async fn a_run_already_asked_to_stop_keeps_the_time_of_the_first_request() {
    let edit = edit_record("runs", recorded_id("change"), |run| {
        run.set("cancelRequested", true).set("cancelRequestedAt", 5);
    });
    let Some(world) = World::edited(edit).await else { return };
    world.invalidate("child", None).await;
    let run = world.record::<Run>(&recorded_id("change")).await.value;
    assert_eq!(run.cancel_requested_at.get(), Some(&5.0));
    assert_eq!(run.stopped_by_hold, Some(false));
    assert_eq!(run.reason.as_deref(), Some("승인한 결정 또는 선행 결정이 변경되었습니다."));
    let parent = world.record::<Decision>(&recorded_id("parent")).await.value;
    assert_eq!(parent.status, DecisionStatus::Approved);
}
