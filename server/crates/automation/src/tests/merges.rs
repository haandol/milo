//! When a pull request is not merged.

use std::sync::Arc;

use cstore::{ApprovalCount, Pull, PullMergeState};
use domain::Code;
use jsjson::{Object, Value, arr, obj};
use replaytest::ports::{Case, Question, World};
use review_domain::{BOOTSTRAP_UNTIERED, RULE_DIFFERS, TIER_UNPROTECTED};
use store::Kind;

use super::provider::Provider;
use super::support::{FIXTURE, Services, Shared, after, entry, find, unanswered};
use crate::automation::code_of;
use crate::review_requests::WEAKENING_NOT_MERGED;

/// How a merge left its pull request.
struct Outcome {
    pull: Pull,
    /// How many merges the provider received.
    merges: usize,
    failure: Option<Code>,
}

impl Outcome {
    fn count(&self) -> &ApprovalCount {
        self.pull.approvals.get().expect("a count")
    }

    fn shows(&self, reason: &str) -> bool {
        self.pull.merge_reasons.iter().any(|shown| shown == reason)
    }
}

/// A recorded merge whose approvals and other conditions all hold, which the test makes with a provider it plays.
struct Mergeable {
    world: World,
    services: Services,
    shared: Shared,
    provider: Arc<Provider>,
    actor_id: String,
    project_id: String,
    pull_id: String,
}

impl Mergeable {
    /// None skips the test.
    async fn start(test: &str) -> Option<Mergeable> {
        let case = find(test, "merge", |case| case.source.iter().any(|call| call.operation == "merge"));
        let world = World::start(&FIXTURE, &unanswered(case)).await?;
        let pull_id = case.args.text("id");
        Some(Mergeable {
            services: Services::of(&world, case),
            shared: Shared::of(&world),
            provider: Provider::of(&world, case, &pull_id),
            actor_id: case.args.text("actor"),
            project_id: case.args.text("projectId"),
            pull_id,
            world,
        })
    }

    /// The one of a medium pull request whose protection requires one approval, which only the reviewer `identity` gave.
    async fn approved_by(identity: &str) -> Option<Mergeable> {
        let mergeable = Mergeable::start(MEDIUM).await?;
        let head = mergeable.provider.remote().await.text("headSha");
        let review = obj! { "identity" => identity, "state" => "approved", "sha" => head, "bot" => false };
        mergeable.provider.show("requiredApprovals", 1);
        mergeable.provider.show_review("reviews", arr![review]);
        Some(mergeable)
    }

    /// Makes the change right before Milo counts the approvals again, after its checks.
    fn race<F>(&self, change: impl FnOnce() -> F + Send + 'static)
    where
        F: Future<Output = ()> + Send + 'static,
    {
        let mut counts = 0;
        let recounts = move |question: &Question<'_>| {
            counts += usize::from(question.operation == "reviewState");
            counts == 2
        };
        self.provider.race(recounts, change);
    }

    async fn merge(&self) -> Outcome {
        let actor = self.world.user(&self.actor_id).await;
        let merged = self.services.automation.merge(&self.world.ctx, &actor, &self.project_id, &self.pull_id).await;
        Outcome {
            pull: entry(&self.shared.object(Kind::Pulls, &self.pull_id).await.into()).value,
            merges: self.provider.sent().iter().filter(|sent| **sent == "merge").count(),
            failure: merged.err().map(|error| code_of(&error).expect("a public failure")),
        }
    }
}

