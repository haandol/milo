//! A change whose request the ticket holds as it is about to be published: it stays finished and unpublished until the hold
//! ends, and is then published without another round, unless nobody waits for it any more.

use cstore::{Run, RunStatus, WorkRequest, WorkRequestState};
use domain::Code;
use jsjson::{Object, Value};
use ports::{CONDUCTOR_TAKEOVER_MS, StepOutcome};
use runs::ExecutionStep;

use crate::contention::StartedConductors;
use crate::work::{Work, limited_to};

fn assert_unpublished(run: &Run) {
    assert_eq!((run.status, &*run.stage), (RunStatus::Completed, "publication_waiting"));
    assert_eq!(run.result_id, None);
}

/// Ends the hold, as the ticket's return does.
async fn release(work: &Work) {
    let request = work.run().await.request_id.expect("the change's request");
    work.publisher.set_hold(&work.world.ctx, &request, Value::Null).await;
}

/// Changes the change's request, as another process does.
async fn edit_request(work: &Work, change: impl FnOnce(Object) -> Object) {
    let id = work.run().await.request_id.expect("the change's request");
    let request = work.record::<WorkRequest>(&id).await;
    work.put::<WorkRequest>(change(request.object().clone()), request.value.revision).await;
}

/// Gives the change's request a newer input revision in the state.
async fn revise(work: &Work, state: &str) {
    let id = work.run().await.request_id.expect("the change's request");
    let request = work.record::<WorkRequest>(&id).await.object().clone();
    let next = request.with("id", "22222222-2222-4222-8222-222222222222").with("predecessorId", id);
    work.put::<WorkRequest>(next.with("state", state).with("revision", 0), 0.0).await;
}

/// The one conductor a pass starts for the change after its hold, and the change as that conductor's steps leave it.
async fn resumed(work: &Work) -> Run {
    let [next] = &*dispatched(work).await else { panic!("one new conductor") };
    let run = work.conducted_to_its_end(next).await;
    assert_eq!(dispatched(work).await, Vec::<String>::new(), "{}", run.stage);
    run
}

/// A dispatcher pass after the change's conductor, if it still has one, surely ended. Answers the conductors it started.
async fn dispatched(work: &Work) -> Vec<String> {
    let taken_over = work.world.context.now() - CONDUCTOR_TAKEOVER_MS - 1;
    work.edit(|run| {
        if let Some(conductor) = run.object("conductor").cloned() {
            run.set("conductor", conductor.with("ended", true).with("since", taken_over));
        }
    })
    .await;
    let conductors = StartedConductors::default();
    work.runs.dispatch(&work.world.ctx, &conductors, None).await.expect("the pass");
    conductors.started()
}

#[tokio::test(flavor = "multi_thread")]
async fn a_change_whose_request_is_held_is_published_by_a_new_conductor_once_the_hold_ended() {
    let Some(work) = Work::change(|_| ()).await else { return };
    work.publisher.hold_next();
    assert_unpublished(&work.conducted_to_its_end("conductor").await);

    // Passes start nothing for it while the hold lasts, and a step that comes all the same publishes nothing.
    assert_eq!(dispatched(&work).await, Vec::<String>::new());
    assert_eq!(work.advance("conductor", 20_000).await, StepOutcome::End);
    assert_unpublished(&work.run().await);

    release(&work).await;
    let published = resumed(&work).await;
    assert_eq!((published.status, published.result_id.as_deref()), (RunStatus::Completed, Some("pull-1")));
    assert_eq!((work.runner.started(), work.publisher.published()), (3, 1));
}

/// No conductor steps for the work of a process that executes it itself: its own passes publish the change.
#[tokio::test(flavor = "multi_thread")]
async fn a_change_whose_request_is_held_is_published_by_a_resident_controllers_first_pass_after_the_hold() {
    let unconducted = |run: &mut Object| {
        run.set("conductor", Value::Null);
    };
    let Some(work) = Work::change(unconducted).await else { return };
    work.publisher.hold_next();
    work.runs.spawn(&work.run_id, ExecutionStep::default());
    work.runs.idle(&work.world.ctx).await.expect("the end of the work");
    assert_unpublished(&work.run().await);
    assert_unpublished(&work.pass().await);

    release(&work).await;
    // Another process does as much, since nothing but the records tells of the change.
    let restarted = work.another_service();
    for _ in 0..2 {
        restarted.tick(&work.world.ctx).await.expect("the pass");
        restarted.idle(&work.world.ctx).await.expect("the end of the work");
    }
    assert_eq!(work.run().await.result_id.as_deref(), Some("pull-1"));
    assert_eq!((work.runner.started(), work.publisher.published()), (3, 1));
}

/// Failed work whose last round was accepted is published as a draft; a hold only puts that off.
#[tokio::test(flavor = "multi_thread")]
async fn the_draft_of_a_failed_change_whose_request_is_held_is_published_once_the_hold_ended() {
    // The plan uses 2 tokens, so the build is the last work.
    let Some(work) = Work::change(limited_to(&[("tokens", 3.0)])).await else { return };
    work.publisher.hold_next();
    let held = work.conducted_to_its_end("conductor").await;
    assert_eq!((held.status, &*held.stage), (RunStatus::Failed, "publication_waiting"));
    assert!(held.reason.is_some(), "why its work ended");
    assert_eq!(dispatched(&work).await, Vec::<String>::new());

    release(&work).await;
    let published = resumed(&work).await;
    assert_eq!((&*published.stage, published.result_id.as_deref()), ("draft_published", Some("pull-1")));
    assert_eq!((work.runner.started(), work.publisher.published()), (2, 1));
}

