use std::collections::HashSet;

use cstore::{
    ApprovalCount, Nullable, ProjectReviewer, ProjectReviewerStatus, Provider, RemotePull, RemotePullState,
};
use domain::{PullCommit, PullReview, PullReviewState, ReviewStatus};
use jsjson::{Object, Value};
use rules::approval::*;

use crate::support::{cases, recorded, text_or_none, texts};

const HEAD: &str = "head";

/// What a count reads, owned: a test states what differs from a complete, unreviewed head of a project without people.
#[derive(Clone)]
struct Project {
    state: PullReviewState,
    required: f64,
    reviewers: Vec<ProjectReviewer>,
    members: HashSet<String>,
    requester: Option<String>,
    milo_commits: Vec<String>,
    solo: bool,
    administrators: HashSet<String>,
}

impl Default for Project {
    fn default() -> Project {
        Project {
            state: PullReviewState { head_sha: HEAD.to_owned(), complete: true, ..Default::default() },
            required: 1.0,
            reviewers: Vec::new(),
            members: HashSet::new(),
            requester: None,
            milo_commits: Vec::new(),
            solo: false,
            administrators: HashSet::new(),
        }
    }
}

impl Project {
    fn count(&self) -> ApprovalCount {
        count(&CountInput {
            state: &self.state,
            required: self.required,
            reviewers: self.reviewers.iter().collect(),
            members: &self.members,
            requester_id: self.requester.as_deref(),
            milo_commits: &self.milo_commits,
            solo: self.solo,
            administrators: &self.administrators,
        })
    }
}

fn reviewer(user_id: &str, identity: &str, emails: &[&str]) -> ProjectReviewer {
    ProjectReviewer {
        id: user_id.to_owned(),
        user_id: user_id.to_owned(),
        identity: identity.to_owned(),
        display_name: identity.to_owned(),
        commit_emails: texts(emails),
        ..ProjectReviewer::new(Provider::Github, ProjectReviewerStatus::Active)
    }
}

fn ids(ids: &[&str]) -> HashSet<String> {
    ids.iter().map(|id| (*id).to_owned()).collect()
}

fn approved(identity: &str, sha: &str) -> PullReview {
    PullReview {
        identity: identity.to_owned(),
        state: ReviewStatus::Approved,
        sha: Some(sha.to_owned()),
        bot: false,
    }
}

fn commit(sha: &str, email: Option<&str>) -> PullCommit {
    PullCommit { sha: sha.to_owned(), author_email: email.map(str::to_owned), ..Default::default() }
}

#[test]
fn the_requester_bots_removed_reviewers_and_non_members_never_count() {
    let removed = ProjectReviewer { status: ProjectReviewerStatus::Removed, ..reviewer("c", "4", &[]) };
    let project = Project {
        state: PullReviewState {
            reviews: vec![
                approved("1", HEAD),
                approved("2", HEAD),
                PullReview { bot: true, ..approved("3", HEAD) },
                approved("4", HEAD),
                PullReview { state: ReviewStatus::ChangesRequested, ..approved("5", HEAD) },
                approved("6", HEAD),
            ],
            ..Project::default().state
        },
        required: 2.0,
        reviewers: vec![
            reviewer("requester", "1", &[]),
            reviewer("a", "2", &[]),
            reviewer("b", "3", &[]),
            removed,
            reviewer("d", "5", &[]),
            reviewer("outsider", "6", &[]),
        ],
        members: ids(&["requester", "a", "b", "c", "d"]),
        requester: Some("requester".to_owned()),
        ..Default::default()
    };
    assert_eq!(project.count().approvers, ["a"]);
}

#[test]
fn a_dismissed_review_or_a_change_request_never_counts() {
    let project = Project {
        state: PullReviewState {
            reviews: vec![
                approved("101", HEAD),
                PullReview { state: ReviewStatus::Dismissed, ..approved("303", HEAD) },
                PullReview { state: ReviewStatus::ChangesRequested, ..approved("404", HEAD) },
            ],
            ..Project::default().state
        },
        required: 2.0,
        reviewers: vec![reviewer("alice", "101", &[]), reviewer("carol", "303", &[]), reviewer("dave", "404", &[])],
        members: ids(&["alice", "carol", "dave"]),
        milo_commits: texts(&[HEAD]),
        ..Default::default()
    };
    assert_eq!(project.count().approvers, ["alice"]);
}

