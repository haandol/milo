//! What a period records of the improvements before it, and how Milo ends a batch that nothing can publish any more.

use std::sync::Arc;

use async_trait::async_trait;
use base::Result;
use cstore::{
    Cause, EvaluationCase, Evolution, PatternPeriod, PatternPeriodOutcome, Review, ReviewKind, ReviewStatus, Run,
    RunKind, RunStatus, TaskKind,
};
use ctx::Ctx;
use factory_loop_domain::improvement_of;
use jsjson::Value;
use loop_records::{ReviewWork, Runs};
use records::{Entry, listed, required};
use replaytest::{Case, World};
use store::{Kind, Store};

use crate::recording::RECORDING;
use crate::review_rules::with_decision_basis;
use crate::runs::RecordedHooks;
use crate::services::Services;
use crate::support::{all, save};

/// The requests whose work ran under the activated definition, in UTF-16 order.
const LATER_REQUESTS: [&str; 2] = ["8ab297e5-f839-4dda-945c-4770288f8092", "b97dd948-ddd1-4c31-a325-0a25c352ae95"];

/// A runs service that queues every review it is asked for, answering with a review run of the store.
struct QueuesReviews(Arc<Store>);

#[async_trait]
impl Runs for QueuesReviews {
    async fn enqueue(
        &self,
        ctx: &Ctx,
        _: &str,
        project_id: &str,
        kind: TaskKind,
        _: Option<&str>,
        review: ReviewWork,
    ) -> Result<Entry<Run>> {
        assert_eq!(kind, TaskKind::Review);
        let runs = listed::<Run>(ctx, &*self.0, Some(project_id)).await?;
        let run = runs.iter().find(|run| run.value.kind == RunKind::Review).expect("a review run");
        Entry::read(run.object().clone().with("reviewId", review.review_id).to_json().into())
    }

    async fn cancel(&self, _: &Ctx, _: &str, _: &str, run_id: &str, _: f64) -> Result<Entry<Run>> {
        panic!("a period cancels no run: {run_id}")
    }
}

/// A project whose batch is active and whose period still evaluates, every review of it done: the work under the activated
/// definition met `cause`. None skips the test.
async fn evaluated_period(cause: Cause) -> Option<(World, Services)> {
    let calls = &RECORDING.calls;
    let is_recurrence = |case: &&Case| {
        case.test.contains("proposes the replaced profile once a cause recurs in two different requests")
    };
    let last = calls.cases.iter().rfind(is_recurrence).expect("a recorded recurrence");
    let case = Case { before: last.after, source: Vec::new(), ..last.clone() };
    let world = World::start(calls, &case, with_decision_basis).await?;
    for run in all::<Run>(&world).await {
        if run.value.kind == RunKind::Review && run.value.status == RunStatus::Queued {
            save(&world, Kind::Runs, &run.object().clone().with("status", "completed")).await;
        }
    }
    let reviews = all::<Review>(&world).await;
    let assessed = reviews
        .iter()
        .find(|review| review.value.kind == ReviewKind::Session && review.value.status == ReviewStatus::Completed);
    let assessment = assessed.expect("a completed review").object().object("assessment").expect("an assessment");
    for review in reviews.iter().filter(|review| review.value.kind != ReviewKind::Pattern) {
        let is_later = review.value.request_id.as_deref().is_some_and(|id| LATER_REQUESTS.contains(&id));
        let mut assessment = assessment.clone();
        for finding in assessment.get_mut("findings").and_then(Value::as_array_mut).expect("findings") {
            let cause = if is_later { cause } else { Cause::InstructionIgnored };
            finding.as_object_mut().expect("a finding").set("cause", cause.as_str());
        }
        let done = review.object().clone().with("status", "completed").with("assessment", assessment);
        save(&world, Kind::Reviews, &done).await;
    }
    let delivery = Arc::new(RecordedHooks::new(Vec::new(), world.store.clone()));
    let services = Services::of(&world, Arc::new(QueuesReviews(world.store.clone())), delivery, Vec::new());
    Some((world, services))
}

async fn the_period(world: &World) -> Entry<PatternPeriod> {
    let mut periods = all::<PatternPeriod>(world).await;
    assert_eq!(periods.len(), 1, "periods");
    periods.remove(0)
}

/// Both requests that ran under the activated definition met its point's cause again, so the period proposes the profile
/// the batch replaced. The cause goes into one pattern review.
#[tokio::test]
async fn a_cause_that_recurs_in_two_requests_proposes_the_replaced_profile_and_is_reviewed_again() {
    let Some((world, services)) = evaluated_period(Cause::InstructionIgnored).await else { return };
    services.periods.due(&world.ctx).await.expect("a control pass");

    let period = the_period(&world).await;
    let bundle = &all::<Evolution>(&world).await[0].value;
    let recurrences = period.object().array("recurrences").expect("recurrences");
    assert_eq!(recurrences.len(), 1, "one batch was activated");
    let recurrence = &recurrences[0];
    assert_eq!(recurrence.member("evolutionId"), &Value::from(&bundle.id));
    assert_eq!(recurrence.member("state"), &Value::from("adopted"));
    let points = recurrence.member("points").as_array().expect("points");
    assert_eq!(points.len(), 1);
    assert_eq!(points[0].member("requestIds"), &Value::from(&LATER_REQUESTS[..]));
    assert_eq!(recurrence.member("rollbackProfileId"), &Value::from(&bundle.before.profile_id));

    assert_eq!(period.value.outcome, PatternPeriodOutcome::Started);
    let reviews = all::<Review>(&world).await;
    let started = reviews.iter().find(|review| Some(&review.value.id) == period.value.review_id.as_ref());
    assert_eq!(started.expect("the period's review").value.kind, ReviewKind::Pattern);
}

