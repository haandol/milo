//! Publication onto a real Git remote on loopback, beside a GitHub whose pull requests show its branches: their heads are
//! the pushed ones, and their files are what a branch changed since it left `main`.

use std::collections::HashSet;
use std::ops::Deref;
use std::sync::{Arc, Mutex, MutexGuard};

use base::Result;
use connectors::source::{Authority, BranchPull, Port, PublishInput};
use cstore::{EChangeEncoding, FileChange, Provider, RemotePull, RemotePullState, SourceConnection};
use ctx::Ctx;
use domain::Code;
use git::Repository;
use git::gittest::{self, Remote};
use jsjson::{Object, Value, arr, obj};

use crate::fake::{Answer, Counted, Fake, Sent, credential, ctx, refusal, user};

#[derive(Clone, Debug, PartialEq)]
struct Pull {
    number: usize,
    branch: String,
    title: String,
    body: String,
    draft: bool,
    is_open: bool,
    is_merged: bool,
    /// The last head GitHub showed, which it keeps after the branch of a closed pull request is deleted.
    head: Option<String>,
    author: Object,
}

#[derive(Default)]
struct State {
    pulls: Vec<Pull>,
    /// Whether GitHub opens every pull request as ready.
    ignores_draft: bool,
    /// The writes whose next answer is lost.
    lost: HashSet<&'static str>,
    /// What GitHub answers a created pull request with instead of its number.
    created: Option<Value>,
    /// Whether GitHub shows no pull request any more once one was written.
    fails_after_a_write: bool,
    is_written: bool,
}

struct Publication {
    remote: Arc<Remote>,
    fake: Fake,
    state: Arc<Mutex<State>>,
}

impl Deref for Publication {
    type Target = Fake;
    fn deref(&self) -> &Fake {
        &self.fake
    }
}

/// The account the token authenticates as.
fn viewer() -> Object {
    user(7, "milo-bot")
}

impl Publication {
    fn new() -> Publication {
        Publication::reaching(|remote| remote.url.clone())
    }

    /// Only the address git talks to is another than in production.
    fn reaching(address: impl FnOnce(&Remote) -> String) -> Publication {
        let remote = Arc::new(Remote::new(&[
            ("docs/guide.md", "Order lookup guide has a spelling eror.\n"),
            ("src/order.ts", "export const total = 1\n"),
        ]));
        let state = Arc::new(Mutex::new(State::default()));
        let (served, shared) = (remote.clone(), state.clone());
        let fake = Fake::new(Provider::Github, Repository::at(address(&remote)), move |sent| {
            answer(&mut shared.lock().unwrap(), &served, sent)
        });
        Publication { remote, fake, state }
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap()
    }

    /// Changes the pull request that was opened first, as a person would on GitHub.
    fn change_first(&self, change: impl FnOnce(&mut Pull)) {
        change(self.state().pulls.last_mut().unwrap());
    }

    fn branch(&self) -> Option<String> {
        self.remote.head("milo/task")
    }

    /// The first publication of the task.
    fn input(&self) -> PublishInput {
        PublishInput {
            task_id: "task".into(),
            branch: "milo/task".into(),
            base_sha: self.remote.base.clone(),
            changes: guide("Order lookup guide has a spelling error.\n"),
            title: "Fix spelling".into(),
            body: "Evidence first.".into(),
            draft: true,
            ..PublishInput::default()
        }
    }

    /// The next publication, onto what the last one answered.
    fn update(&self, last: &RemotePull, content: &str) -> PublishInput {
        PublishInput { expected_head: Some(last.head_sha.clone()), changes: guide(content), ..self.input() }
    }

    async fn publish(&self, input: PublishInput) -> Result<RemotePull> {
        self.publish_as(input, &Counted::default()).await
    }

    async fn publish_as(&self, input: PublishInput, authority: &dyn Authority) -> Result<RemotePull> {
        self.connector.publish(&ctx(), &self.connection, &credential(), &input, authority).await
    }

    async fn close(&self, pull: &RemotePull, authority: &dyn Authority) -> Result<bool> {
        self.connector.close_pull(&ctx(), &self.connection, &credential(), pull, authority).await
    }

