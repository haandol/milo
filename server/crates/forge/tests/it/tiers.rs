use std::ops::Deref;
use std::sync::{Arc, Mutex, MutexGuard};

use connectors::source::{Port, TierComment};
use cstore::{Provider, RemotePull};
use domain::Code;
use git::Repository;
use http::Method;
use jsjson::{Object, Value, arr, obj};
use reviewtier::{TIER_COMMENT_MARKER, Tier};

use crate::fake::{Answer, Counted, Fake, Sent, credential, ctx, pull_at, refusal, sha, user};
use crate::wire::{Wire, base};

/// The account the token authenticates as.
const VIEWER: i64 = 909;

pub struct State {
    pub head: String,
    pub labels: Vec<String>,
    pub requested: Vec<Object>,
    pub comments: Vec<Object>,
    /// What GitHub answers a posted comment with.
    pub posted: Value,
}

/// A GitHub that keeps the labels, the requested reviewers and the comments of one open pull request.
pub struct Labelled {
    fake: Fake,
    state: Arc<Mutex<State>>,
}

impl Deref for Labelled {
    type Target = Fake;
    fn deref(&self) -> &Fake {
        &self.fake
    }
}

impl Labelled {
    pub fn new() -> Labelled {
        let state = Arc::new(Mutex::new(State {
            head: sha("label-head"),
            labels: Vec::new(),
            requested: Vec::new(),
            comments: Vec::new(),
            posted: obj! { "id" => 77 }.into(),
        }));
        let shared = state.clone();
        let fake = Fake::new(Provider::Github, Repository::new(Vec::new()), move |sent| {
            Some(answer(&mut shared.lock().unwrap(), sent))
        });
        Labelled { fake, state }
    }

    pub fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap()
    }

    fn labels(&self) -> Vec<String> {
        let mut labels = self.state().labels.clone();
        labels.sort();
        labels
    }

    async fn set_tier(&self, pull: &RemotePull, tier: Option<Tier>, authority: &Counted) -> base::Result<()> {
        let (connector, connection) = (&self.fake.connector, &self.fake.connection);
        connector.set_tier_label(&ctx(), connection, &credential(), pull, tier, authority).await
    }
}

fn answer(state: &mut State, sent: &Sent) -> Answer {
    if sent.path == "/user" {
        return Answer::ok(user(VIEWER, "milo-bot"));
    }
    let path = sent.path.strip_prefix("/repos/team/repository").expect("a path of the repository");
    let named = |key: &str| -> Vec<String> {
        sent.body.member(key).as_array().unwrap().iter().map(|name| name.as_js().unwrap().to_string()).collect()
    };
    if sent.method == Method::DELETE
        && let Some(removed) = path.strip_prefix("/issues/1/labels/")
    {
        let removed = uri::path_unescape(removed).unwrap().to_string();
        state.labels.retain(|label| *label != removed);
        return Answer::ok(arr![]);
    }
    match (sent.method.as_str(), path) {
        ("POST", "/issues/1/labels") => {
            state.labels.extend(named("labels"));
            Answer::ok(arr![])
        }
        ("POST", "/issues/1/comments") => Answer::new(201, state.posted.clone()),
        ("PATCH", "/issues/comments/12") => Answer::ok(obj! { "id" => 12 }),
        ("DELETE", "/pulls/1/requested_reviewers") => {
            let removed = named("reviewers");
            state.requested.retain(|user| !removed.contains(&user.text("login")));
            Answer::ok(Object::new())
        }
        ("GET", "/pulls/1/requested_reviewers") => {
            Answer::ok(obj! { "users" => state.requested.clone(), "teams" => arr![] })
        }
        ("GET", "/pulls/1") => Answer::ok(obj! {
            "number" => 1,
            "html_url" => "https://github.com/team/repository/pull/1",
            "head" => obj! { "sha" => &state.head, "ref" => "milo/test" },
            "base" => obj! { "sha" => base(), "ref" => "main" },
            "state" => "open",
            "title" => "Fix",
            "changed_files" => 0,
            "labels" => state.labels.iter().map(|name| obj! { "name" => name }).collect::<Value>(),
        }),
        ("GET", "/branches/main") => Answer::ok(obj! { "commit" => obj! { "sha" => base() } }),
        ("GET", "/issues/1/comments") => Answer::ok(state.comments.clone()),
        ("GET", "/pulls/1/files" | "/pulls/1/reviews") => Answer::ok(arr![]),
        ("GET", path) if path.ends_with("/check-runs") => {
            Answer::ok(obj! { "total_count" => 0, "check_runs" => arr![] })
        }
        ("GET", path) if path.ends_with("/protection") || path.starts_with("/compare/") => Answer::missing(),
        _ => panic!("GitHub was asked for {}", sent.line()),
    }
}

