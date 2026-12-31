//! Which returned decision Milo redrafts, and when.

use cstore::{Decision, DecisionRedraft, DecisionStatus, Run, RunKind, RunStatus, WorkRequest};
use jsjson::obj;
use records::Entry;
use requests::{pending_redraft, record_refused_redraft, redraft_target};
use store::atomic;

use crate::reviews::{Scene, returned, scene};
use crate::support::{ACTOR, record};

impl Scene {
    async fn request(&self) -> WorkRequest {
        self.harness.record::<WorkRequest>(&self.decision.value.request_id).await.value
    }

    async fn is_pending(&self, request: &WorkRequest, runs: &[&Run]) -> bool {
        let pending = pending_redraft(&self.harness.ctx, &*self.harness.store, request, runs).await;
        pending.expect("an answer").is_some()
    }

    async fn target(&self, request: &WorkRequest, runs: &[&Run]) -> Option<Entry<Decision>> {
        redraft_target(&self.harness.ctx, &*self.harness.store, request, runs).await.expect("an answer")
    }
}

fn run(status: RunStatus, redraft: Option<DecisionRedraft>) -> Run {
    let run: Run = record(obj! { "kind" => RunKind::Decision.as_str(), "status" => status.as_str() });
    Run { redraft, ..run }
}

/// A redraft is not pending after a run took the return on, whatever became of that run, nor after the limits refused
/// it, but again after the next return. A person may still start one for the same return.
#[tokio::test]
async fn a_redraft_is_pending_once_per_return() {
    let Some(scene) = scene().await else { return };
    let decision = scene.review(ACTOR, returned(&scene.decision, "reject", "Too broad.")).await.expect("a return");
    let now = decision.value.revision;
    let of = |revision: f64| Some(DecisionRedraft { decision_id: decision.value.id.clone(), revision });
    let request = scene.request().await;
    for (name, runs, refused, is_pending) in [
        ("nothing yet", vec![run(RunStatus::Completed, None)], None, true),
        ("a failed redraft of this return", vec![run(RunStatus::Failed, of(now))], None, false),
        ("a redraft of an earlier return", vec![run(RunStatus::Completed, of(now - 2.0))], None, true),
        ("refused for this return", vec![], of(now), false),
        ("refused for an earlier return", vec![], of(now - 2.0), true),
    ] {
        let request = WorkRequest { redraft_refused: refused, ..request.clone() };
        let runs: Vec<&Run> = runs.iter().collect();
        assert_eq!(scene.is_pending(&request, &runs).await, is_pending, "{name}");
        assert!(scene.target(&request, &runs).await.is_some(), "{name}");
    }
}

#[tokio::test]
async fn a_refused_redraft_is_recorded_for_the_pending_return_alone() {
    let Some(scene) = scene().await else { return };
    let refuse = async || {
        let (context, id) = (&*scene.harness.context, scene.decision.value.request_id.as_str());
        let refused = atomic(&*scene.harness.store, &scene.harness.ctx, |ctx| async move {
            record_refused_redraft(&ctx, context, id).await
        });
        refused.await.expect("a recorded refusal");
        scene.request().await
    };
    assert_eq!(refuse().await.redraft_refused, None, "nothing was returned");
    let decision = scene.review(ACTOR, returned(&scene.decision, "reject", "Too broad.")).await.expect("a return");
    let request = refuse().await;
    let Decision { id, revision, .. } = decision.value;
    assert_eq!(request.redraft_refused, Some(DecisionRedraft { decision_id: id, revision }));
    assert!(!scene.is_pending(&request, &[]).await);
    assert_eq!(refuse().await.revision, request.revision, "nothing is pending any more");
}

/// A candidate returned before opinions were recorded is left to a person.
#[tokio::test]
async fn a_candidate_returned_without_an_opinion_is_not_redrafted() {
    let Some(scene) = scene().await else { return };
    let rejected = scene.decision.object().clone().with("status", DecisionStatus::Rejected.as_str());
    scene.harness.put::<Decision>(&rejected).await;
    assert!(scene.target(&scene.request().await, &[]).await.is_none());
}