    /// A person opens another pull request from the branch of the first one. GitHub refuses a second one only for the same
    /// head and base, and lists the newest first.
    fn add_theirs(&self, change: impl FnOnce(&mut Pull)) -> Pull {
        let mut state = self.state();
        let mut theirs =
            Pull { number: 2, title: "Their own".into(), body: "Theirs.".into(), ..state.pulls[0].clone() };
        change(&mut theirs);
        state.pulls.insert(0, theirs.clone());
        theirs
    }

    /// Refuses the publication before the authority is asked and anything is written.
    async fn refuses(&self, input: PublishInput) -> Code {
        self.forget();
        let (authority, before) = (Counted::default(), self.branch());
        let refused = refusal(self.publish_as(input, &authority).await);
        assert_eq!((authority.count(), self.written_lines(), self.branch()), (0, vec![], before));
        refused
    }
}

fn guide(content: &str) -> Vec<FileChange> {
    let content = Some(content.into());
    vec![FileChange { path: "docs/guide.md".into(), content, ..FileChange::new(EChangeEncoding::Utf8) }]
}

fn paths(pull: &RemotePull) -> Vec<&str> {
    pull.files.iter().map(|file| &*file.path).collect()
}

fn changed_files(remote: &Remote, pull: &Pull) -> Vec<String> {
    let range = format!("main...refs/heads/{}", pull.branch);
    let changed = gittest::try_git(&remote.path, &["diff", "--name-only", &range]).unwrap_or_default();
    changed.lines().map(Into::into).collect()
}

fn shown(remote: &Remote, pull: &mut Pull) -> Object {
    if let Some(head) = remote.head(&pull.branch) {
        pull.head = Some(head);
    }
    obj! {
        "number" => pull.number,
        "node_id" => format!("PR_{}", pull.number),
        "html_url" => format!("https://github.com/team/repository/pull/{}", pull.number),
        "head" => obj! { "sha" => Value::or_null(pull.head.as_ref()), "ref" => &pull.branch },
        "base" => obj! { "ref" => "main" },
        "state" => if pull.is_open { "open" } else { "closed" },
        "merged_at" => Value::or_null(pull.is_merged.then_some("2026-11-20T00:00:00Z")),
        "draft" => pull.draft,
        "title" => &pull.title,
        "changed_files" => changed_files(remote, pull).len(),
        "labels" => arr![],
        "mergeable" => true,
        "mergeable_state" => "clean",
        "auto_merge" => Value::Null,
    }
}

/// None is an answer that is lost after what was asked is done.
fn answer(state: &mut State, remote: &Remote, sent: &Sent) -> Option<Answer> {
    match (sent.method.as_str(), &*sent.path) {
        ("GET", "/user") => return Some(Answer::ok(viewer())),
        ("POST", "/graphql") => return converted(state, sent),
        _ => {}
    }
    let path = sent.path.strip_prefix("/repos/team/repository").expect("a path of the repository");
    if let Some((number, rest)) =
        path.strip_prefix("/pulls/").map(|path| path.split_once('/').unwrap_or((path, "")))
    {
        let found = state.pulls.iter_mut().find(|pull| pull.number.to_string() == number);
        let Some(pull) = found else { return Some(Answer::missing()) };
        if sent.method == "GET" && state.fails_after_a_write && state.is_written {
            return Some(Answer::new(503, Object::new()));
        }
        state.is_written |= sent.method == "PATCH";
        return Some(match (sent.method.as_str(), rest) {
            ("GET", "") => Answer::ok(shown(remote, pull)),
            ("PATCH", "") if !pull.is_open => Answer::new(422, Object::new()),
            ("PATCH", "") => {
                if sent.body.member("state").as_js().is_some() {
                    pull.is_open = false;
                } else {
                    let changes = sent.body.as_object().unwrap();
                    (pull.title, pull.body) = (changes.text("title"), changes.text("body"));
                }
                Answer::ok(shown(remote, pull))
            }
            ("GET", "files") => Answer::ok(changed_files(remote, pull).into_iter().map(changed).collect::<Value>()),
            ("GET", "reviews") => Answer::ok(arr![]),
            _ => panic!("GitHub was asked for {}", sent.line()),
        });
    }
    if let Some(branch) = path.strip_prefix("/git/refs/heads/") {
        assert_eq!(sent.method, "DELETE");
        if remote.head(branch).is_none() {
            return Some(Answer::new(422, Object::new()));
        }
        gittest::git(&remote.path, &["update-ref", "-d", &format!("refs/heads/{branch}")]);
        return Some(Answer::new(204, Value::Null));
    }
    Some(match (sent.method.as_str(), path) {
        ("GET", "") => Answer::ok(obj! {
            "id" => 1,
            "full_name" => "team/repository",
            "clone_url" => "https://github.com/team/repository.git",
            "private" => true,
            "permissions" => obj! { "push" => true },
        }),
        ("GET", "/branches/main/protection") => Answer::missing(),
        ("GET", "/pulls") => {
            let pulls = state.pulls.iter().filter(|pull| format!("team:{}", pull.branch) == sent.parameter("head"));
            Answer::ok(pulls.map(listed).collect::<Value>())
        }
        ("POST", "/pulls") => return opened(state, remote, sent),
        ("GET", path) if path.starts_with("/branches/") => {
            let branch = uri::path_unescape(&path["/branches/".len()..]).unwrap();
            match remote.head(&branch.to_string()) {
                Some(head) => Answer::ok(obj! { "commit" => obj! { "sha" => head } }),
                None => Answer::missing(),
            }
        }
        ("GET", path) if path.starts_with("/commits/") => {
            Answer::ok(obj! { "total_count" => 0, "check_runs" => arr![] })
        }
        ("GET", path) if path.starts_with("/compare/") => Answer::missing(),
        ("GET", path) if path.starts_with("/issues/") => Answer::ok(arr![]),
        _ => panic!("GitHub was asked for {}", sent.line()),
    })
}

