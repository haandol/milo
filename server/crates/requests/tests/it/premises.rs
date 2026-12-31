//! What a changed premise and a failed review lead to.

use cstore::{
    Baseline, BaselineStatus, ProfileFactory, ProfileFactoryAgent, Run, RunKind, RunStatus, WorkRequest,
    WorkRequestState,
};
use domain::{Code, REVIEW_UNVERIFIED_STAGE};
use jsjson::{Object, obj};
use records::Entry;
use requests::{
    ChangedPremise, PassedTicketWork, delivered_under_current_analysis, outdated_analysis, passed_ticket_work,
    require_confirmation_of, retried_review, review_retry_due,
};
use store::atomic;

use crate::support::{ACTOR, Harness, record};

/// A recorded state with one request, which is ready.
const READY: usize = 2;

#[test]
fn the_work_of_a_passed_ticket_follows_the_changed_premise() {
    use ChangedPremise::{ModelReplaced, NewerRevision, OntologySwitched, SourceMoved};
    let basis = || ChangedPremise::DecisionBasis { title: "Filter".to_owned() };
    for (changed, work) in [
        (vec![], None),
        (vec![NewerRevision, SourceMoved], None),
        (vec![SourceMoved], Some(PassedTicketWork::Analysis)),
        (vec![ModelReplaced], Some(PassedTicketWork::Analysis)),
        (vec![basis()], Some(PassedTicketWork::Decision)),
        (vec![basis(), OntologySwitched], Some(PassedTicketWork::Analysis)),
    ] {
        assert_eq!(passed_ticket_work(&changed), work, "{changed:?}");
    }
}

fn analysis(status: RunStatus, stage: &str, created_at: f64) -> Run {
    record(obj! {
        "kind" => RunKind::Analysis.as_str(),
        "status" => status.as_str(),
        "stage" => stage,
        "createdAt" => created_at,
        "updatedAt" => created_at + 5.0,
    })
}

fn failed(stage: &str, created_at: f64) -> Run {
    analysis(RunStatus::Failed, stage, created_at)
}

#[test]
fn a_review_retry_waits_longer_after_consecutive_failures() {
    assert_eq!(review_retry_due(&[analysis(RunStatus::Completed, "", 3.0)]), None);
    // Two consecutive failures after an exhausted budget wait 10 s twice.
    let exhausted = Code::BudgetExhausted.as_str();
    let due = review_retry_due(&[failed(exhausted, 1.0), failed("failed", 3.0), failed("failed", 2.0)]);
    assert_eq!(due, Some(3.0 + 5.0 + 20_000.0));

    let mut capped = failed("failed", 4.0);
    let agent = ProfileFactoryAgent { retry_backoff_max_ms: Some(15_000.0), ..ProfileFactoryAgent::default() };
    capped.profile.factory = Some(ProfileFactory { agent: Some(agent), ..ProfileFactory::default() });
    let due = review_retry_due(&[failed("failed", 1.0), failed("failed", 2.0), capped]);
    assert_eq!(due, Some(4.0 + 5.0 + 15_000.0));

    assert_eq!(review_retry_due(&[failed("template_error", 1.0)]), None);
}

/// A review recorded no verdict because only Milo's own causes remained.
#[test]
fn a_review_with_only_milo_causes_is_retried() {
    let run = failed(REVIEW_UNVERIFIED_STAGE, 1.0);
    assert!(retried_review(&run));
    assert_eq!(review_retry_due(&[run]), Some(6.0 + 10_000.0));
}

