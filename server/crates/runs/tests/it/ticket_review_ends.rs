//! How the analysis that reviews a ticket ends when it leaves only what Milo itself has to resolve.

use std::sync::LazyLock;

use cstore::{Baseline, RunKind, RunStatus, TicketReview, WorkRequest, WorkRequestState};
use domain::Code;
use jsjson::{Object, Value};
use requests::retried_review;
use runs::ExecutionStep;
use store::Kind;
use workscope::ticket::{EVIDENCE_UNVERIFIED, FIXED_INPUTS_CHANGED};

use crate::recording::{Call, RECORDING};
use crate::work::Work;

/// How long the model works, in milliseconds.
const WORKED_MS: i64 = 60_000;

/// The first recorded execution of an analysis that passed the review of its ticket, which had none before.
static REVIEW: LazyLock<Call> = LazyLock::new(|| {
    RECORDING.first(|call| {
        let case = &call.case;
        let is_analysis = || RECORDING.run(call, case.before).is_some_and(|run| run.kind == RunKind::Analysis);
        let earlier = || RECORDING.fixture.records(case.before).objects(Kind::TicketReviews);
        case.call == "execute" && is_analysis() && earlier().is_empty() && passed_review(call).is_some()
    })
});

/// The verdict the recorded execution left.
fn passed_review(call: &Call) -> Option<Object> {
    let reviews = RECORDING.fixture.records(call.case.after).objects(Kind::TicketReviews);
    reviews.into_iter().find(|review| review.text("runId") == call.args.run_id && review.text("status") == "passed")
}

/// Executes the review to its end, with `change` made once its model work began.
async fn reviewed(work: &Work, change: impl AsyncFnOnce()) {
    work.runs.spawn(&work.run_id, ExecutionStep::default());
    work.runner.called(1).await;
    change().await;
    work.world.time.set(work.world.time.now() + WORKED_MS);
    work.runner.open();
    work.runs.idle(&work.world.ctx).await.expect("the end of the work");
}

/// Requires that the run failed, to be tried again, and spent its time of the request's allowance, and that the request
/// still waits for an analysis, with the verdicts it had.
async fn assert_undecided(work: &Work, verdicts: &[TicketReview]) {
    let run = work.run().await;
    assert_eq!(run.status, RunStatus::Failed);
    assert!(run.active_ms >= WORKED_MS as f64, "{}", run.active_ms);
    assert!(retried_review(&run), "{}", run.stage);
    let request = work.record::<WorkRequest>(run.request_id.as_deref().expect("the run's request")).await.value;
    assert_eq!((request.state, request.analysis), (WorkRequestState::Received, None));
    let (ctx, store) = (&work.world.ctx, &*work.world.store);
    let recorded = records::listed::<TicketReview>(ctx, store, Some(&run.project_id)).await.expect("the reviews");
    assert_eq!(recorded.into_iter().map(|review| review.value).collect::<Vec<_>>(), verdicts);
}

/// The model cites words the fixed source does not have. Also when the same content passed before, its verdict stands.
#[tokio::test(flavor = "multi_thread")]
async fn a_review_left_with_only_milos_causes_fails_naming_them() {
    for is_passed_before in [false, true] {
        let Some(work) = Work::start(&REVIEW, |_| ()).await else { return };
        let mut verdicts = Vec::new();
        if is_passed_before {
            let passed = passed_review(&REVIEW).expect("the recorded verdict").with("revision", 0);
            verdicts.push(work.put::<TicketReview>(passed, 0.0).await);
        }
        let mut result = work.runner.results().swap_remove(0);
        let analysis = result.as_object_mut().and_then(|result| result.object_mut("candidate"));
        let analysis = analysis.and_then(|candidate| candidate.object_mut("analysis")).expect("the analysis");
        let evidence = analysis.get_mut("evidence").and_then(Value::as_array_mut).expect("the evidence");
        evidence[0].as_object_mut().expect("a citation").set("quote", "Anyone may read orders.");
        work.runner.set_results(vec![result]);

        reviewed(&work, async || ()).await;
        assert_undecided(&work, &verdicts).await;
        let run = work.run().await;
        assert_eq!(run.stage, "review_unverified");
        let reason = run.reason.expect("the run's reason");
        assert!(reason.contains(EVIDENCE_UNVERIFIED), "{reason}");
    }
}

/// The source moved while the model worked. The answer is refused before it is judged, or for that cause alone.
#[tokio::test(flavor = "multi_thread")]
async fn a_review_whose_fixed_input_changed_meanwhile_reaches_no_verdict() {
    let Some(work) = Work::start(&REVIEW, |_| ()).await else { return };
    let baseline_id = work.run().await.baseline_id.expect("the run's baseline");
    reviewed(&work, async || {
        let baseline = work.record::<Baseline>(&baseline_id).await;
        let moved = baseline.object().clone().with("adoptedSha", "0".repeat(40));
        work.put::<Baseline>(moved, baseline.value.revision).await;
    })
    .await;
    assert_undecided(&work, &[]).await;
    let reason = work.run().await.reason.expect("the run's reason");
    assert!(reason == Code::Conflict.as_str() || reason.contains(FIXED_INPUTS_CHANGED), "{reason}");
}