fn changed(path: String) -> Object {
    obj! {
        "filename" => path, "status" => "modified", "additions" => 1, "deletions" => 1,
        "patch" => "@@ -1 +1 @@\n-old\n+new",
    }
}

fn listed(pull: &Pull) -> Object {
    obj! {
        "number" => pull.number,
        "head" => obj! { "ref" => &pull.branch },
        "state" => if pull.is_open { "open" } else { "closed" },
        "user" => &pull.author,
    }
}

fn opened(state: &mut State, remote: &Remote, sent: &Sent) -> Option<Answer> {
    let body = sent.body.as_object().unwrap();
    let branch = body.text("head");
    let is_taken = state.pulls.iter().any(|pull| pull.branch == branch && pull.is_open);
    if body.text("base") != "main" || remote.head(&branch).is_none() || is_taken {
        return Some(Answer::new(422, Object::new()));
    }
    let number = state.pulls.len() + 1;
    state.pulls.push(Pull {
        number,
        branch,
        title: body.text("title"),
        body: body.text("body"),
        draft: body.bool("draft") == Some(true) && !state.ignores_draft,
        is_open: true,
        is_merged: false,
        head: None,
        author: viewer(),
    });
    state.is_written = true;
    let created = state.created.clone().unwrap_or_else(|| obj! { "number" => number }.into());
    (!state.lost.remove("open")).then(|| Answer::new(201, created))
}

fn converted(state: &mut State, sent: &Sent) -> Option<Answer> {
    let query = sent.body.member("query").as_js().unwrap().to_string();
    let id = sent.body.member("variables").member("id").as_js().unwrap().to_string();
    let pull = state.pulls.iter_mut().find(|pull| format!("PR_{}", pull.number) == id).unwrap();
    pull.draft = query.contains("convertPullRequestToDraft");
    if state.lost.remove("refuse to convert") {
        return Some(Answer::ok(obj! { "errors" => [obj! { "message" => "not found" }] }));
    }
    (!state.lost.remove("convert")).then(|| Answer::ok(obj! { "data" => Object::new() }))
}

