use std::collections::HashMap;

use connectors::source::{Port, ReviewRequest, Reviewer, ReviewerCheck};
use cstore::{Provider, RemotePull};
use domain::{Code, PullCommit, PullReview, ReviewStatus};
use jsjson::{Object, Value, arr, obj};

use crate::fake::{Counted, Fake, credential, ctx, pull_at, refusal, sha, user};
use crate::tiers::Labelled;
use crate::wire::Wire;

impl Wire {
    async fn verify(&self, login: &str) -> base::Result<ReviewerCheck> {
        self.connector.verify_reviewer(&ctx(), &self.connection, &credential(), login).await
    }

    async fn request_review(&self, pull: &RemotePull, required: u32, logins: &[&str]) -> base::Result<()> {
        let reviewers = logins
            .iter()
            .enumerate()
            .map(|(id, login)| Reviewer { identity: id.to_string(), display_name: (*login).into() });
        let request = ReviewRequest { required, reviewers: reviewers.collect(), announce: true };
        let authority = Counted::default();
        self.connector.request_review(&ctx(), &self.connection, &credential(), pull, &request, &authority).await
    }
}

#[tokio::test]
async fn a_reviewer_is_one_person_with_access_to_the_repository() {
    let wire = Wire::new(Provider::Github);
    let alice = wire.verify(" alice\n").await.unwrap();
    assert_eq!((&*alice.identity, &*alice.display_name), ("101", "Alice"));
    assert_eq!((alice.person, alice.access, alice.reasons.len()), (Some(true), Some(true), 0));

    let bot = wire.verify("release-bot").await.unwrap();
    assert_eq!((bot.person, bot.access), (Some(false), None));
    assert_eq!(bot.reasons, ["봇·조직 계정은 한 사람을 식별하지 않아 리뷰어로 등록할 수 없습니다."]);
    let nobody = wire.verify("nobody").await.unwrap();
    assert_eq!((&*nobody.identity, nobody.person, nobody.access), ("nobody", Some(false), Some(false)));
    assert_eq!(nobody.reasons, ["GitHub 사용자를 찾을 수 없습니다."]);

    wire.state().permissions = HashMap::from([("alice", "none")]);
    let outsider = wire.verify("alice").await.unwrap();
    assert_eq!((outsider.person, outsider.access), (Some(true), Some(false)));
    assert_eq!(outsider.reasons, ["이 GitHub 사용자는 저장소 접근 권한이 없습니다."]);
    wire.state().deny_collaborators = true;
    let unknown = wire.verify("alice").await.unwrap();
    assert_eq!((unknown.person, unknown.access), (Some(true), None));
    assert_eq!(unknown.reasons, ["현재 토큰으로 저장소 협업자 권한을 조회할 수 없습니다."]);
    assert!(wire.writes().is_empty());
}

#[tokio::test]
async fn a_text_that_is_no_login_is_refused_unsent() {
    let wire = Wire::new(Provider::Github);
    let long = "a".repeat(40);
    for login in ["../repos", "", " ", "-a", "a-", "a--b", "a/b", "a?b", "é", &long] {
        assert_eq!(refusal(wire.verify(login).await), Code::InvalidInput, "{login}");
    }
    assert!(wire.sent().is_empty());
    assert_eq!(refusal(Wire::new(Provider::Gitlab).verify("alice").await), Code::NotReady);
}

#[tokio::test]
async fn a_reviewer_keeps_the_identity_when_the_login_is_someone_elses() {
    let wire = Wire::new(Provider::Github);
    let before = wire.verify("Alice").await.unwrap();
    wire.state().users =
        HashMap::from([("alice-renamed", user(101, "alice-renamed")), ("alice", user(303, "alice"))]);
    wire.state().permissions = HashMap::from([("alice-renamed", "write"), ("alice", "read")]);
    let renamed = wire.verify("alice-renamed").await.unwrap();
    let claimed = wire.verify("ALICE").await.unwrap();
    assert_eq!((&*before.identity, &*renamed.identity, &*claimed.identity), ("101", "101", "303"));
    assert_eq!(renamed.display_name, "alice-renamed");
    // The permission is that of the account's present login, not of the spelling that was entered.
    let last = wire.sent().pop().unwrap();
    assert_eq!(last.path, "/repos/team/repository/collaborators/alice/permission");
}

