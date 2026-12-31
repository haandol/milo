//! Writes whose answer was lost, and work whose end could not be confirmed: scheduled passes read them back and send
//! nothing again.

use std::sync::{Arc, Mutex, PoisonError};

use control_testkit::{assert_holds, on_paused_clock, read, text_at};
use cstore::{RemotePull, RemotePullState};
use domain::{Code, fail};
use jsjson::{Object, Value};
use ports::Observation;
use store::Kind;

use crate::provider::base_sha;
use crate::scenario::Scenario;

/// The recorded test of a delivered change whose target moved, and whose integration commit's answer and first read were
/// lost although the provider has it, with the id of the commit's receipt.
async fn lost_integration(test: &str) -> Option<(Scenario, String)> {
    let scenario = Scenario::at(test).await?;
    let receipt = scenario.one(Kind::Operations, |receipt| receipt.text("kind") == "integrate").await;
    assert_holds(&receipt, &[("state", "unknown".into()), ("transmissionStarted", true.into())]);
    Some((scenario, receipt.text("id")))
}

/// Shows the pull request with the integration commit on its branch, as the recorded provider did, and answers its id: its
/// parents are the head Milo delivered and the target that moved.
fn show_integrated(scenario: &Scenario, delivered: &str) -> String {
    let shown = scenario.case.asked("source", "findPull").find_map(|asked| asked.answered());
    let shown: RemotePull = read(shown.expect("a recorded read of the pull request").clone());
    let (head, target) = (shown.head_sha.clone(), shown.base_sha.clone());
    assert_ne!(head, delivered);
    scenario.show(|pull| *pull = shown);
    scenario.provider.set_parents(&target, vec![base_sha()]);
    scenario.provider.set_parents(&head, vec![delivered.to_owned(), target]);
    head
}

async fn assert_receipt(scenario: &Scenario, id: &str, state: &str) {
    assert_eq!(scenario.record(Kind::Operations, id).await.text("state"), state);
}

#[test]
fn a_lost_integration_commit_is_read_back_and_recorded() {
    on_paused_clock(async || {
        for status in ["active", "paused"] {
            let test = format!("is read back by the scheduled passes of its {status} project and recorded");
            let Some((scenario, receipt)) = lost_integration(&test).await else { return };
            let project = || scenario.record(Kind::Projects, &scenario.project_id);
            assert_eq!(project().await.text("status"), status);
            let delivered = scenario.pull().await.text("publishedHeadSha");
            let landed = show_integrated(&scenario, &delivered);
            let moment = scenario.moment();
            scenario.passes(5).await;
            assert_receipt(&scenario, &receipt, "confirmed").await;
            assert_eq!(scenario.pull().await.text("publishedHeadSha"), landed);
            assert_eq!(scenario.asked_since(&moment, "publish"), 0);
            assert_eq!(project().await.text("status"), status);
        }
    });
}

#[test]
fn a_lost_integration_commit_stays_unclear_while_it_cannot_be_read() {
    on_paused_clock(async || {
        let test = "keeps its receipt unclear, sending nothing, while each read fails";
        let Some((scenario, receipt)) = lost_integration(test).await else { return };
        assert_eq!(scenario.record(Kind::Projects, &scenario.project_id).await.text("status"), "paused");
        for operation in ["pull", "findPull"] {
            scenario.source.on(operation).set(|_| fail(Code::ProviderUnavailable));
        }
        let moment = scenario.moment();
        scenario.passes(3).await;
        // Only a read-back looks for the commit by its branch.
        assert!(scenario.asked_since(&moment, "findPull") >= 3);
        assert_receipt(&scenario, &receipt, "unknown").await;
        assert_eq!(scenario.asked_since(&moment, "publish"), 0);
    });
}

/// The recorded test of cancelled code work that no conductor could follow to its end, with its run's id and the runs that
/// the runner was asked to observe, each of which it answers with `observation`.
async fn unconfirmed(test: &str, observation: Observation) -> Option<(Scenario, String, Arc<Mutex<Vec<String>>>)> {
    let scenario = Scenario::at(test).await?;
    let run = scenario.one(Kind::Runs, |run| run.text("status") == "unknown").await;
    assert_eq!(run.text("stage"), "termination_unknown");
    let observed = Arc::<Mutex<Vec<String>>>::default();
    let observing = observed.clone();
    scenario.runner.observed.set(move |run_id| {
        observing.lock().unwrap_or_else(PoisonError::into_inner).push(run_id);
        Ok(observation)
    });
    Some((scenario, run.text("id"), observed))
}