#[tokio::test]
async fn a_draft_is_opened_from_the_checked_base_with_the_authority_asked_right_before_each_write() {
    let p = Publication::new();
    let observed = Mutex::new(Vec::new());
    let authority = |_: Ctx| async {
        observed.lock().unwrap().push((p.branch().is_some(), p.writes().len()));
        Ok(())
    };
    let opened = p.publish_as(p.input(), &authority).await.unwrap();
    // The repository, its base branch and the branch's pull requests are read before anything is written.
    let lines = p.lines();
    let written = lines.iter().position(|line| !line.starts_with("GET")).unwrap();
    for read in ["", "/branches/main", "/pulls"] {
        assert!(lines[..written].contains(&format!("GET /repos/team/repository{read}")), "{read}: {lines:?}");
    }
    // Once before the push, twice before the one request that opens the pull request.
    assert_eq!(*observed.lock().unwrap(), [(false, 0), (true, 0), (true, 0)]);
    assert_eq!(p.written_lines(), ["POST /repos/team/repository/pulls"]);
    let body = obj! {
        "title" => "Fix spelling",
        "body" => "Evidence first.",
        "head" => "milo/task",
        "base" => "main",
        "draft" => true,
    };
    assert_eq!(p.writes()[0].body, body.into());

    assert_eq!((&*opened.remote_id, &*opened.branch, opened.draft), ("1", "milo/task", true));
    assert_eq!((opened.state, Some(&opened.head_sha)), (RemotePullState::Open, p.branch().as_ref()));
    assert_eq!(paths(&opened), ["docs/guide.md"]);
    let pushed = gittest::git(&p.remote.path, &["show", &format!("{}:docs/guide.md", opened.head_sha)]);
    assert_eq!(pushed, "Order lookup guide has a spelling error.");
}

#[tokio::test]
async fn nothing_is_written_for_a_moved_base_another_repository_or_an_unknown_pull_request() {
    let p = Publication::new();
    let other =
        SourceConnection { repository_id: "github:https://api.github.com:2".into(), ..p.connection.clone() };
    let authority = Counted::default();
    let refused = p.connector.publish(&ctx(), &other, &credential(), &p.input(), &authority).await;
    assert_eq!(refusal(refused), Code::ProviderDenied);
    let unknown = PublishInput { expected_head: Some("f".repeat(40)), ..p.input() };
    assert_eq!(p.refuses(unknown).await, Code::Conflict);
    p.remote.land("docs/other.md", "merged elsewhere\n");
    assert_eq!(p.refuses(p.input()).await, Code::Conflict);
    assert_eq!((authority.count(), p.branch()), (0, None));
}

#[tokio::test]
async fn nothing_is_written_when_the_repository_cannot_be_fetched() {
    let p = Publication::reaching(|_| format!("git://127.0.0.1:{}/remote.git", gittest::closed_port()));
    assert_eq!(p.refuses(p.input()).await, Code::ProviderUnavailable);
}

#[tokio::test]
async fn an_update_changes_the_same_pull_request_and_converts_its_draft_state() {
    let p = Publication::new();
    let first = p.publish(p.input()).await.unwrap();
    p.forget();
    let ready = PublishInput { draft: false, ..p.update(&first, "Revised guide.\n") };
    let authority = Counted::default();
    let ready = p.publish_as(ready, &authority).await.unwrap();
    assert_eq!(p.written_lines(), ["PATCH /repos/team/repository/pulls/1", "POST /graphql"]);
    assert_eq!(authority.count(), 5);
    let conversion = &p.writes()[1].body;
    let query = "mutation MiloDraft($id: ID!) { markPullRequestReadyForReview(input: {pullRequestId: $id}) { pullRequest { id isDraft } } }";
    assert_eq!(*conversion, obj! { "query" => query, "variables" => obj! { "id" => "PR_1" } }.into());
    assert_eq!((&*ready.remote_id, ready.draft), ("1", false));
    let parent = gittest::git(&p.remote.path, &["rev-parse", &format!("{}^", ready.head_sha)]);
    assert_eq!(parent, first.head_sha);

    // The same tree goes back to a draft without an empty commit.
    p.forget();
    let back = p.publish(p.update(&ready, "Revised guide.\n")).await.unwrap();
    assert_eq!((&*back.remote_id, back.draft, &back.head_sha), ("1", true, &ready.head_sha));
    let query = p.writes()[1].body.member("query").as_js().unwrap().to_string();
    assert!(query.contains("convertPullRequestToDraft"), "{query}");
    assert_eq!(p.state().pulls.len(), 1);
}

#[tokio::test]
async fn a_conversion_that_was_refused_or_whose_answer_was_lost_has_an_unknown_outcome() {
    let p = Publication::new();
    let first = p.publish(p.input()).await.unwrap();
    for lost in ["convert", "refuse to convert"] {
        p.state().lost.insert(lost);
        p.change_first(|pull| pull.draft = true);
        p.forget();
        let ready = PublishInput { draft: false, changes: p.input().changes, ..p.update(&first, "") };
        assert_eq!(refusal(p.publish(ready).await), Code::OutcomeUnknown, "{lost}");
        assert_eq!(p.written_lines(), ["PATCH /repos/team/repository/pulls/1", "POST /graphql"], "{lost}");
    }
}