#[tokio::test]
async fn reviewers_are_asked_by_login_and_only_about_the_checked_head() {
    let wire = Wire::new(Provider::Github);
    let pull = wire.pull().await;
    wire.request_review(&pull, 2, &["Alice", "bob"]).await.unwrap();
    assert_eq!(wire.written_lines(), ["POST /repos/team/repository/pulls/1/requested_reviewers"]);
    assert_eq!(wire.writes()[0].body, obj! { "reviewers" => ["Alice", "bob"] }.into());

    wire.forget();
    let moved = RemotePull { head_sha: "f".repeat(40), ..pull.clone() };
    assert_eq!(refusal(wire.request_review(&moved, 2, &["Alice", "bob"]).await), Code::Conflict);
    assert_eq!(refusal(wire.request_review(&pull, 2, &["Alice"]).await), Code::InvalidInput);
    // A request that needs no approval asks nobody.
    wire.request_review(&pull, 0, &["Alice"]).await.unwrap();
    assert!(wire.writes().is_empty());
}

/// A GitHub whose pull request 1 has these commits and reviews.
fn reviewed(head: &str, reviews: Value, commits: Value, stated: usize) -> Fake {
    let head = head.to_owned();
    Fake::github(move |sent| {
        Some(match sent.path.strip_prefix("/repos/team/repository/pulls/1")? {
            "" => obj! { "number" => 1, "head" => obj! { "sha" => &head }, "commits" => stated }.into(),
            "/reviews" => reviews.clone(),
            "/commits" => commits.clone(),
            "/requested_reviewers" => obj! { "users" => [user(101, "alice")] }.into(),
            _ => return None,
        })
    })
}

fn commit(sha: &str) -> Object {
    obj! {
        "sha" => sha,
        "author" => obj! { "id" => 900, "type" => "User" },
        "commit" => obj! { "author" => obj! { "email" => "Milo@Example.test" } },
    }
}

impl Fake {
    async fn review_state(&self) -> domain::PullReviewState {
        let pull = pull_at(&sha("head"));
        self.connector.review_state(&ctx(), &self.connection, &credential(), &pull, &[]).await.unwrap()
    }
}

/// So an approval that was dismissed later never counts.
#[tokio::test]
async fn each_account_stands_where_its_latest_review_left_it() {
    let head = sha("head");
    let review = |id: i64, kind: &str, state: &str| {
        let account = obj! { "id" => id, "type" => kind };
        obj! { "user" => account, "state" => state, "commit_id" => &head }
    };
    let reviews = arr![
        review(101, "User", "APPROVED"),
        review(303, "User", "APPROVED"),
        review(404, "User", "APPROVED"),
        review(505, "Bot", "APPROVED"),
        review(303, "User", "DISMISSED"),
        review(101, "User", "COMMENTED"),
        review(404, "User", "CHANGES_REQUESTED"),
    ];
    let state = reviewed(&head, reviews, arr![commit(&head)], 1).review_state().await;
    let expected = [
        ("101", ReviewStatus::Approved, false),
        ("303", ReviewStatus::Dismissed, false),
        ("404", ReviewStatus::ChangesRequested, false),
        ("505", ReviewStatus::Approved, true),
    ];
    let expected = expected.map(|(identity, state, bot)| PullReview {
        identity: identity.into(),
        state,
        sha: Some(head.clone()),
        bot,
    });
    assert_eq!(state.reviews, expected);
    let author = PullCommit {
        sha: head.clone(),
        author_identity: Some("900".into()),
        author_email: Some("milo@example.test".into()),
        ..PullCommit::default()
    };
    assert_eq!(state.commits, [author]);
    assert_eq!((state.head_sha, state.requested, state.complete), (head, vec!["101".to_owned()], true));
}