/// Merges the pull request of the recorded merge, while its provider requires `protection` approvals of it. Where there is
/// a `lowered` count, another read records it right before Milo counts the approvals again, after its checks. None skips
/// the test.
async fn protected_merge(test: &str, protection: u32, lowered: Option<Value>) -> Option<Outcome> {
    let mergeable = Mergeable::start(test).await?;
    mergeable.provider.show("requiredApprovals", protection);
    if let Some(lowered) = lowered {
        let (shared, pull_id) = (mergeable.shared.clone(), mergeable.pull_id.clone());
        mergeable.race(async move || {
            let lower = |pull: &mut Object| {
                pull.object_mut("remote").expect("the remote").set("requiredApprovals", &lowered);
            };
            shared.change(Kind::Pulls, &pull_id, lower).await;
        });
    }
    Some(mergeable.merge().await)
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

#[tokio::test]
async fn the_approval_of_the_assigned_contributor_counts_and_the_requesters_does_not() {
    for (relation, approvers) in [("assigneeId", &["alice"][..]), ("initiatorId", &[])] {
        let Some(mergeable) = Mergeable::approved_by("user:alice").await else { return };
        let relate = |kind, record: &mut Object| match kind {
            Kind::Requests => drop(record.set(relation, "alice")),
            Kind::Memberships if record.text("userId") == "alice" => drop(record.set("role", "contributor")),
            _ => {}
        };
        mergeable.world.edit(relate).await;
        let outcome = mergeable.merge().await;
        assert_eq!(outcome.count().approvers, approvers, "{relation}");
        assert_eq!(outcome.merges, approvers.len(), "{relation}: {:?}", outcome.pull.merge_reasons);
    }
}

/// The recorded merge of a project under solo operation: its administrator requested the medium pull request, is its only
/// active reviewer and gave the one approval its head has.
async fn solo_merge() -> Option<Mergeable> {
    let mergeable = Mergeable::approved_by("user:admin").await?;
    let solo = obj! { "enabled" => true, "changedBy" => "admin", "changedAt" => mergeable.shared.now() };
    let leave_alone = |kind, record: &mut Object| match kind {
        Kind::Projects => drop(record.set("soloOperation", &solo)),
        Kind::Reviewers if record.text("userId") != "admin" => drop(record.set("status", "removed")),
        _ => {}
    };
    mergeable.world.edit(leave_alone).await;
    Some(mergeable)
}

#[tokio::test]
async fn solo_operation_applies_beside_the_installation_agent_and_not_beside_another_administrator() {
    for (is_agent, merges) in [(true, 1), (false, 0)] {
        let Some(solo) = solo_merge().await else { return };
        solo.shared.add_contributor(&solo.project_id, "second").await;
        let administer = |kind, record: &mut Object| match kind {
            Kind::Users if record.text("id") == "second" => drop(record.set("agent", is_agent)),
            Kind::Memberships if record.text("userId") == "second" => drop(record.set("role", "admin")),
            _ => {}
        };
        solo.world.edit(administer).await;
        let outcome = solo.merge().await;
        let applied = outcome.count().solo_operation.as_ref().expect("what solo operation did");
        assert_eq!((applied.applies, outcome.merges), (is_agent, merges), "{}", applied.reason);
    }
}

/// A weakening change is judged high, which needs more than the one approval solo operation counts; the weakening keeps it
/// from being merged also where that approval is enough.
#[tokio::test]
async fn solo_operation_merges_no_weakening_change_and_lowers_no_required_count() {
    for (tier, required) in [("medium", 1.0), ("high", 2.0)] {
        let Some(solo) = solo_merge().await else { return };
        solo.provider.show("requiredApprovals", required);
        let weaken = |pull: &mut Object| {
            let judgment = pull.object_mut("tierJudgment").expect("the judgment");
            let weakening = obj! { "weakens" => true, "reasons" => arr!["A test was removed."] };
            judgment.set("tier", tier).set("requiredApprovals", required).set("weakening", weakening);
        };
        solo.shared.change(Kind::Pulls, &solo.pull_id, weaken).await;
        let outcome = solo.merge().await;
        assert_eq!((outcome.merges, outcome.pull.merge_state), (0, PullMergeState::Blocked), "{tier}");
        assert!(outcome.shows(WEAKENING_NOT_MERGED), "{:?}", outcome.pull.merge_reasons);
        let count = outcome.count();
        assert_eq!((count.required, &count.approvers[..]), (required, &["admin".to_owned()][..]));
    }
}

/// The recorded merge of a high pull request on CodeCommit, which both its reviewers approved.
async fn ruled_merge() -> Option<Mergeable> {
    let mergeable = Mergeable::start(HIGH_ON_CODECOMMIT).await?;
    mergeable.provider.show("requiredApprovals", 0);
    Some(mergeable)
}

#[tokio::test]
async fn nothing_is_merged_under_an_approval_rule_that_is_not_milos() {
    let rule = |required: i64, members: &[&str], overridden: bool| {
        Value::from(obj! { "required" => required, "members" => members, "overridden" => overridden })
    };
    let both = ["user:alice", "user:bob"];
    let rules = [
        ("deleted", Value::Null),
        ("lowered", rule(1, &both, false)),
        ("open to another", rule(2, &["user:alice", "user:bob", "user:mallory"], false)),
        ("overridden", rule(2, &both, true)),
    ];
    for (how, rule) in rules {
        let Some(mergeable) = ruled_merge().await else { return };
        mergeable.provider.show_review("rule", &rule);
        let Outcome { pull, merges, .. } = mergeable.merge().await;
        assert_eq!((merges, pull.merge_state), (0, PullMergeState::Blocked), "{how}");
        assert_eq!(pull.merge_reasons, [RULE_DIFFERS], "{how}");

        // A person changes it once Milo's checks found every condition met.
        let Some(mergeable) = ruled_merge().await else { return };
        let provider = mergeable.provider.clone();
        mergeable.race(async move || provider.show_review("rule", rule));
        let Outcome { pull, merges, failure } = mergeable.merge().await;
        assert_eq!(
            (failure, merges, pull.merge_state),
            (Some(Code::Conflict), 0, PullMergeState::Blocked),
            "{how}"
        );
    }
}

/// Without a rule of Milo's only the repository's own rules hold it, and a person merges it. The recorded call held the
/// same pull request while its project had a development check.
#[tokio::test]
async fn a_bootstrap_pull_request_on_codecommit_gets_no_rule_and_no_merge_of_milos() {
    let case = find("gets no hold rule, so people can merge it as it is", "classify", |_| true);
    for is_draft in [true, false] {
        let Some(world) = World::start(&FIXTURE, &unanswered(case)).await else { return };
        let bootstrap = |kind, record: &mut Object| match kind {
            Kind::Profiles => drop(record.set("checks", arr![])),
            Kind::Runs => drop(record.object_mut("profile").expect("the profile").set("checks", arr![])),
            _ => {}
        };
        world.edit(bootstrap).await;
        let services = Services::of(&world, case);
        let (project_id, pull_id) = (case.args.text("projectId"), case.args.text("id"));
        let provider = Provider::of(&world, case, &pull_id);
        provider.show("draft", is_draft);
        let (automation, actor) = (&services.automation, world.user(&case.args.text("actor")).await);

        let pull = automation.classify(&world.ctx, &actor, &project_id, &pull_id).await.unwrap();
        assert!(!pull.value.tier_judgment.is_value(), "a tier");
        assert!(!automation.unheld(&world.ctx, &pull, None, None).await.unwrap(), "a later pass holds it");
        let merged = automation.merge(&world.ctx, &actor, &project_id, &pull_id).await.unwrap().value;
        for shown in [&pull.value, &merged] {
            assert!(shown.merge_reasons.iter().any(|reason| reason == BOOTSTRAP_UNTIERED), "{shown:?}");
        }
        assert_eq!(merged.merge_state, PullMergeState::Blocked);
        assert_eq!(provider.asked(), [""; 0], "draft: {is_draft}");
    }
}