#[tokio::test]
async fn an_update_after_the_base_moved_shows_only_the_candidate() {
    let p = Publication::new();
    let first = p.publish(p.input()).await.unwrap();
    let moved = p.remote.land("docs/other.md", "merged elsewhere\n");
    let head = Some(first.head_sha.clone());
    let updated =
        p.publish(PublishInput { base_sha: moved.clone(), expected_head: head, ..p.input() }).await.unwrap();
    assert_eq!((&*updated.remote_id, &updated.base_sha, paths(&updated)), ("1", &moved, vec!["docs/guide.md"]));
    assert_eq!(gittest::git(&p.remote.path, &["merge-base", "main", &updated.head_sha]), moved);
}

#[tokio::test]
async fn a_head_a_person_moved_and_the_branch_of_a_merged_pull_request_are_left_alone() {
    let p = Publication::new();
    let first = p.publish(p.input()).await.unwrap();
    let update = p.update(&first, "Revised guide.\n");
    let human = p.remote.human_commit(&first.head_sha, "Human follow-up");
    gittest::git(&p.remote.path, &["update-ref", "refs/heads/milo/task", &human, &first.head_sha]);
    assert_eq!(p.refuses(update.clone()).await, Code::Conflict);

    gittest::git(&p.remote.path, &["update-ref", "refs/heads/milo/task", &first.head_sha, &human]);
    p.change_first(|pull| (pull.is_open, pull.is_merged) = (false, true));
    assert_eq!(p.refuses(update).await, Code::Conflict);
}

#[tokio::test]
async fn milos_pull_requests_are_told_by_the_openers_id_not_the_login() {
    let p = Publication::new();
    p.publish(p.input()).await.unwrap();
    p.change_first(|pull| pull.is_open = false);
    p.add_theirs(|theirs| (theirs.is_open, theirs.author) = (true, user(9, "milo-bot")));
    p.forget();
    let pulls =
        async |branch: &str| p.connector.branch_pulls(&ctx(), &p.connection, &credential(), branch).await.unwrap();
    let expected = [("2", false), ("1", true)].map(|(id, milo)| BranchPull { remote_id: id.into(), milo });
    assert_eq!(pulls("milo/task").await, expected);
    assert_eq!(pulls("milo/other").await, []);
    assert!(p.writes().is_empty());
}

#[tokio::test]
async fn an_update_goes_to_milos_own_pull_request_while_a_persons_is_listed_first() {
    for is_open in [true, false] {
        let p = Publication::new();
        let first = p.publish(p.input()).await.unwrap();
        let theirs = p.add_theirs(|theirs| (theirs.is_open, theirs.author) = (is_open, user(9, "a-person")));
        let found = p.connector.find_pull(&ctx(), p.target(), &credential(), "milo/task").await.unwrap();
        assert_eq!(found.unwrap().remote_id, "2");
        p.forget();
        let input = PublishInput {
            expected_pull: Some("1".into()),
            title: "Fix again".into(),
            ..p.update(&first, "A second rewrite.\n")
        };
        let updated = p.publish(input).await.unwrap();
        assert_eq!((&*updated.remote_id, updated.state, updated.draft), ("1", RemotePullState::Open, true));
        assert_eq!(Some(&updated.head_sha), p.branch().as_ref());
        let parent = gittest::git(&p.remote.path, &["rev-parse", &format!("{}^", updated.head_sha)]);
        assert_eq!(parent, first.head_sha);
        assert_eq!(p.written_lines(), ["PATCH /repos/team/repository/pulls/1"]);
        let state = p.state();
        assert_eq!(state.pulls[1].title, "Fix again");
        assert_eq!(Pull { head: theirs.head.clone(), ..state.pulls[0].clone() }, theirs);
    }
}

#[tokio::test]
async fn an_update_of_milos_pull_request_is_refused_once_a_person_closed_it() {
    let p = Publication::new();
    let first = p.publish(p.input()).await.unwrap();
    p.change_first(|pull| pull.is_open = false);
    p.add_theirs(|theirs| (theirs.is_open, theirs.author) = (true, user(9, "a")));
    let input = PublishInput { expected_pull: Some("1".into()), ..p.update(&first, "Revised guide.\n") };
    assert_eq!(p.refuses(input).await, Code::Conflict);
}

