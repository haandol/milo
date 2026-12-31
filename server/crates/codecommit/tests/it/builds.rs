use connectors::source::{CiFailure, Port};
use cstore::{CiCheck, CiCheckStatus, Nullable, RemotePull};
use domain::{Code, external_checks_passed};
use jsjson::obj;

use crate::harness::{CI, Counted, Harness, credential, ctx, refusal};

/// When the head of these tests was committed, in milliseconds since the epoch.
const COMMITTED: i64 = 1_800_000_000_000;

const HOUR: i64 = 60 * 60 * 1000;

impl Harness {
    fn build(&self, project: &str, version: &str, status: &'static str) {
        self.aws().build(project, version, status);
    }

    /// The registered check of the pull request's head.
    async fn check(&self, id: &str) -> CiCheck {
        let [check] = self.pull(id).await.checks.try_into().unwrap();
        check
    }

    /// The registered check as the pull request reads after the calls so far are forgotten, and how many pages of builds
    /// were listed for it.
    async fn check_and_pages(&self, id: &str) -> (CiCheck, usize) {
        self.forget();
        let check = self.check(id).await;
        (check, self.sent("ListBuildsForProject").len())
    }

    async fn failures(&self, pull: &RemotePull, names: &[String]) -> Vec<CiFailure> {
        self.source.ci_failures(&ctx(), &self.connection, &credential(), pull, names).await.unwrap()
    }
}

#[tokio::test]
async fn ci_is_only_a_completed_build_of_exactly_the_head_in_a_registered_project() {
    let harness = Harness::new();
    let ready = harness.ready().await;
    let (id, head) = (ready.remote_id.as_str(), ready.head_sha.as_str());
    let pending = CiCheck {
        name: "orders-ci".into(),
        head_sha: head.into(),
        base_sha: Some(harness.base()),
        trusted: true,
        enforced: true,
        ..CiCheck::new(CiCheckStatus::Pending)
    };
    // Another project's build of the same commit is not the registered CI.
    harness.build("other-ci", head, "SUCCEEDED");
    assert_eq!(harness.check(id).await, pending);
    harness.build("orders-ci", &harness.base(), "SUCCEEDED");
    assert_eq!(harness.check(id).await, pending);
    harness.build("orders-ci", head, "IN_PROGRESS");
    assert_eq!(harness.check(id).await.status, CiCheckStatus::Pending);
    harness.build("orders-ci", head, "FAILED");
    assert_eq!(harness.check(id).await.status, CiCheckStatus::Failed);
    // Each build is an execution of its own: building again is a new one with its own id.
    harness.build("orders-ci", head, "SUCCEEDED");
    let execution = Nullable::Value("orders-ci:4".to_owned());
    let passed = CiCheck { status: CiCheckStatus::Passed, execution, ..pending };
    assert_eq!(harness.check(id).await, passed);

    let unchecked = harness.source.pull(&ctx(), (&harness.connection).into(), &credential(), id).await.unwrap();
    assert!(unchecked.checks.is_empty());
    harness.aws().failing.insert("ListBuildsForProject");
    let unread = harness.check(id).await;
    assert_eq!((unread.status, unread.trusted), (CiCheckStatus::Unknown, false));
}

#[tokio::test]
async fn a_build_of_the_head_that_did_not_end_well_is_failed_ci() {
    for status in ["STOPPED", "TIMED_OUT", "FAULT"] {
        let harness = Harness::new();
        let ready = harness.ready().await;
        harness.build("orders-ci", &ready.head_sha, status);
        let pull = harness.pull(&ready.remote_id).await;
        assert_eq!((pull.checks[0].status, pull.checks[0].trusted), (CiCheckStatus::Failed, true), "{status}");
        assert!(!external_checks_passed(&*CI, &pull));
    }
}

#[tokio::test]
async fn the_failure_text_is_that_of_the_newest_failed_build_of_the_head() {
    let harness = Harness::new();
    let ready = harness.ready().await;
    let context = ("COMMAND_EXECUTION_ERROR", "Error while executing command: npm test");
    harness.aws().build("orders-ci", &ready.head_sha, "FAILED").phases =
        vec![("INSTALL", "SUCCEEDED", vec![]), ("BUILD", "FAILED", vec![context, ("", "")])];
    let pull = harness.pull(&ready.remote_id).await;
    let text =
        "orders-ci FAILED\nBUILD FAILED\nCOMMAND_EXECUTION_ERROR Error while executing command: npm test".into();
    let failure = CiFailure { name: "orders-ci".into(), text };
    assert_eq!(harness.failures(&pull, &["orders-ci".into(), "other-ci".into()]).await, [failure]);

    // A newest build that passed has no failure text, and neither has one that cannot be read.
    harness.build("orders-ci", &ready.head_sha, "SUCCEEDED");
    assert!(harness.failures(&pull, &*CI).await.is_empty());
    harness.build("orders-ci", &ready.head_sha, "FAILED");
    harness.aws().failing.insert("ListBuildsForProject");
    assert!(harness.failures(&pull, &*CI).await.is_empty());
}

