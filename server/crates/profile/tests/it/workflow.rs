//! What a profile candidate has to satisfy, and whether the evidence its workflow names still holds.

use async_trait::async_trait;
use base::Result;
use cruntime::{Workflow, WorkflowReferences, WorkflowReferencesBaseline, WorkflowStep};
use cstore::{FrozenDecision, Profile, Provider, WorkRequest, WorkScope};
use ctx::Ctx;
use domain::Stage;
use jsjson::{Object, obj};
use profile::{
    EXTENSIONS_REFUSED_REASON, ensure_candidate_content, ensure_no_extensions, ensure_workflow_compatible,
    profile_content, stale_workflow_references, unassigned_boundaries, workflow_source,
};
use records::Entry;
use replaytest::failure;
use requests::Approvals;

use crate::support::{ADMIN, World, observation, read};

async fn world() -> Option<World> {
    World::of(observation("absent")).await
}

async fn active_profile(world: &World) -> Object {
    let project = world.project().await;
    world.record::<Profile>(&project.value.profile_id).await.object().clone()
}

#[tokio::test(flavor = "multi_thread")]
async fn a_profiles_content_is_without_what_its_record_owns() {
    let Some(world) = world().await else { return };
    let profile = active_profile(&world).await;
    let content = profile_content(&profile);
    let own = ["id", "projectId", "revision", "createdAt", "updatedAt", "validated", "compatible", "evolutionId"];
    let expected: Vec<_> = profile.keys().filter(|key| own.iter().all(|own| *key != *own)).collect();
    assert_eq!(content.keys().collect::<Vec<_>>(), expected);
    assert!(expected.iter().any(|key| *key == "checks"), "{expected:?}");
}

#[test]
fn a_profile_with_extensions_is_refused_with_the_reason() {
    let error = ensure_no_extensions(&["fixture-extension".to_owned()]).expect_err("a refusal");
    assert_eq!(
        (failure(&error), error.to_string()),
        ("not_ready".to_owned(), EXTENSIONS_REFUSED_REASON.to_owned())
    );
    assert!(ensure_no_extensions(&[]).is_ok());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_candidate_holds_no_secret_and_only_a_template_that_parses() {
    let Some(world) = world().await else { return };
    let candidate = profile_content(&active_profile(&world).await);
    let judged = async |candidate: Object| {
        ensure_candidate_content(&world.ctx, &world.context, &world.project_id, &candidate).await
    };
    judged(candidate.clone()).await.expect("a sound candidate");

    let secret_command = vec![obj! { "name" => "x", "command" => vec!["ghp_x"] }];
    let template = candidate.clone().with("harnessInstructions", "Work on {{ secret_thing }}.");
    let refused = [
        candidate.clone().with("harnessInstructions", "Use -----BEGIN RSA PRIVATE KEY----- here."),
        candidate.clone().with("name", "Uses SK-live"),
        candidate.clone().with("name", "fixture-source-secret"),
        candidate.clone().with("checks", secret_command),
        template.clone().with("instructionsTemplate", true),
    ];
    for candidate in refused {
        let error = judged(candidate.clone()).await.expect_err("a refusal");
        assert_eq!(failure(&error), "invalid_input", "{}", candidate.to_json());
    }
    judged(template.with("instructionsTemplate", false)).await.expect("instructions that are no template");
}

fn step(stage: Stage, contexts: &[&str]) -> WorkflowStep {
    WorkflowStep { context_ids: contexts.iter().map(ToString::to_string).collect(), ..WorkflowStep::new(stage) }
}

#[test]
fn a_boundary_no_step_of_the_stage_is_responsible_for_is_unassigned() {
    let steps =
        vec![step(Stage::Change, &["orders"]), step(Stage::Analysis, &["billing"]), step(Stage::Change, &[])];
    let workflow = Workflow { steps, ..Workflow::default() };
    let covered = ["contexts", "flows", "handoffs", "rules"].map(|part| (part, obj! { "status" => "complete" }));
    let context = |id| obj! { "id" => id, "sourceVerdict" => "stated" };
    let scope = obj! {
        "basis" => "ontology", "coverage" => covered.into_iter().collect::<Object>(),
        "contexts" => ["orders", "billing", "shipping"].map(context),
    };
    let scope: WorkScope = read(&scope.into());
    assert_eq!(unassigned_boundaries(&workflow, Stage::Change, Some(&scope)), ["billing", "shipping"]);
    assert_eq!(unassigned_boundaries(&workflow, Stage::Decision, Some(&scope)), Vec::<String>::new());
    assert_eq!(unassigned_boundaries(&workflow, Stage::Change, None), Vec::<String>::new());
}

/// A workflow that rests on a baseline at the version `x`.
fn resting_on(baseline_id: &str) -> Workflow {
    let baseline =
        WorkflowReferencesBaseline { id: baseline_id.to_owned(), revision: 1, source_sha: "x".to_owned() };
    Workflow { references: Some(WorkflowReferences { baseline, ..Default::default() }), ..Workflow::default() }
}

/// The decisions of a project, which no check asks before the baseline holds.
struct NoDecisions;

#[async_trait]
impl Approvals for NoDecisions {
    async fn approved_decisions(&self, _: &Ctx, _: &str, _: &[String], _: bool) -> Result<Vec<FrozenDecision>> {
        unreachable!("the approved decisions")
    }

    async fn assert_acyclic_decision(&self, _: &Ctx, _: &str, _: &str, _: &[String]) -> Result<()> {
        unreachable!("a decision's prerequisites")
    }

    async fn invalidate_dependents(&self, _: &Ctx, _: &str, _: &str, _: Option<&str>) -> Result<()> {
        unreachable!("the dependent decisions")
    }

    async fn request_decisions_ready(&self, _: &Ctx, _: &Entry<WorkRequest>) -> Result<bool> {
        unreachable!("a request's decisions")
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn references_to_another_baseline_than_the_projects_do_not_hold() {
    let Some(world) = world().await else { return };
    let (ctx, context, project) = (&world.ctx, &*world.context, &world.project().await.value);
    let bound = resting_on("baseline-gone");
    assert!(stale_workflow_references(ctx, context, project, Some(&bound), "x").await.expect("a judgement"));
    let source = workflow_source(ctx, context, ADMIN, project, Some(&bound)).await;
    assert_eq!(failure(&source.expect_err("a refusal")), "conflict");
    let compatible = ensure_workflow_compatible(ctx, context, &NoDecisions, project, Some(&bound), None).await;
    assert_eq!(failure(&compatible.expect_err("a refusal")), "conflict");

    // A workflow without references needs no evidence.
    let free = Workflow::default();
    assert!(!stale_workflow_references(ctx, context, project, Some(&free), "x").await.expect("a judgement"));
    assert_eq!(workflow_source(ctx, context, ADMIN, project, Some(&free)).await.expect("no source"), None);
    ensure_workflow_compatible(ctx, context, &NoDecisions, project, Some(&free), None)
        .await
        .expect("a free workflow");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_historical_gitlab_connection_is_not_probed() {
    let Some(world) = world().await else { return };
    let mut project = world.project().await.value;
    project.connection.provider = Provider::Gitlab;
    let bound = resting_on("baseline-gone");
    let source = workflow_source(&world.ctx, &world.context, ADMIN, &project, Some(&bound)).await;
    assert_eq!(failure(&source.expect_err("a refusal")), "not_ready");
    assert_eq!(world.provider.repository().probes, 0);
}