#[test]
fn a_commit_author_does_not_approve_and_an_unattributed_commit_blocks_the_merge() {
    let arn = |name: &str| format!("arn:aws:iam::123456789012:user/{name}");
    let count = |email: &str| {
        Project {
            state: PullReviewState {
                reviews: vec![approved(&arn("bob"), HEAD), approved(&arn("dave"), HEAD)],
                commits: vec![commit("published", None), commit("bobs", Some(email))],
                ..Project::default().state
            },
            required: 2.0,
            reviewers: vec![
                reviewer("bob", &arn("bob"), &["bob@example.test"]),
                reviewer("carol", &arn("carol"), &["carol@example.test"]),
                reviewer("dave", &arn("dave"), &["dave@example.test"]),
            ],
            members: ids(&["bob", "carol", "dave"]),
            milo_commits: texts(&["published"]),
            ..Default::default()
        }
        .count()
    };
    let of_reviewer = count("bob@example.test");
    assert_eq!((of_reviewer.approvers, of_reviewer.unattributed), (texts(&["dave"]), Vec::new()));
    assert_eq!(count("stranger@example.test").unattributed, ["bobs"]);
}

#[test]
fn a_persons_commit_on_a_milo_pull_request_is_a_human_commit() {
    let project = Project {
        state: PullReviewState {
            commits: vec![commit("milo", None), commit(HEAD, Some("p@example.test"))],
            ..Project::default().state
        },
        milo_commits: texts(&["milo"]),
        ..Default::default()
    };
    assert_eq!(project.count().unattributed, [HEAD]);
}

#[test]
fn an_identity_center_session_names_its_person_whatever_the_permission_set() {
    const ROLE: &str = "AWSReservedSSO_Reviewers_0123456789abcdef";
    let session = |account: &str, role: &str, name: &str| {
        reviewer_person(&format!("arn:aws:sts::{account}:assumed-role/{role}/{name}"))
    };
    let bob = session("123456789012", ROLE, "bob@example.com");
    assert_eq!(bob, session("123456789012", "AWSReservedSSO_Admins_1", "BOB@example.com"));
    assert_ne!(bob, session("999999999999", ROLE, "bob@example.com"), "two accounts name one person");
    assert_ne!(
        bob,
        reviewer_person("arn:aws:iam::123456789012:user/bob@example.com"),
        "an IAM user is that person"
    );
    let alice = "arn:aws:iam::123456789012:user/engineering/Alice";
    assert_eq!(reviewer_person(alice), "arn:aws:iam::123456789012:user/engineering/alice");
}

#[test]
fn a_merge_needs_the_larger_of_the_tier_and_the_protection_count() {
    let protections =
        [(Nullable::Absent, 1.0), (Nullable::Null, 1.0), (Nullable::Value(0.0), 1.0), (Nullable::Value(2.0), 2.0)];
    for (required_approvals, needed) in protections {
        let remote = RemotePull { required_approvals, ..RemotePull::new(RemotePullState::Open) };
        assert_eq!(required(1.0, &remote), needed, "protection {required_approvals:?}");
    }
}

#[test]
fn approvals_count_as_recorded() {
    let recording = recorded("typescript-approvals.json");
    for case in cases(&recording, "counts") {
        let input = case.object("input").expect("an input");
        let list = |name: &str| -> Vec<String> { jsjson::from_value(input.member(name).clone()).expect(name) };
        let project = Project {
            state: recorded_state(input.object("state").expect("a state")),
            required: input.number("required").expect("a required count"),
            reviewers: jsjson::from_value(input.member("reviewers").clone()).expect("the reviewers"),
            members: list("members").into_iter().collect(),
            requester: text_or_none(input.member("requesterId")),
            milo_commits: list("miloCommits"),
            ..Default::default()
        };
        let expected: ApprovalCount = jsjson::from_value(case.member("count").clone()).expect("a count");
        assert_eq!(project.count(), expected, "{}", case.text("name"));
    }
    let persons: Vec<(String, String)> =
        jsjson::from_value(recording.member("persons").clone()).expect("pairs of an identity and its person");
    assert!(!persons.is_empty());
    for (identity, person) in persons {
        assert_eq!(reviewer_person(&identity), person, "{identity}");
    }
}

fn recorded_state(state: &Object) -> PullReviewState {
    let items = |name: &str| -> Vec<Object> {
        let items = state.array(name).unwrap_or_default().iter();
        items.map(|item| item.as_object().expect("an object").clone()).collect()
    };
    let list = |value: &Value| -> Option<Vec<String>> { jsjson::from_value(value.clone()).expect("texts or null") };
    let review = |review: Object| PullReview {
        identity: review.text("identity"),
        state: review.text("state").parse().expect("a review state"),
        sha: text_or_none(review.member("sha")),
        bot: review.bool("bot") == Some(true),
    };
    let commit = |commit: Object| PullCommit {
        sha: commit.text("sha"),
        author_identity: text_or_none(commit.member("authorIdentity")),
        author_email: text_or_none(commit.member("authorEmail")),
        bot: commit.bool("bot") == Some(true),
        parents: commit.get("parents").and_then(list),
    };
    PullReviewState {
        head_sha: state.text("headSha"),
        reviews: items("reviews").into_iter().map(review).collect(),
        commits: items("commits").into_iter().map(commit).collect(),
        requested: list(state.member("requested")).unwrap_or_default(),
        rule: None,
        complete: state.bool("complete") == Some(true),
    }
}

