//! A request's next input revision, whose code work follows that of the earlier one.

use std::sync::LazyLock;

use cstore::{Operation, Run, RunKind, RunStatus, TaskKind, WorkRequest};
use domain::{Code, code_of};
use jsjson::{Value, obj};
use records::Entry;
use store::Kind;
use work_domain::runs::ReviewWork;

use crate::recording::{Call, RECORDING};
use crate::work::Work;

const REVISED: &str = "22222222-2222-4222-8222-222222222222";

/// The first recorded execution of a ready request's code work that made no decision.
pub static CODE_WORK: LazyLock<Call> = LazyLock::new(|| {
    RECORDING.first(|call| {
        let case = &call.case;
        let probes = || case.source.iter().any(|asked| asked.operation == "probe" && asked.failure.is_none());
        let is_ready = |run: Run| {
            let records = RECORDING.fixture.records(case.before);
            let request = run.request_id.and_then(|id| records.json(Kind::Requests, &id)).map(jsjson::parse);
            let request = request.and_then(Result::ok);
            request.is_some_and(|request| request.member("state").as_js().is_some_and(|state| state == "ready"))
        };
        case.call == "execute"
            && probes()
            && RECORDING
                .run(call, case.before)
                .is_some_and(|run| run.kind == RunKind::Change && run.decision_ids.is_empty() && is_ready(run))
    })
});

/// The code work, now in the status and stage, of a request that has a next input revision with the same content.
async fn revised(status: RunStatus, stage: &str) -> Option<Work> {
    let work = Work::start(&CODE_WORK, |run| {
        run.set("status", status.as_str());
        run.set("stage", stage);
    })
    .await?;
    let request_id = work.run().await.request_id.expect("the work's request");
    let request = work.record::<WorkRequest>(&request_id).await.object().clone();
    let next = request.with("id", REVISED).with("predecessorId", request_id).with("revision", 0);
    work.put::<WorkRequest>(next, 0.0).await;
    Some(work)
}

/// Admits the code work of the next input revision.
async fn admitted(work: &Work) -> base::Result<Entry<Run>> {
    let run = work.run().await;
    let review = ReviewWork::default();
    let (runs, ctx) = (&work.runs, &work.world.ctx);
    runs.enqueue(ctx, &run.actor_id, &run.project_id, TaskKind::Change, Some(REVISED), review).await
}

/// The returned work could never go on for a replaced revision; the work of the next one continues its allowance.
#[tokio::test(flavor = "multi_thread")]
async fn the_next_input_revision_replaces_work_that_waits_for_a_person() {
    let Some(work) = revised(RunStatus::AwaitingUser, "scope_review").await else { return };
    let next = admitted(&work).await.expect("the admitted work");
    assert_ne!(next.value.id, work.run_id);
    assert_eq!(next.value.status, RunStatus::Queued);
    assert_eq!(next.value.predecessor_id.as_deref(), Some(&*work.run_id));

    let ended = work.stored().await;
    assert_eq!(ended.value.status, RunStatus::Cancelled);
    assert!(ended.value.reason.as_deref().is_some_and(|reason| !reason.is_empty()));
    assert_eq!(next.object().member("budget"), ended.object().member("budget"));
}

#[tokio::test(flavor = "multi_thread")]
async fn the_next_input_revision_waits_for_work_that_still_executes() {
    let Some(work) = revised(RunStatus::Running, "building").await else { return };
    let before = work.stored().await.object().to_json();
    let refusal = admitted(&work).await.map(|_| ()).unwrap_err();
    assert_eq!(code_of(&refusal), Code::NotReady);
    assert_eq!(work.stored().await.object().to_json(), before);
}

/// Nobody can publish the change of a closed ticket's request any more, so it does not keep the work of the ticket's return
/// from starting; one that may still be published, or already is, does.
#[tokio::test(flavor = "multi_thread")]
async fn the_next_input_revision_replaces_a_stopped_change_that_waits_for_its_publication() {
    let cases = [
        (true, None, Ok(RunStatus::Queued)),
        (true, Some("failed"), Ok(RunStatus::Queued)),
        (true, Some("unknown"), Err(Code::OutcomeUnknown)),
        (true, Some("sent"), Err(Code::OutcomeUnknown)),
        (false, None, Err(Code::NotReady)),
    ];
    for (is_stopped, receipt, expected) in cases {
        let Some(work) = revised(RunStatus::AwaitingExternal, "publication_waiting").await else { return };
        let run = work.edit(|run| {
            run.set("cancelRequested", is_stopped);
        });
        let run = run.await;
        if let Some(state) = receipt {
            let receipt = obj! {
                "id" => "receipt", "projectId" => run.project_id, "revision" => 0, "createdAt" => 1, "updatedAt" => 1,
                "key" => "publication", "kind" => "publish", "actorId" => run.actor_id, "targetId" => run.id,
                "state" => state, "fingerprint" => "changes", "result" => Value::Null, "transmissionStarted" => true,
                "settlement" => Value::Null, "intent" => Value::Null,
            };
            work.put::<Operation>(receipt, 0.0).await;
        }
        let next = admitted(&work).await.map(|next| next.value.status).map_err(|refusal| code_of(&refusal));
        assert_eq!(next, expected, "stopped: {is_stopped}, receipt: {receipt:?}");
        let status = if next.is_ok() { RunStatus::Cancelled } else { RunStatus::AwaitingExternal };
        assert_eq!(work.run().await.status, status);
    }
}