/// Only an analysis refused because its baseline is no longer the current adopted one is made again.
#[test]
fn an_analysis_is_outdated_when_its_baseline_is_no_longer_current() {
    let refused = |reason: &str| Run {
        reason: Some(reason.to_owned()),
        baseline_id: Some("baseline".to_owned()),
        source_sha: "sha".to_owned(),
        ..failed("failed", 1.0)
    };
    let baseline = |status: BaselineStatus, sha: &str| -> Baseline {
        record(obj! { "id" => "baseline", "status" => status.as_str(), "adoptedSha" => sha })
    };
    let current = &baseline(BaselineStatus::Adopted, "sha");
    let run = &refused("not_ready");
    assert!(!outdated_analysis(run, Some("baseline"), Some(current)));
    assert!(outdated_analysis(run, Some("other"), Some(current)));
    assert!(outdated_analysis(run, Some("baseline"), None));
    assert!(outdated_analysis(run, None, None));
    assert!(outdated_analysis(run, Some("baseline"), Some(&baseline(BaselineStatus::Adopted, "newer"))));
    assert!(outdated_analysis(run, Some("baseline"), Some(&baseline(BaselineStatus::Candidate, "sha"))));
    assert!(!outdated_analysis(&refused("conflict"), Some("other"), Some(current)));
    let with_result = Run { result_id: Some("analysis".to_owned()), ..run.clone() };
    assert!(!outdated_analysis(&with_result, Some("other"), Some(current)));
}

async fn ready_request(harness: &Harness) -> Entry<WorkRequest> {
    harness.list::<WorkRequest>().await.swap_remove(0)
}

/// A change merges by itself only while its request is ready under the analysis that admitted it. A draft for manual
/// review also stands while the request waits for its confirmation.
#[tokio::test]
async fn a_change_rests_on_the_analysis_that_admitted_it() {
    let Some(harness) = Harness::of(READY, "").await else { return };
    let request = ready_request(&harness).await;
    let analysis = request.object().object("analysis").expect("an analysis");
    let admitted_by = |request_id: &str, analysis: Object| -> Run {
        record(obj! {
            "kind" => RunKind::Change.as_str(),
            "status" => RunStatus::Completed.as_str(),
            "requestId" => request_id,
            "analysisSnapshot" => analysis,
        })
    };
    let stands = async |run: &Run, waiting: bool| {
        delivered_under_current_analysis(&harness.ctx, &*harness.store, run, waiting).await.expect("an answer")
    };
    let id = request.value.id.as_str();
    let current = &admitted_by(id, analysis.clone());
    let earlier = &admitted_by(id, analysis.clone().with("sourceSha", "an-earlier-version"));
    assert!(stands(current, false).await);
    assert!(!stands(earlier, false).await && !stands(earlier, true).await);
    let unanalysed = Run { analysis_snapshot: cstore::Nullable::default(), ..current.clone() };
    assert!(!stands(&unanalysed, false).await);
    assert!(stands(&Run { request_id: None, ..earlier.clone() }, false).await, "work without a request");

    let mut request = request;
    for (state, waiting) in [
        (WorkRequestState::NeedsClarification, true),
        (WorkRequestState::NeedsDecision, true),
        (WorkRequestState::Split, false),
        (WorkRequestState::Done, false),
        (WorkRequestState::Cancelled, false),
    ] {
        request = harness.put(&request.object().clone().with("state", state.as_str())).await;
        assert!(!stands(current, false).await, "{state:?}");
        assert_eq!(stands(current, true).await, waiting, "{state:?}");
    }
}

/// Premises the caller already found stand for the record only while it is still the revision they were found for.
#[tokio::test]
async fn found_premises_confirm_the_observed_revision_alone() {
    let Some(harness) = Harness::of(READY, "").await else { return };
    let observed = ready_request(&harness).await;
    let confirm = async |observed: &WorkRequest, changed: &[ChangedPremise]| {
        let context = &harness.context;
        let confirmed = atomic(&*harness.store, &harness.ctx, |ctx| async move {
            require_confirmation_of(&ctx, context, observed, ACTOR, changed).await
        });
        confirmed.await.expect("an answer")
    };
    let changed = [ChangedPremise::SourceMoved];
    let earlier = WorkRequest { revision: observed.value.revision - 1.0, ..observed.value.clone() };
    assert!(!confirm(&earlier, &changed).await);
    assert!(!confirm(&observed.value, &[]).await);
    assert_eq!(ready_request(&harness).await.object(), observed.object());

    assert!(confirm(&observed.value, &changed).await);
    let request = ready_request(&harness).await.value;
    assert_eq!(request.state, WorkRequestState::NeedsClarification);
    let questions = request.analysis.expect("the analysis").uncertainties;
    assert_eq!(questions, [ChangedPremise::SourceMoved.question().to_string()]);
    assert!(!confirm(&observed.value, &changed).await, "it already waits");
}