#[tokio::test]
async fn required_projects_are_started_again_for_exactly_the_head_and_only_with_authority() {
    let harness = Harness::new();
    let ready = harness.ready().await;
    harness.build("orders-ci", &ready.head_sha, "FAILED");
    let pull = harness.pull(&ready.remote_id).await;
    let rerun = async |names: &[String], authority: &Counted| {
        harness.source.rerun_checks(&ctx(), &harness.connection, &credential(), &pull, names, authority).await
    };
    // A project that is no required check of the pull request is never started.
    let authority = Counted::default();
    assert_eq!(rerun(&["orders-ci".into(), "other-ci".into()], &authority).await.unwrap(), ["orders-ci"]);
    let started = obj! { "projectName" => "orders-ci", "sourceVersion" => &pull.head_sha };
    assert_eq!(harness.sent("StartBuild"), [started]);
    assert_eq!(authority.count(), 1);

    harness.forget();
    assert_eq!(refusal(rerun(&*CI, &Counted::refusing(Code::Forbidden)).await), Code::Forbidden);
    assert!(harness.sent("StartBuild").is_empty());
    harness.aws().failing.insert("StartBuild");
    assert_eq!(refusal(rerun(&*CI, &Counted::default()).await), Code::InternalError);
    assert_eq!(harness.sent("StartBuild").len(), 1);
}

#[tokio::test]
async fn nothing_is_built_or_read_for_a_head_that_is_no_commit() {
    let harness = Harness::new();
    let pull = RemotePull { head_sha: "main".into(), ..harness.ready().await };
    harness.forget();
    let assumed = harness.aws().assumed.len();
    assert!(harness.failures(&pull, &*CI).await.is_empty());
    let (connection, authority) = (&harness.connection, Counted::default());
    let rerun = harness.source.rerun_checks(&ctx(), connection, &credential(), &pull, &*CI, &authority).await;
    assert_eq!(refusal(rerun), Code::InvalidInput);
    assert_eq!((harness.call_count(), harness.aws().assumed.len()), (0, assumed));
}

#[tokio::test]
async fn a_newer_failed_build_of_the_head_overrides_an_older_success() {
    let harness = Harness::new();
    let ready = harness.ready().await;
    harness.build("orders-ci", &ready.head_sha, "SUCCEEDED");
    harness.build("orders-ci", &ready.head_sha, "FAILED");
    let pull = harness.pull(&ready.remote_id).await;
    assert_eq!(pull.checks[0].status, CiCheckStatus::Failed);
    assert!(!external_checks_passed(&*CI, &pull));
}

#[tokio::test]
async fn ci_is_unknown_when_a_build_that_cannot_be_read_may_be_the_newest_of_the_head() {
    let harness = Harness::new();
    let ready = harness.ready().await;
    let id = ready.remote_id.as_str();
    harness.build("orders-ci", &ready.head_sha, "SUCCEEDED");
    harness.build("orders-ci", &ready.head_sha, "FAILED");
    harness.aws().unreadable = ["orders-ci:2".to_owned()].into();
    assert_eq!(harness.check(id).await.status, CiCheckStatus::Unknown);
    // One that is older than the newest readable build of the head hides nothing.
    harness.build("orders-ci", &ready.head_sha, "SUCCEEDED");
    harness.aws().unreadable = ["orders-ci:1".to_owned()].into();
    let newest = harness.check(id).await;
    assert_eq!((newest.status, newest.trusted), (CiCheckStatus::Passed, true));
    harness.aws().unreadable = [1, 2, 3].map(|number| format!("orders-ci:{number}")).into();
    assert_eq!(harness.check(id).await.status, CiCheckStatus::Unknown);
}

#[tokio::test]
async fn three_pages_of_builds_are_read_when_the_commit_time_is_unknown() {
    let harness = Harness::new();
    let ready = harness.ready().await;
    let id = ready.remote_id.as_str();
    harness.build("orders-ci", &ready.head_sha, "SUCCEEDED");
    harness.aws().other_builds("newer", 150, COMMITTED);
    let (second, _) = harness.check_and_pages(id).await;
    assert_eq!((second.status, second.trusted), (CiCheckStatus::Passed, true));
    let first_page = obj! { "projectName" => "orders-ci" };
    let next_page = obj! { "nextToken" => "100", "projectName" => "orders-ci" };
    assert_eq!(harness.sent("ListBuildsForProject"), [first_page, next_page]);
    let batches = harness.sent("BatchGetBuilds");
    let sizes: Vec<_> = batches.iter().map(|input| input.array("ids").unwrap().len()).collect();
    assert_eq!(sizes, [100, 51]);
    // Past the third page, that the head has no build is not established.
    harness.aws().other_builds("newest", 200, COMMITTED);
    let (truncated, pages) = harness.check_and_pages(id).await;
    assert_eq!((truncated.status, pages), (CiCheckStatus::Unknown, 3));
}

