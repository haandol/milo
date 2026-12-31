//! When a pull request is not merged.

use cstore::{Pull, PullMergeState};
use domain::Code;
use jsjson::{Object, Value, arr, obj};
use replaytest::ports::{Case, World};
use review_domain::TIER_UNPROTECTED;
use store::Kind;

use super::provider::Provider;
use super::support::{FIXTURE, Services, Shared, after, entry, find, unanswered};
use crate::automation::code_of;

/// How a merge left its pull request.
struct Outcome {
    pull: Pull,
    /// How many merges the provider received.
    merges: usize,
    failure: Option<Code>,
}

/// Merges the pull request of the recorded merge whose approvals and other conditions all hold, while its provider
/// requires `protection` approvals of it. Where there is a `lowered` count, another read records it right before Milo counts
/// the approvals again, after its checks. None skips the test.
async fn protected_merge(test: &str, protection: u32, lowered: Option<Value>) -> Option<Outcome> {
    let case = find(test, "merge", |case| case.source.iter().any(|call| call.operation == "merge"));
    let world = World::start(&FIXTURE, &unanswered(case)).await?;
    let services = Services::of(&world, case);
    let shared = Shared::of(&world);
    let (project_id, pull_id) = (case.args.text("projectId"), case.args.text("id"));
    let provider = Provider::of(&world, case, &pull_id);
    provider.show("requiredApprovals", protection);
    if let Some(lowered) = lowered {
        let mut counts = 0;
        let recounts = move |question: &replaytest::ports::Question<'_>| {
            counts += usize::from(question.operation == "reviewState");
            counts == 2
        };
        let (shared, pull_id) = (shared.clone(), pull_id.clone());
        provider.race(recounts, async move || {
            let lower = |pull: &mut Object| {
                pull.object_mut("remote").expect("the remote").set("requiredApprovals", &lowered);
            };
            shared.change(Kind::Pulls, &pull_id, lower).await;
        });
    }
    let actor = world.user(&case.args.text("actor")).await;
    let merged = services.automation.merge(&world.ctx, &actor, &project_id, &pull_id).await;
    Some(Outcome {
        pull: entry(&shared.object(Kind::Pulls, &pull_id).await.into()).value,
        merges: provider.sent().iter().filter(|sent| **sent == "merge").count(),
        failure: merged.err().map(|error| code_of(&error).expect("a public failure")),
    })
}

const MEDIUM: &str = "needs the protection count of qualified approvals for a medium PR";
const HIGH: &str = "does not merge on github while the protection count is unknown";
const HIGH_ON_CODECOMMIT: &str = "does not merge on codecommit while the protection count is unknown";

/// Only the provider can refuse the merge of an approval withdrawn after Milo counted it last, so Milo merges nothing whose
/// protection requires fewer approvals than its tier. On CodeCommit, Milo's own approval rule carries the tier's count and
/// the provider enforces it.
#[tokio::test]
async fn a_pull_request_whose_protection_requires_fewer_approvals_than_its_tier_is_left_to_people() {
    let cases = [
        (MEDIUM, 0, false),
        (MEDIUM, 1, true),
        (HIGH, 0, false),
        (HIGH, 1, false),
        (HIGH, 2, true),
        (HIGH_ON_CODECOMMIT, 0, true),
    ];
    for (test, protection, is_merged) in cases {
        let Some(Outcome { pull, merges, failure }) = protected_merge(test, protection, None).await else { return };
        let state = if is_merged { PullMergeState::Merged } else { PullMergeState::Blocked };
        let is_unprotected = pull.merge_reasons.iter().any(|reason| reason == TIER_UNPROTECTED);
        assert_eq!(
            (failure, merges, pull.merge_state, is_unprotected),
            (None, usize::from(is_merged), state, !is_merged),
            "{test}, {protection} required"
        );
    }
}

/// Also when the approvals the merge needs stay the same number.
#[tokio::test]
async fn a_protection_count_lowered_after_the_checks_sends_no_merge() {
    for lowered in [0.into(), Value::Null] {
        let Some(outcome) = protected_merge(MEDIUM, 1, Some(lowered)).await else { return };
        let Outcome { pull, merges, failure } = outcome;
        assert_eq!((failure, merges, pull.merge_state), (Some(Code::Conflict), 0, PullMergeState::Blocked));
    }
}

/// After the control pass cancelled the queue Milo started and processed the tier, Milo's merge is blocked with the reason
/// of the stop and sends nothing.
#[tokio::test]
async fn nothing_is_merged_after_the_queue_of_a_stopped_change_was_cancelled() {
    let stops = [
        ("once the delivering run is stopped", "실행이 중단되었거나 종료 결과가 불명확합니다."),
        ("once the request is cancelled", "원본 요청이 취소되었습니다."),
    ];
    for (stop, reason) in stops {
        let test = format!("cancels the provider queue Milo started and merges nothing new {stop}");
        let cancelled = find(&test, "cancelQueued", |_| true);
        let processed: Case = after(find(&test, "classify", |_| true));
        let Some(world) = World::start(&FIXTURE, &processed).await else { return };
        let services = Services::of(&world, &processed);
        let shared = Shared::of(&world);
        let args = &cancelled.args;
        let (project_id, pull_id) = (args.text("projectId"), args.text("id"));
        let provider = Provider::of(&world, &processed, &pull_id);
        let project = shared.object(Kind::Projects, &project_id).await;
        let connection = project.object("connection").expect("the connection");
        provider.answer(
            "probe",
            obj! {
                "repositoryId" => connection.member("repositoryId"),
                "repository" => connection.member("repository"),
                "branchSha" => provider.remote().await.member("baseSha"),
                "cloneUrl" => "",
                "capabilities" => connection.member("capabilities"),
                "enforcedChecks" => arr![],
            },
        );
        let actor = world.user(&args.text("actor")).await;
        let pull = services.automation.merge(&world.ctx, &actor, &project_id, &pull_id).await.unwrap().value;
        assert_eq!(pull.merge_state, PullMergeState::Blocked);
        assert!(pull.merge_reasons.iter().any(|shown| shown == reason), "{:?}", pull.merge_reasons);
        assert_eq!(pull.remote.state, cstore::RemotePullState::Open);
        assert_eq!(provider.asked(), [""; 0]);
        let operations = shared.objects(Kind::Operations, &project_id).await;
        let merges = operations.iter().filter(|operation| operation.text("kind") == "merge").count();
        assert_eq!(merges, 1, "only the merge that queued it");
    }
}