/// The record of other failed work does not tell whether its last round was accepted, so no pass publishes it.
#[tokio::test(flavor = "multi_thread")]
async fn a_failed_change_no_hold_kept_back_is_published_by_no_pass() {
    let Some(work) = Work::change(limited_to(&[("tokens", 3.0)])).await else { return };
    work.publisher.hold_next();
    work.conducted_to_its_end("conductor").await;
    release(&work).await;
    work.edit(|run| {
        run.set("stage", "model_output_rejected");
    })
    .await;
    assert_eq!(dispatched(&work).await, Vec::<String>::new());
    assert_eq!(work.publisher.published(), 0);
}

/// The change of a request with the allowance of tokens, finished and held back. The plan uses 2 tokens, so an allowance of 3
/// leaves the build as the last work, and the change failed.
async fn held_back(tokens: f64) -> Option<Work> {
    let work = Work::change(limited_to(&[("tokens", tokens)])).await?;
    work.publisher.hold_next();
    assert_eq!(&*work.conducted_to_its_end("conductor").await.stage, "publication_waiting");
    Some(work)
}

/// The ticket was closed, or its new review found no change needed, while the change waited: the change ends unpublished
/// rather than wait for ever, since waiting work keeps that of the ticket's return from starting.
#[tokio::test(flavor = "multi_thread")]
async fn a_held_change_of_a_request_that_wants_none_any_more_ends_unpublished() {
    for (tokens, status) in [(1_000.0, RunStatus::Cancelled), (3.0, RunStatus::Failed)] {
        for newer in [None, Some("no_change"), Some("cancelled")] {
            let Some(work) = held_back(tokens).await else { return };
            // The hold stays on the request, and keeps nothing back.
            match newer {
                Some(state) => revise(&work, state).await,
                None => edit_request(&work, |request| request.with("state", "cancelled")).await,
            }
            let ended = resumed(&work).await;
            assert_eq!((ended.status, &*ended.stage), (status, "cancelled"), "{newer:?}");
            assert_eq!((ended.reason.as_deref(), ended.result_id), (Some("cancelled"), None));
            assert_eq!(work.publisher.published(), 0);
        }
    }
}

/// A newer input revision that still wants a change updates the pull request of the earlier one, and may have no allowance
/// left to make another.
#[tokio::test(flavor = "multi_thread")]
async fn a_held_change_whose_request_was_replaced_is_published_once_the_hold_ended() {
    for tokens in [1_000.0, 3.0] {
        let Some(work) = held_back(tokens).await else { return };
        revise(&work, "received").await;
        assert_eq!(dispatched(&work).await, Vec::<String>::new(), "the hold lasts");
        release(&work).await;
        assert_eq!(resumed(&work).await.result_id.as_deref(), Some("pull-1"));
        assert_eq!(work.publisher.published(), 1);
    }
}

/// What an earlier revision's change rests on is never confirmed again, so once that no longer holds, the change ends and
/// keeps no work of the newer revision from starting. Any other refusal may pass, and leaves it to a person.
#[tokio::test(flavor = "multi_thread")]
async fn a_refused_change_whose_request_was_replaced_ends_once_it_can_never_be_published() {
    let refusals = [
        (Code::Conflict, RunStatus::Cancelled, "superseded"),
        (Code::NotReady, RunStatus::AwaitingExternal, "publication_waiting"),
        (Code::OutcomeUnknown, RunStatus::AwaitingExternal, "publication_waiting"),
    ];
    for (code, status, stage) in refusals {
        let Some(work) = held_back(1_000.0).await else { return };
        release(&work).await;
        revise(&work, "received").await;
        work.publisher.refuse(code);
        let run = resumed(&work).await;
        assert_eq!((run.status, &*run.stage), (status, stage), "{code:?}");
        let request = work.record::<WorkRequest>(run.request_id.as_deref().unwrap()).await;
        assert_eq!(request.value.state, WorkRequestState::Ready, "nobody confirms a replaced request");
    }
}

/// A write that may have been made is only settled by reading it back, whoever waits for the change.
#[tokio::test(flavor = "multi_thread")]
async fn a_cancelled_requests_change_whose_publication_may_have_been_made_waits_for_its_outcome() {
    let Some(work) = Work::change(|_| ()).await else { return };
    work.publisher.hold_next();
    work.conducted_to_its_end("conductor").await;
    edit_request(&work, |request| request.with("state", "cancelled")).await;
    work.publisher.refuse(Code::OutcomeUnknown);
    let run = resumed(&work).await;
    assert_eq!((run.status, &*run.stage), (RunStatus::AwaitingExternal, "publication_waiting"));
    assert_eq!(run.reason.as_deref(), Some("outcome_unknown"));
}

/// A resumed run may end with the very changes its pull request holds already, which the delivery only reads back.
#[tokio::test(flavor = "multi_thread")]
async fn a_change_that_is_on_its_pull_request_already_is_not_published_again_by_later_passes() {
    let Some(work) = Work::change(|run| {
        run.set("resultId", "pull-0");
    })
    .await
    else {
        return;
    };
    let run = work.conducted_to_its_end("conductor").await;
    assert_eq!((run.status, run.result_id.as_deref()), (RunStatus::Completed, Some("pull-0")));
    assert_eq!(dispatched(&work).await, Vec::<String>::new());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_failure_after_the_publication_was_recorded_leaves_the_run_published() {
    let Some(work) = Work::change(|_| ()).await else { return };
    work.publisher.fail_late();
    let run = work.conducted_to_its_end("conductor").await;
    assert_eq!((run.status, &*run.stage), (RunStatus::Completed, "published"));
    assert_eq!(run.result_id.as_deref(), Some("pull-1"));
}