/// A one-person project under solo operation: the owner is its only administrator and reviewer, and requested the
/// change and approved its head.
fn owners_project() -> Project {
    Project {
        state: PullReviewState { reviews: vec![approved("101", HEAD)], ..Project::default().state },
        reviewers: vec![reviewer("owner", "101", &["owner@example.test"])],
        members: ids(&["owner"]),
        requester: Some("owner".to_owned()),
        milo_commits: texts(&[HEAD, "earlier"]),
        solo: true,
        administrators: ids(&["owner"]),
        ..Default::default()
    }
}

/// Asserts that solo operation did not apply, for this reason.
#[track_caller]
fn assert_not_applied(count: &ApprovalCount, reason: &str) {
    let solo = count.solo_operation.as_ref().expect("what solo operation did is not shown");
    assert_eq!((solo.applies, solo.reason.as_str()), (false, reason));
}

#[test]
fn without_solo_operation_the_requester_never_counts_and_nothing_of_it_is_recorded() {
    let count = Project { solo: false, ..owners_project() }.count();
    assert!(count.approvers.is_empty() && count.eligible.is_empty(), "{count:?}");
    assert_eq!(count.solo_operation, None);
    assert!(!count.reasons.is_empty(), "a reviewer shortage shows no reason");
}

#[test]
fn solo_operation_counts_the_only_reviewers_approval_of_the_head() {
    let count = owners_project().count();
    assert_eq!((count.approvers, count.eligible), (texts(&["owner"]), texts(&["101"])));
    assert_eq!(count.reasons, texts(&[]), "a met count shows reasons");
    assert!(count.solo_operation.is_some_and(|solo| solo.applies && !solo.reason.is_empty()));
}

#[test]
fn solo_operation_satisfies_at_most_one_approval_so_a_high_pull_request_waits_with_a_reason() {
    let count = Project { required: 2.0, ..owners_project() }.count();
    assert_eq!((count.approvers.len(), count.eligible.len()), (1, 1), "one person met two approvals");
    assert!(count.reasons.iter().any(|reason| reason == SOLO_ONE_APPROVAL), "{:?}", count.reasons);
}

#[test]
fn solo_operation_never_counts_an_earlier_head_a_bot_or_a_change_request() {
    let reviews = [
        approved("101", "earlier"),
        PullReview { bot: true, ..approved("101", HEAD) },
        PullReview { state: ReviewStatus::ChangesRequested, ..approved("101", HEAD) },
    ];
    for review in reviews {
        let mut project = owners_project();
        project.state.reviews = vec![review.clone()];
        assert_eq!(project.count().approvers, texts(&[]), "{review:?} counted");
    }
}

#[test]
fn solo_operation_never_counts_the_requesters_approval_of_a_head_they_added_a_commit_to() {
    let mut project = Project { milo_commits: texts(&["earlier"]), ..owners_project() };
    project.state.commits = vec![commit("earlier", None), commit(HEAD, Some("owner@example.test"))];
    let count = project.count();
    assert!(count.approvers.is_empty() && count.eligible.is_empty(), "{count:?}");
    assert_not_applied(&count, SOLO_AUTHOR);
}

#[test]
fn solo_operation_stops_applying_once_another_member_can_review() {
    let mut project = owners_project();
    project.reviewers.push(reviewer("second", "202", &[]));
    project.members.insert("second".to_owned());
    let count = project.count();
    assert_eq!((&count.approvers, &count.eligible), (&texts(&[]), &texts(&["202"])));
    assert_not_applied(&count, SOLO_OTHER_REVIEWER);
    project.state.reviews.push(approved("202", HEAD));
    assert_eq!(project.count().approvers, ["second"], "the other reviewer's approval no longer counts");
}

#[test]
fn solo_operation_stops_applying_while_another_person_administers_the_project() {
    let mut project = owners_project();
    project.members.insert("partner".to_owned());
    project.administrators.insert("partner".to_owned());
    let count = project.count();
    assert_eq!(count.approvers, texts(&[]));
    assert_not_applied(&count, SOLO_OTHER_ADMIN);
}

#[test]
fn solo_operation_needs_the_requester_to_be_an_administrator_and_a_registered_reviewer() {
    let not_admin = Project { administrators: ids(&[]), ..owners_project() }.count();
    assert_eq!(not_admin.approvers, texts(&[]));
    assert_not_applied(&not_admin, SOLO_NOT_ADMIN);

    let mut removed = owners_project();
    removed.reviewers[0].status = ProjectReviewerStatus::Removed;
    let removed = removed.count();
    assert_eq!(removed.approvers, texts(&[]));
    assert_not_applied(&removed, SOLO_NOT_REVIEWER);

    assert_not_applied(&Project { requester: None, ..owners_project() }.count(), SOLO_NO_REQUESTER);
}

#[test]
fn nothing_counts_while_the_lists_were_not_read_completely() {
    let mut project = owners_project();
    project.state.complete = false;
    assert_eq!(project.count().approvers, texts(&[]));
}