#[tokio::test]
async fn a_commit_names_its_parents_in_order_or_none_when_github_does_not() {
    let (milo, merge, side) = (sha("milo"), sha("merge"), sha("side"));
    let parents = |shas: &[&String]| -> Value { shas.iter().map(|sha| obj! { "sha" => *sha }).collect() };
    let commits = arr![
        commit(&milo).with("parents", parents(&[&sha("base")])),
        commit(&side).with("author", Value::Null),
        commit(&merge).with("parents", parents(&[&milo, &side])).with("author", user(1, "a").with("type", "Bot")),
    ];
    let state = reviewed(&merge, arr![], commits, 3).review_state().await;
    let named: Vec<_> = state.commits.iter().map(|commit| (&commit.sha, commit.parents.clone())).collect();
    assert_eq!(
        named,
        [(&milo, Some(vec![sha("base")])), (&side, None), (&merge, Some(vec![milo.clone(), side.clone()]))]
    );
    let authors: Vec<_> =
        state.commits.iter().map(|commit| (commit.author_identity.as_deref(), commit.bot)).collect();
    assert_eq!(authors, [(Some("900"), false), (None, false), (Some("1"), true)]);
}

#[tokio::test]
async fn a_history_as_long_as_github_lists_or_shorter_than_it_states_is_incomplete() {
    let head = sha("head");
    for (listed, stated, complete) in [(249, 249, true), (250, 250, false), (2, 3, false)] {
        let commits: Value = (0..listed).map(|_| commit(&head)).collect();
        // More than 100 are on several pages; every page here is one GitHub would end at.
        let pages = commits.as_array().unwrap().chunks(100).map(Value::from).collect::<Vec<_>>();
        let fake = Fake::github({
            let head = head.clone();
            move |sent| {
                Some(match sent.path.strip_prefix("/repos/team/repository/pulls/1")? {
                    "" => obj! { "head" => obj! { "sha" => &head }, "commits" => stated }.into(),
                    "/reviews" => arr![],
                    "/commits" => {
                        let page: usize = sent.parameter("page").parse().unwrap();
                        pages.get(page - 1).cloned().unwrap_or_else(|| arr![])
                    }
                    _ => Object::new().into(),
                })
            }
        });
        let state = fake.review_state().await;
        assert_eq!((state.commits.len(), state.complete), (listed, complete));
    }
}

#[tokio::test]
async fn only_the_reviewers_milo_asked_who_are_still_asked_are_withdrawn() {
    let github = Labelled::new();
    // Milo asked 101 and 303. 303 has reviewed since, and a person asked 202.
    github.state().requested = vec![user(101, "alice"), user(202, "carol")];
    let pull = github.pull().await;
    let withdraw = async |identities: &[&str], authority: &Counted| {
        let identities: Vec<String> = identities.iter().map(|id| (*id).into()).collect();
        let (connector, connection) = (&github.connector, &github.connection);
        connector.withdraw_review(&ctx(), connection, &credential(), &pull, &identities, authority).await
    };
    let authority = Counted::default();
    withdraw(&["101", "303"], &authority).await.unwrap();
    assert_eq!(github.written_lines(), ["DELETE /repos/team/repository/pulls/1/requested_reviewers"]);
    assert_eq!(github.writes()[0].body, obj! { "reviewers" => ["alice"] }.into());
    assert_eq!(authority.count(), 2);
    assert_eq!(github.state().requested, [user(202, "carol")]);

    // Nobody Milo asked is asked any more.
    withdraw(&["101"], &authority).await.unwrap();
    assert_eq!((github.writes().len(), authority.count()), (1, 2));

    github.state().head = sha("a person pushed");
    assert_eq!(refusal(withdraw(&["202"], &authority).await), Code::Conflict);
    assert_eq!((github.writes().len(), authority.count()), (1, 2));
}
