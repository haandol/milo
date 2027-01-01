//! Who starts work of a request whose allowance is used up, and what stays of the work that used it.

use cstore::{Membership, Profile, Project, Run, RunStatus, TaskKind, User, WorkRequest};
use domain::{Code, code_of};
use jsjson::{Object, obj};
use platform::membership_id;
use records::Entry;
use store::Kind;
use work_domain::runs::ReviewWork;

use crate::revisions::CODE_WORK;
use crate::work::Work;

/// Assigns the work's request to a contributor of its project.
async fn assign_to_contributor(work: &Work) {
    let run = work.run().await;
    let new = |id: &str, project_id: &str| {
        obj! { "id" => id, "projectId" => project_id, "revision" => 0, "createdAt" => 1, "updatedAt" => 1 }
    };
    let user = new("contributor", "installation").with("name", "Contributor").with("operator", false);
    work.put::<User>(user.with("enabled", true), 0.0).await;
    let membership = new(&membership_id(&run.project_id, "contributor"), &run.project_id);
    work.put::<Membership>(membership.with("userId", "contributor").with("role", "contributor"), 0.0).await;
    let request = work.record::<WorkRequest>(run.request_id.as_deref().expect("the work's request")).await;
    let assigned = request.object().clone().with("assigneeId", "contributor");
    work.put::<WorkRequest>(assigned, request.value.revision).await;
}

/// Adopts another profile for the project, with these limits.
async fn adopt(work: &Work, limits: Object) {
    let project = work.record::<Project>(&work.run().await.project_id).await;
    let profile = work.record::<Profile>(&project.value.profile_id).await.object().clone();
    work.put::<Profile>(profile.with("id", "another-profile").with("revision", 0).with("limits", limits), 0.0)
        .await;
    let adopted = project.object().clone().with("profileId", "another-profile");
    work.put::<Project>(adopted, project.value.revision).await;
}

async fn started_by(work: &Work, actor_id: &str) -> Result<Entry<Run>, Code> {
    let run = work.run().await;
    let (ctx, request_id) = (&work.world.ctx, run.request_id.as_deref());
    let started =
        work.runs.enqueue(ctx, actor_id, &run.project_id, TaskKind::Change, request_id, ReviewWork::default());
    started.await.map_err(|refusal| code_of(&refusal))
}

/// What the earlier work used and how it failed stays on record beside the new allowance.
#[tokio::test(flavor = "multi_thread")]
async fn only_an_administrator_starts_a_new_allowance_and_only_under_another_adopted_profile() {
    let used_up = |run: &mut Object| {
        run.set("status", "failed").set("stage", "budget_exhausted").set("reason", "budget_exhausted");
        run.set("activeMs", 1_800_000).set("rounds", 3);
    };
    let Some(work) = Work::start(&CODE_WORK, used_up).await else { return };
    assign_to_contributor(&work).await;
    let earlier = work.world.records(&[Kind::Runs]).await;

    assert_eq!(started_by(&work, "admin").await.map(drop), Err(Code::BudgetExhausted));
    adopt(&work, obj! { "activeMs" => 600_000, "rounds" => 2 }).await;
    assert_eq!(started_by(&work, "contributor").await.map(drop), Err(Code::BudgetExhausted));
    assert_eq!(work.world.records(&[Kind::Runs]).await, earlier);

    let next = started_by(&work, "admin").await.expect("the admitted work");
    assert_eq!(next.value.status, RunStatus::Queued);
    assert_eq!(next.value.predecessor_id.as_deref(), Some(&*work.run_id));
    let budget = next.value.budget.expect("an allowance of its own");
    assert_eq!((budget.limits.active_ms, budget.limits.rounds), (600_000.0, 2.0));
    let failed = work.run().await;
    assert_ne!(failed.budget.expect("the used allowance").id, budget.id);
    assert_eq!((failed.status, failed.active_ms, failed.rounds), (RunStatus::Failed, 1_800_000.0, 3.0));
    assert_eq!(failed.reason.as_deref(), Some("budget_exhausted"));
}