#[tokio::test]
async fn a_tier_replaces_every_other_tier_label_and_leaves_what_people_attached() {
    let github = Labelled::new();
    let authority = Counted::default();
    github.state().labels =
        ["keep-human-label", "milo:review-low", "milo:review-medium", "needs-design"].map(String::from).into();
    let pull = github.pull().await;
    github.set_tier(&pull, Some(Tier::High), &authority).await.unwrap();
    assert_eq!(
        github.written_lines(),
        [
            "POST /repos/team/repository/issues/1/labels",
            "DELETE /repos/team/repository/issues/1/labels/milo%3Areview-low",
            "DELETE /repos/team/repository/issues/1/labels/milo%3Areview-medium",
        ]
    );
    assert_eq!(github.writes()[0].body, obj! { "labels" => ["milo:review-high"] }.into());
    assert_eq!(github.writes()[1].body, Value::Null);
    assert_eq!(github.labels(), ["keep-human-label", "milo:review-high", "needs-design"]);
    assert_eq!(authority.count(), 4);

    // The label that is in place is not written again.
    github.set_tier(&pull, Some(Tier::High), &authority).await.unwrap();
    assert_eq!(github.writes().len(), 3);

    // Withdrawing the tier removes only Milo's label.
    github.set_tier(&pull, None, &authority).await.unwrap();
    assert_eq!(github.labels(), ["keep-human-label", "needs-design"]);
}

#[tokio::test]
async fn a_tier_judged_for_another_head_is_not_shown() {
    let github = Labelled::new();
    github.state().labels = vec!["keep-human-label".into()];
    let judged = github.pull().await;
    github.state().head = sha("a person pushed");
    let authority = Counted::default();
    assert_eq!(refusal(github.set_tier(&judged, Some(Tier::High), &authority).await), Code::Conflict);
    assert_eq!((authority.count(), github.writes().len()), (0, 0));
    assert_eq!(github.labels(), ["keep-human-label"]);
}

#[tokio::test]
async fn the_tier_comment_is_the_one_the_connections_own_account_wrote() {
    let github = Labelled::new();
    let body = format!("{TIER_COMMENT_MARKER}\n## Milo 리뷰 등급: low · 필요 사람 승인 0명");
    let find = async || {
        let (connector, connection) = (&github.connector, &github.connection);
        connector.tier_comment(&ctx(), connection, &credential(), &pull_at(&sha("label-head"))).await.unwrap()
    };
    let comment = |id: i64, author: i64| obj! { "id" => id, "body" => &body, "user" => user(author, "milo-bot") };
    // A person pasted the marker and the very text Milo would write.
    github.state().comments = vec![comment(11, 202)];
    assert_eq!(find().await, None);
    github.state().comments.push(comment(12, VIEWER));
    assert_eq!(find().await, Some(TierComment { id: "12".into(), body: body.clone() }));
    assert!(github.writes().is_empty());
}

#[tokio::test]
async fn a_tier_comment_is_changed_in_place_or_posted_once() {
    let github = Labelled::new();
    let authority = Counted::default();
    let upsert = async |id: Option<&str>, body: &str| {
        let (connector, connection, pull) = (&github.connector, &github.connection, pull_at(&sha("label-head")));
        connector.upsert_tier_comment(&ctx(), connection, &credential(), &pull, id, body, &authority).await
    };
    let body = format!("{TIER_COMMENT_MARKER} low");
    assert_eq!(upsert(None, &body).await.unwrap(), "77");
    assert_eq!(upsert(Some("12"), &body).await.unwrap(), "12");
    assert_eq!(
        github.written_lines(),
        ["POST /repos/team/repository/issues/1/comments", "PATCH /repos/team/repository/issues/comments/12"]
    );
    assert_eq!(github.writes()[0].body, obj! { "body" => &body }.into());
    assert_eq!(authority.count(), 4);

    assert_eq!(refusal(upsert(None, "without the marker").await), Code::InvalidInput);
    assert_eq!(refusal(upsert(Some("12/../13"), &body).await), Code::InvalidInput);
    assert_eq!((github.writes().len(), authority.count()), (2, 4));
}

#[tokio::test]
async fn a_posted_tier_comment_whose_answer_does_not_name_it_is_an_unknown_outcome() {
    let github = Labelled::new();
    let (connector, connection, pull) = (&github.connector, &github.connection, pull_at(&sha("label-head")));
    for posted in [Value::Null, arr![], Object::new().into(), obj! { "id" => "first" }.into()] {
        github.state().posted = posted.clone();
        github.forget();
        let authority = Counted::default();
        let upserted = connector
            .upsert_tier_comment(&ctx(), connection, &credential(), &pull, None, TIER_COMMENT_MARKER, &authority)
            .await;
        assert_eq!(refusal(upserted), Code::OutcomeUnknown, "{posted:?}");
        assert_eq!(github.written_lines(), ["POST /repos/team/repository/issues/1/comments"], "{posted:?}");
    }
}

#[tokio::test]
async fn gitlab_has_no_reviews_and_tiers_of_milos() {
    let gitlab = Wire::new(Provider::Gitlab);
    let (connector, connection, pull) = (&gitlab.connector, &gitlab.connection, pull_at(&sha("head")));
    let (ctx, credential, authority) = (ctx(), credential(), Counted::default());
    let label = connector.set_tier_label(&ctx, connection, &credential, &pull, None, &authority).await;
    assert_eq!(refusal(label), Code::NotReady);
    let comment =
        connector.upsert_tier_comment(&ctx, connection, &credential, &pull, None, TIER_COMMENT_MARKER, &authority);
    assert_eq!(refusal(comment.await), Code::NotReady);
    assert_eq!(refusal(connector.tier_comment(&ctx, connection, &credential, &pull).await), Code::NotReady);
    assert_eq!(refusal(connector.review_state(&ctx, connection, &credential, &pull, &[]).await), Code::NotReady);
    let withdrawn = connector.withdraw_review(&ctx, connection, &credential, &pull, &[], &authority).await;
    assert_eq!(refusal(withdrawn), Code::NotReady);
    assert!(gitlab.sent().is_empty());
}