#[tokio::test]
async fn a_draft_state_that_reads_back_otherwise_is_an_unknown_outcome() {
    let p = Publication::new();
    p.state().ignores_draft = true;
    assert_eq!(refusal(p.publish(p.input()).await), Code::OutcomeUnknown);
    assert_eq!(p.written_lines(), ["POST /repos/team/repository/pulls"]);
    assert_eq!(p.state().pulls.len(), 1);
}

#[tokio::test]
async fn a_pull_request_whose_answer_was_lost_is_found_and_not_opened_again() {
    let p = Publication::new();
    p.state().lost.insert("open");
    assert_eq!(refusal(p.publish(p.input()).await), Code::OutcomeUnknown);
    assert_eq!(p.written_lines(), ["POST /repos/team/repository/pulls"]);
    let found = p.connector.find_pull(&ctx(), p.target(), &credential(), "milo/task").await.unwrap().unwrap();
    assert_eq!((&*found.remote_id, found.draft, paths(&found)), ("1", true, vec!["docs/guide.md"]));
    assert_eq!(Some(found.head_sha), p.branch());
    assert_eq!(p.writes().len(), 1);
}

#[tokio::test]
async fn a_created_pull_request_whose_answer_does_not_name_it_is_an_unknown_outcome() {
    for created in [Value::Null, arr![], Object::new().into(), obj! { "number" => "first" }.into()] {
        let p = Publication::new();
        p.state().created = Some(created.clone());
        assert_eq!(refusal(p.publish(p.input()).await), Code::OutcomeUnknown, "{created:?}");
        assert_eq!(p.written_lines(), ["POST /repos/team/repository/pulls"], "{created:?}");
        assert_eq!(p.state().pulls.len(), 1, "{created:?}");
    }
}

#[tokio::test]
async fn a_written_pull_request_that_cannot_be_read_back_is_an_unknown_outcome() {
    let p = Publication::new();
    p.state().fails_after_a_write = true;
    assert_eq!(refusal(p.publish(p.input()).await), Code::OutcomeUnknown);
    assert_eq!(p.written_lines(), ["POST /repos/team/repository/pulls"]);

    // An update, and one that has a conversion before it.
    for draft in [true, false] {
        let p = Publication::new();
        let first = p.publish(p.input()).await.unwrap();
        (p.state().fails_after_a_write, p.state().is_written) = (true, false);
        p.forget();
        let update = PublishInput { draft, ..p.update(&first, "Revised guide.\n") };
        assert_eq!(refusal(p.publish(update).await), Code::OutcomeUnknown, "{draft}");
        assert_eq!(p.written_lines(), ["PATCH /repos/team/repository/pulls/1"], "{draft}");
    }
}

#[tokio::test]
async fn a_closed_pull_request_stays_unmerged_and_its_branch_is_deleted() {
    let p = Publication::new();
    let pull = p.publish(p.input()).await.unwrap();
    p.forget();
    let authority = Counted::default();
    assert!(p.close(&pull, &authority).await.unwrap());
    assert_eq!(p.branch(), None);
    assert!(!p.state().pulls[0].is_open && !p.state().pulls[0].is_merged);
    let writes = ["PATCH /repos/team/repository/pulls/1", "DELETE /repos/team/repository/git/refs/heads/milo/task"];
    assert_eq!((p.written_lines(), authority.count()), (writes.map(String::from).into(), 2));

    p.forget();
    assert!(p.close(&pull, &authority).await.unwrap());
    assert_eq!((p.written_lines(), authority.count()), (vec![], 2));
}

#[tokio::test]
async fn a_merged_pull_request_is_not_closed_and_a_branch_past_the_head_is_not_deleted() {
    let p = Publication::new();
    let first = p.publish(p.input()).await.unwrap();
    let input = PublishInput { expected_pull: Some("1".into()), ..p.update(&first, "moved\n") };
    let moved = p.publish(input).await.unwrap();
    p.forget();
    assert!(!p.close(&first, &Counted::default()).await.unwrap());
    assert_eq!(p.branch(), Some(moved.head_sha.clone()));
    assert_eq!(p.written_lines(), ["PATCH /repos/team/repository/pulls/1"]);

    p.change_first(|pull| pull.is_merged = true);
    p.forget();
    assert_eq!(refusal(p.close(&moved, &Counted::default()).await), Code::Conflict);
    assert!(p.writes().is_empty());
}