#[test]
fn work_whose_end_was_not_confirmed_is_confirmed_once_its_end_shows() {
    on_paused_clock(async || {
        for status in ["active", "paused"] {
            let test =
                format!("when the installation’s only project is {status}, and confirmed once its end shows");
            let Some((scenario, run_id, observed)) = unconfirmed(&test, Observation::Ended).await else { return };
            assert_eq!(scenario.record(Kind::Projects, &scenario.project_id).await.text("status"), status);
            scenario.passes(2).await;
            assert!(observed.lock().unwrap_or_else(PoisonError::into_inner).contains(&run_id));
            assert_eq!(scenario.record(Kind::Runs, &run_id).await.text("status"), "cancelled");
            // Nothing new started for it.
            assert_eq!(scenario.runner.started(), [""; 0]);
        }
    });
}

#[test]
fn work_whose_end_cannot_be_read_stays_unconfirmed() {
    on_paused_clock(async || {
        let test = "stays unconfirmed, starting nothing, while its end still cannot be read";
        let Some((scenario, run_id, observed)) = unconfirmed(test, Observation::Unknown).await else { return };
        assert_eq!(scenario.record(Kind::Projects, &scenario.project_id).await.text("status"), "paused");
        scenario.passes(3).await;
        let observed = observed.lock().unwrap_or_else(PoisonError::into_inner).clone();
        assert!(observed.iter().filter(|observed| **observed == run_id).count() >= 3, "{observed:?}");
        let unknown = [("status", "unknown".into()), ("stage", "termination_unknown".into())];
        assert_holds(&scenario.record(Kind::Runs, &run_id).await, &unknown);
        assert_eq!(scenario.runner.started(), [""; 0]);
    });
}

/// The recorded test of an approved pull request that Milo had put in the provider's merge queue when an administrator
/// paused its project.
async fn queued(test: &str) -> Option<Scenario> {
    let scenario = Scenario::at(test).await?;
    assert_eq!(scenario.record(Kind::Projects, &scenario.project_id).await.text("status"), "paused");
    // A merge of this provider only queues the pull request.
    let provider = scenario.provider.clone();
    scenario.source.on("merge").set(move |asked| {
        let pull: RemotePull = asked.read(0);
        provider.edit(&pull.remote_id, |shown| shown.merge_queued = true);
        Ok(Value::Null)
    });
    Some(scenario)
}

fn is_cancellation(receipt: &Object) -> bool {
    receipt.text("kind") == "cancel_merge"
}

#[test]
fn a_queued_merge_is_cancelled_by_the_next_pass_after_the_pause_could_not() {
    on_paused_clock(async || {
        let test = "is cancelled by the next scheduled pass when the cancellation at the pause failed";
        let Some(scenario) = queued(test).await else { return };
        assert_eq!(text_at(&scenario.pull().await, "mergeState"), "unknown");
        assert!(scenario.shown().merge_queued);
        let paused = scenario.moment();
        scenario.passes(2).await;
        assert!(!scenario.shown().merge_queued);
        assert_eq!(scenario.receipts(is_cancellation).await, ["confirmed"]);
        let blocked = [
            ("mergeState", "blocked".into()),
            ("remote.state", "open".into()),
            ("remote.mergeQueued", false.into()),
        ];
        assert_holds(&scenario.pull().await, &blocked);
        assert_eq!(scenario.asked_since(&paused, "merge"), 0);
        // Once the provider shows that the queue is gone, later passes leave the pull request alone.
        let cancelled = scenario.moment();
        scenario.passes(2).await;
        assert_eq!(scenario.asked_since(&cancelled, "pull"), 0);
    });
}

#[test]
fn a_queued_merge_whose_cancellation_lost_its_answer_is_read_back() {
    on_paused_clock(async || {
        let test =
            "is read back by the next scheduled pass when the answer to the cancellation at the pause was lost";
        let Some(scenario) = queued(test).await else { return };
        assert_eq!(scenario.receipts(is_cancellation).await, ["unknown"]);
        scenario.passes(2).await;
        assert_eq!(scenario.receipts(is_cancellation).await, ["confirmed"]);
        assert_eq!(text_at(&scenario.pull().await, "mergeState"), "blocked");
    });
}

#[test]
fn a_merge_from_the_queue_of_a_paused_project_is_milo_s() {
    on_paused_clock(async || {
        let test = "records the merge the provider made from its queue while the project is paused";
        let Some(scenario) = queued(test).await else { return };
        scenario.source.on("cancelMerge").set(|_| fail(Code::ProviderUnavailable));
        // The queue merged the pull request before any cancellation reached it.
        let shown = scenario.shown();
        assert_eq!((shown.state, shown.merge_queued), (RemotePullState::Merged, false));
        scenario.passes(2).await;
        let merged =
            [("remote.state", "merged".into()), ("mergeState", "merged".into()), ("mergedBy.by", "milo".into())];
        assert_holds(&scenario.pull().await, &merged);
    });
}