#[tokio::test]
async fn pages_are_followed_while_their_builds_started_after_the_head_was_committed() {
    let harness = Harness::new();
    let ready = harness.ready().await;
    {
        let mut aws = harness.aws();
        aws.committed.insert(ready.head_sha.clone(), COMMITTED / 1000);
        aws.other_builds("older", 150, COMMITTED - 3 * HOUR);
        aws.build("orders-ci", &ready.head_sha, "SUCCEEDED").started = COMMITTED + 60_000;
        aws.other_builds("newer", 400, COMMITTED + 120_000);
    }
    let (check, pages) = harness.check_and_pages(&ready.remote_id).await;
    assert_eq!((check.status, pages), (CiCheckStatus::Passed, 5));
}

#[tokio::test]
async fn the_list_ends_at_builds_older_than_the_head() {
    let harness = Harness::new();
    let ready = harness.ready().await;
    {
        let mut aws = harness.aws();
        aws.committed.insert(ready.head_sha.clone(), COMMITTED / 1000);
        aws.other_builds("older", 250, COMMITTED - 3 * HOUR);
        // Before the committer date and within what a committer's clock may be wrong.
        aws.other_builds("skewed", 100, COMMITTED - HOUR / 2);
        aws.other_builds("newer", 300, COMMITTED);
    }
    // Three pages of newer builds, the skewed ones and the first older ones.
    let (check, pages) = harness.check_and_pages(&ready.remote_id).await;
    assert_eq!((check.status, check.trusted, pages), (CiCheckStatus::Pending, true, 5));
}

#[tokio::test]
async fn ci_is_unknown_past_twenty_pages_of_builds() {
    let harness = Harness::new();
    let ready = harness.ready().await;
    {
        let mut aws = harness.aws();
        aws.committed.insert(ready.head_sha.clone(), COMMITTED / 1000);
        aws.build("orders-ci", &ready.head_sha, "SUCCEEDED").started = COMMITTED;
        aws.other_builds("newer", 2000, COMMITTED + 1000);
    }
    let (check, pages) = harness.check_and_pages(&ready.remote_id).await;
    assert_eq!((check.status, pages), (CiCheckStatus::Unknown, 20));
}

#[tokio::test]
async fn ci_is_unknown_and_untrusted_when_builds_cannot_be_read() {
    let harness = Harness::new();
    let ready = harness.ready().await;
    harness.build("orders-ci", &ready.head_sha, "SUCCEEDED");
    harness.aws().failing.insert("BatchGetBuilds");
    let pull = harness.pull(&ready.remote_id).await;
    let check = &pull.checks[0];
    assert_eq!((check.status, check.trusted, check.enforced), (CiCheckStatus::Unknown, false, false));
    assert!(!external_checks_passed(&*CI, &pull));
}

#[tokio::test]
async fn ci_counts_against_the_target_only_while_the_head_contains_its_tip() {
    let harness = Harness::new();
    let ready = harness.ready().await;
    harness.build("orders-ci", &ready.head_sha, "SUCCEEDED");
    let current = harness.pull(&ready.remote_id).await;
    assert_eq!(current.up_to_date, Nullable::Value(true));
    assert_eq!(current.checks[0].base_sha, Some(harness.base()));
    let moved = harness.aws().land("other.txt", "other\n");
    let behind = harness.pull(&ready.remote_id).await;
    assert_eq!((behind.up_to_date, &behind.base_sha), (Nullable::Value(false), &moved));
    assert_eq!((behind.checks[0].status, &behind.checks[0].base_sha), (CiCheckStatus::Passed, &None));
}

#[tokio::test]
async fn the_ci_of_a_finished_pull_request_is_not_read() {
    let harness = Harness::new();
    let ready = harness.ready().await;
    harness.build("orders-ci", &ready.head_sha, "SUCCEEDED");
    harness.aws().pulls[&ready.remote_id].status = "CLOSED";
    let (check, pages) = harness.check_and_pages(&ready.remote_id).await;
    assert_eq!((check.status, check.trusted, pages), (CiCheckStatus::Unknown, false, 0));
}