/// No request met the point's cause again under the activated definition. The findings that call an evaluation inaccurate
/// go to the review of the evaluation cases, once.
#[tokio::test]
async fn an_inaccurate_evaluation_is_sent_once_with_the_cases_of_its_request() {
    let Some((world, services)) = evaluated_period(Cause::EvaluationInaccurate).await else { return };
    services.periods.due(&world.ctx).await.expect("a control pass");

    let period = the_period(&world).await.value;
    let recurrences = period.recurrences.expect("recurrences");
    assert!(recurrences[0].points[0].request_ids.is_empty() && recurrences[0].rollback_profile_id.is_none());
    let sent = period.evaluation_reviews.expect("evaluation reviews");
    let requests = |id: &str| sent.iter().filter(|review| review.request_id == id).count();
    assert!(LATER_REQUESTS.iter().all(|id| requests(id) > 0), "every such finding is sent");
    let cases = all::<EvaluationCase>(&world).await;
    for review in &sent {
        let of_request = cases.iter().filter(|case| case.value.request_id == review.request_id);
        let of_request: Vec<&String> = of_request.map(|case| &case.value.id).collect();
        assert!(
            !of_request.is_empty() && review.case_ids.iter().eq(of_request),
            "the cases of {}",
            review.request_id
        );
    }

    let next = services.periods.start(&world.ctx, "admin", &period.project_id, &Value::Undefined).await;
    let next = next.expect("the next period");
    assert_eq!(next.value.evaluation_reviews.expect("evaluation reviews").len(), 0, "sent again");
}

/// Two control passes may open the same batch at once: it is one run, and its queueing is audited once.
#[tokio::test]
async fn a_batch_opened_twice_at_once_is_queued_and_audited_once() {
    let calls = &RECORDING.calls;
    let is_queued = |records: &str| records.contains("improvement.queued");
    let opens = |case: &&Case| {
        case.call == "startPending"
            && case.audits().is_some_and(|audits| audits.iter().any(|entry| is_queued(entry)))
    };
    let mut case = calls.cases.iter().find(opens).expect("an opened batch").clone();
    case.source.extend(case.source.clone());
    let Some(world) = World::start(calls, &case, with_decision_basis).await else { return };
    let improvements = Services::alone(&world).improvements;
    let project_id = &case.args.text("projectId");
    let (ctx, start) = (&world.ctx, || improvements.start_pending(&world.ctx, project_id));
    let (one, other) = tokio::join!(start(), start());
    let (one, other) = (one.expect("a control pass"), other.expect("another one"));
    assert_eq!(one.expect("the batch").raw(), other.expect("the same batch").raw());
    let batches = listed::<Run>(ctx, &*world.store, Some(project_id)).await.expect("the runs");
    assert_eq!(batches.iter().filter(|run| improvement_of(&run.value).is_some()).count(), 1);
    let audits = world.audits().await;
    assert_eq!(audits.iter().filter(|entry| is_queued(entry)).count(), 1, "{audits:?}");
}

/// A batch keeps the basis it started from; once the project's moved, its refused publication can never be admitted.
#[tokio::test]
async fn milo_ends_a_batch_whose_basis_moved_when_its_publication_is_refused() {
    let calls = &RECORDING.calls;
    let refused = "publishes a draft whose first publications were refused on a later control pass (startPending)";
    // The first call opened the batch.
    let case = calls.find(refused, "startPending", 1);
    let Some(world) = World::start(calls, case, with_decision_basis).await else { return };
    let runs = all::<Run>(&world).await;
    let batch = runs.iter().find(|run| improvement_of(&run.value).is_some()).expect("a batch");
    save(&world, Kind::Runs, &batch.object().clone().with("basis", "moved since")).await;
    let hooks = Arc::new(RecordedHooks::new(RECORDING.taken(case).hook_calls, world.store.clone()));
    let services = Services::of(&world, hooks.clone(), hooks.clone(), Vec::new());

    let project_id = &batch.value.project_id;
    services.improvements.start_pending(&world.ctx, project_id).await.expect("a control pass");

    hooks.assert_all_made();
    let run = required::<Run>(&world.ctx, &*world.store, &batch.value.id).await.expect("the batch").value;
    let ended = run.improvement.and_then(|batch| batch.ended).expect("the end of the batch");
    assert_eq!(ended.actor_id, None, "Milo ended it");
    assert!(ended.reason.starts_with("기준선이 바뀌어"), "{}", ended.reason);
    let audit = format!("{project_id} system improvement.ended {} {}", batch.value.id, world.time.now());
    assert!(world.audits().await.contains(&audit), "the end is audited");
}
