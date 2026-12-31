//! The redraft of a decision that a person returned with an opinion.

use std::sync::LazyLock;

use cstore::{Decision, RunKind, RunStatus};
use domain::run_ended;
use jsjson::{Object, Value, obj};
use runs::ExecutionStep;
use store::Kind;

use crate::recording::{Call, RECORDING};
use crate::work::Work;

/// The first recorded execution of a decision run whose request has one decision.
static DECISION: LazyLock<Call> = LazyLock::new(|| {
    RECORDING.first(|call| {
        let Call { case, .. } = call;
        case.call == "execute"
            && case.failure.is_none()
            && RECORDING.fixture.records(case.before).of(Kind::Decisions).count() == 1
            && RECORDING.run(call, case.before).is_some_and(|run| {
                run.kind == RunKind::Decision && run.status == RunStatus::Running && run.decision_ids.len() == 1
            })
    })
});

/// The run, as the redraft of its decision that was returned with an opinion and then changed by `edit`; it has done its work.
async fn redrafted(edit: impl FnOnce(&mut Object)) -> Option<Work> {
    let work = Work::start(&DECISION, |_| ()).await?;
    let returned = work.record::<Decision>(&work.run().await.decision_ids[0]).await;
    let revision = returned.value.revision;
    let mut decision = returned.object().clone();
    decision.set("status", "rejected");
    decision.set("approvedBy", Value::Null);
    let opinion = obj! {
        "action" => "reject", "body" => "Name the roles.", "actorId" => "admin", "at" => 1, "revision" => revision,
    };
    decision.set("opinion", opinion);
    edit(&mut decision);
    let redraft = obj! { "decisionId" => decision.text("id"), "revision" => revision + 1.0 };
    work.put::<Decision>(decision, revision).await;
    work.edit(|run| {
        run.set("redraft", redraft);
    })
    .await;
    work.runner.open();
    work.runs.spawn(&work.run_id, ExecutionStep::default());
    work.runs.idle(&work.world.ctx).await.unwrap();
    Some(work)
}

/// The returned candidate is among the decisions and the opinion is data beside them; the run the runtime gets stays as it
/// was.
#[tokio::test(flavor = "multi_thread")]
async fn a_redrafts_work_receives_the_returned_candidate_and_the_opinion() {
    let Some(work) = redrafted(|_| ()).await else { return };
    let [input] = &*work.runner.inputs() else { panic!("one execution") };
    let returned = input.object("returnedDecision").expect("the returned decision");
    assert_eq!((&*returned.text("action"), &*returned.text("opinion")), ("reject", "Name the roles."));
    let decisions = input.array("decisions").expect("the decisions");
    let owners = decisions.iter().map(|decision| {
        let scope = decision.as_object().and_then(|decision| decision.object("scope"));
        scope.and_then(|scope| scope.object("owner")).map(|owner| owner.text("path"))
    });
    assert!(owners.flatten().any(|path| path == returned.text("ownerPath")));
    assert!(!input.object("run").expect("the run").has("redraft"));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_redraft_of_a_candidate_decided_meanwhile_starts_no_work() {
    let decided = |decision: &mut Object| {
        decision.set("status", "approved");
        decision.set("approvedBy", "admin");
    };
    let Some(work) = redrafted(decided).await else { return };
    let run = work.run().await;
    assert_eq!(work.runner.started(), 0);
    assert!(run_ended(run.status) && run.status != RunStatus::Completed, "{:?} in {}", run.status, run.stage);
}
