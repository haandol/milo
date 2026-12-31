use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use base::{Error, Result};
use control_testkit::{Call, Case, FakeSource, PortCall, SOURCE_OPERATIONS, SourceQuestion, TestClock, World};
use control_testkit::{json, read, recorded, text_at};
use cruntime::RuntimeSnapshot;
use cstore::{RemotePull, RemotePullState};
use domain::{Code, ensure};
use jsjson::{Object, Value, arr, obj};
use platform::hash_text;
use store::Kind;

const GUIDE: &str = "docs/guide.md";

/// The approval rule Milo gave a CodeCommit pull request, its members in the order of their names.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Rule {
    pub required: i64,
    pub members: Vec<String>,
}

/// Milo's write of a pull request's approval rule.
#[derive(Clone, Debug)]
pub struct RuleWrite {
    pub at: i64,
    pub remote_id: String,
    /// The rule it left.
    pub rule: Option<Rule>,
}

/// A source provider that keeps the pull requests of the recorded project, with their rules, reviews, comments and commits,
/// and lets Milo change them as a provider does. It publishes nothing.
///
/// It answers the world's [`FakeSource`], where a test refuses, delays or replaces an operation:
/// `source.on("merge").set(..)`, which may ask [`Provider::answer`] for what it would have answered. [`Provider::serve`] gives
/// the operation back.
pub struct Provider {
    clock: Arc<TestClock>,
    state: Mutex<State>,
}

struct State {
    /// The tip of the target branch.
    target: String,
    pulls: Vec<HeldPull>,
    commits: HashMap<String, Commit>,
    snapshots: HashMap<String, RuntimeSnapshot>,
    rule_writes: Vec<RuleWrite>,
    merges: usize,
}

/// A pull request with what the provider keeps of it.
struct HeldPull {
    remote: RemotePull,
    /// Whether approval rules hold its reviews, as on CodeCommit.
    has_rules: bool,
    rule: Option<Rule>,
    requested: Vec<String>,
    /// As the provider answers them.
    reviews: Vec<Object>,
    comment: Option<Object>,
    is_branch_deleted: bool,
}

#[derive(Default)]
struct Commit {
    author_identity: Option<String>,
    author_email: Option<String>,
    /// None while nobody knows them.
    parents: Option<Vec<String>>,
}

/// The first commit of the recorded project.
pub fn base_sha() -> String {
    sha("base")
}

/// The id the recorded provider gave the commit of the name.
pub fn sha(name: &str) -> String {
    hash_text(name)[..40].to_owned()
}

/// What the recorded call asked the source provider of the pull request, as far as it was answered.
fn answered<'a>(call: &'a Call, remote_id: &'a str) -> impl Iterator<Item = &'a PortCall> {
    let answered =
        call.ports.iter().filter(|asked| asked.port == "source" && !asked.pending && asked.failure.is_none());
    answered.filter(move |asked| asked_of(asked) == remote_id)
}

/// The id of the pull request that the question asks of; empty when it asks of none.
fn asked_of(asked: &PortCall) -> String {
    match asked.args.get(2) {
        Some(Value::String(id)) => id.to_string(),
        Some(Value::Object(pull)) => pull.text("remoteId"),
        _ => String::new(),
    }
}

fn sorted(mut identities: Vec<String>) -> Vec<String> {
    identities.sort_unstable();
    identities
}

fn texts(object: &Object, key: &str) -> Vec<String> {
    records::string_list(object.member(key))
}

/// The objects of the list that the object has as `key`.
fn objects<'a>(object: &'a Object, key: &str) -> impl Iterator<Item = &'a Object> + use<'a> {
    object.array(key).unwrap_or_default().iter().filter_map(Value::as_object)
}

impl HeldPull {
    /// The pull request of the record as the provider answered the recorded call: its first read, and what was first read
    /// of its reviews and its comment before the call wrote them. What the call did not read is as the record says Milo
    /// left it.
    fn of(record: &Object, call: &Call, has_rules: bool) -> HeldPull {
        let recorded: RemotePull = read(record.member("remote").clone());
        let remote_id = recorded.remote_id.clone();
        let asked = || answered(call, &remote_id);
        let shown = asked().find(|asked| asked.operation == "pull").map(|asked| read(asked.answer.clone()));
        let mut unwritten = asked().take_while(|asked| !is_review_write(asked));
        let reviewed =
            unwritten.find(|asked| asked.operation == "reviewState").and_then(|asked| asked.answer.as_object());
        let mut uncommented = asked().take_while(|asked| asked.operation != "upsertTierComment");
        let comment = uncommented.find(|asked| asked.operation == "tierComment" && asked.answered().is_some());
        let comment = comment.and_then(|asked| asked.answer.as_object().cloned()).or_else(|| {
            let id = text_at(record, "tierComment.id");
            (!id.is_empty()).then(|| obj! { "id" => id, "body" => "<!-- milo-review-tier -->" })
        });
        let mut held = HeldPull {
            remote: shown.unwrap_or(recorded),
            has_rules,
            rule: None,
            requested: Vec::new(),
            reviews: Vec::new(),
            comment,
            is_branch_deleted: false,
        };
        let written = record.object("providerReview");
        if let Some(state) = reviewed {
            held.requested = texts(state, "requested");
            held.reviews = objects(state, "reviews").cloned().collect();
            held.rule = state.object("rule").map(|rule| Rule::of(rule, "members"));
        } else if let Some(written) = written.filter(|written| Rule::of(written, "identities").required > 0) {
            held.requested = texts(written, "identities");
            held.rule = has_rules.then(|| Rule::of(written, "identities"));
        }
        held
    }

    /// Whether the pull request is at the head Milo saw.
    fn is_at(&self, pull: &RemotePull) -> bool {
        self.remote.head_sha == pull.head_sha
    }

    /// Whether the pull request still is what Milo saw, protected, approved and without a conflict.
    fn may_merge(&self, pull: &RemotePull) -> bool {
        let remote = &self.remote;
        self.is_at(pull)
            && remote.base_sha == pull.base_sha
            && remote.protection_satisfied == Some(true)
            && remote.approvals_satisfied == Some(true)
            && remote.conflict != Some(true)
    }

    /// Asks the people for their review. With approval rules they replace who was asked before and become the rule's
    /// members; without, they join them.
    fn request_review(&mut self, request: &Value) {
        let request = request.as_object().expect("a review request");
        let asked: Vec<String> = objects(request, "reviewers").map(|reviewer| reviewer.text("identity")).collect();
        let required = request.number("required").unwrap_or_default() as i64;
        if self.has_rules {
            self.rule = (required > 0).then(|| Rule { required, members: sorted(asked.clone()) });
            self.requested = asked;
        } else {
            self.requested = records::unique(self.requested.drain(..).chain(asked));
        }
    }
}

fn is_review_write(asked: &PortCall) -> bool {
    matches!(&*asked.operation, "requestReview" | "withdrawReview")
}

impl Rule {
    fn of(rule: &Object, members: &str) -> Rule {
        let required = rule.number("required").unwrap_or_default() as i64;
        Rule { required, members: sorted(texts(rule, members)) }
    }
}

impl Provider {
    /// Answers the world's source port with what the recorded provider had when the call began.
    pub async fn of(world: &World, case: &Case, call: &Call) -> Arc<Provider> {
        let projects = world.list(Kind::Projects).await;
        let provider = |record: &Object| {
            let project = projects.iter().find(|project| project.text("id") == record.text("projectId"));
            project.map(|project| text_at(project, "connection.provider")).unwrap_or_default()
        };
        let records = world.list(Kind::Pulls).await;
        let has_rules = |record: &Object| provider(record) == "codecommit";
        let pulls = records.iter().map(|record| HeldPull::of(record, call, has_rules(record))).collect();
        let probes = call.ports.iter().filter(|asked| asked.port == "source" && asked.operation == "probe");
        let target =
            probes.filter_map(|probe| probe.answered()?.as_object()).last().map(|probe| probe.text("branchSha"));
        let state = State {
            target: target.unwrap_or_else(base_sha),
            pulls,
            commits: commits(call, &records),
            snapshots: snapshots(case),
            rule_writes: Vec::new(),
            merges: 0,
        };
        let provider = Arc::new(Provider { clock: world.clock.clone(), state: Mutex::new(state) });
        for operation in SOURCE_OPERATIONS.into_iter().filter(|operation| *operation != "publish") {
            provider.serve(&world.source, operation);
        }
        provider
    }

    /// Answers the operation by itself again.
    pub fn serve(self: &Arc<Self>, source: &FakeSource, operation: &str) {
        let provider = self.clone();
        source.on(operation).set(move |asked| provider.answer(&asked));
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The pull request as the provider shows it.
    pub fn pull(&self, remote_id: &str) -> RemotePull {
        self.state().held(remote_id).remote.clone()
    }

    /// Changes the pull request, as people and CI do on the provider.
    pub fn edit(&self, remote_id: &str, change: impl FnOnce(&mut RemotePull)) {
        change(&mut self.state().held(remote_id).remote);
    }

    /// Adds a pull request that Milo did not deliver.
    pub fn add_pull(&self, remote: RemotePull) {
        self.state().pulls.push(HeldPull {
            remote,
            has_rules: true,
            rule: None,
            requested: Vec::new(),
            reviews: Vec::new(),
            comment: None,
            is_branch_deleted: false,
        });
    }

    pub fn rule(&self, remote_id: &str) -> Option<Rule> {
        self.state().held(remote_id).rule.clone()
    }

    /// Milo's writes of approval rules so far, in order.
    pub fn rule_writes(&self) -> Vec<RuleWrite> {
        self.state().rule_writes.clone()
    }

    /// How many pull requests Milo merged.
    pub fn merges(&self) -> usize {
        self.state().merges
    }

    /// Milo's comment about the pull request's tier; empty without one.
    pub fn comment(&self, remote_id: &str) -> String {
        self.state().held(remote_id).comment.as_ref().map(|comment| comment.text("body")).unwrap_or_default()
    }

    pub fn is_branch_deleted(&self, remote_id: &str) -> bool {
        self.state().held(remote_id).is_branch_deleted
    }

    /// Takes every review of the pull request away.
    pub fn clear_reviews(&self, remote_id: &str) {
        self.state().held(remote_id).reviews.clear();
    }

    /// Approves the commit as the provider's user `identity`, whose earlier review the approval replaces.
    pub fn approve_commit(&self, remote_id: &str, identity: &str, sha: &str) {
        let mut state = self.state();
        let reviews = &mut state.held(remote_id).reviews;
        reviews.retain(|review| review.text("identity") != identity);
        reviews.push(obj! { "identity" => identity, "state" => "approved", "sha" => sha, "bot" => false });
    }

    /// Records whose children the commit is.
    pub fn set_parents(&self, sha: &str, parents: Vec<String>) {
        self.state().commits.entry(sha.to_owned()).or_default().parents = Some(parents);
    }

    /// Adds a commit of a person to the pull request, one of the provider's user `identity` with the email if any, and
    /// answers its id.
    pub fn push(&self, remote_id: &str, identity: &str, email: Option<&str>) -> String {
        let mut state = self.state();
        let current = state.held(remote_id).remote.head_sha.clone();
        let head = sha(&format!("human-{current}{GUIDE}"));
        let mut snapshot = state.snapshot(&current);
        for file in snapshot.files.iter_mut().filter(|file| file.path == GUIDE) {
            let text = format!("{}Human edit.\n", file.content.take().unwrap_or_default());
            file.digest = hash_text(&text);
            file.content = Some(text);
        }
        state.snapshots.insert(head.clone(), RuntimeSnapshot { sha: head.clone(), ..snapshot });
        let commit = Commit {
            author_identity: Some(identity.to_owned()),
            author_email: email.map(str::to_owned),
            parents: Some(vec![current]),
        };
        state.commits.insert(head.clone(), commit);
        let remote = &mut state.held(remote_id).remote;
        remote.head_sha.clone_from(&head);
        for check in &mut remote.checks {
            check.head_sha.clone_from(&head);
        }
        head
    }

    /// What the provider answers the question by itself, having done what it asks for.
    pub fn answer(&self, asked: &SourceQuestion) -> Result<Value> {
        let mut state = self.state();
        let first = || asked.text(0);
        match asked.operation {
            "probe" => Ok(state.probe(asked)),
            "verifyReviewer" => Ok(reviewer(&first())),
            "snapshot" => Ok(json(&state.snapshot(&first()))),
            "containsCommit" => Ok(Value::or_null(state.contains(first(), &asked.text(1)))),
            "findPull" => Ok(Value::or_null(state.on_branch(&first()).map(|held| json(&held.remote)))),
            "readBranch" => Ok(Value::or_null(state.on_branch(&first()).map(|held| &held.remote.head_sha))),
            "branchPulls" => {
                let pulls = state.on_branch(&first()).into_iter();
                Ok(pulls.map(|held| obj! { "remoteId" => &held.remote.remote_id, "milo" => true }).collect())
            }
            "pull" => {
                let held = state.pulls.iter().find(|held| held.remote.remote_id == first());
                Ok(json(&held.ok_or(Code::NotFound)?.remote))
            }
            _ => state.answer(asked, &asked.read(0), self.clock.now()),
        }
    }
}

impl State {
    /// The answer to a question of the pull request as Milo saw it.
    fn answer(&mut self, asked: &SourceQuestion, pull: &RemotePull, now: i64) -> Result<Value> {
        let (remote_id, is_on_target) = (&pull.remote_id, self.target == pull.base_sha);
        let held = self.held(remote_id);
        match asked.operation {
            "ciFailures" => return Ok(arr![]),
            "rerunChecks" => return Ok(asked.input[1].clone()),
            "reviewState" => return Ok(self.review_state(remote_id, &asked.read::<Vec<String>>(1))),
            "tierComment" => return Ok(Value::or_null(held.comment.clone())),
            "upsertTierComment" => {
                let id = asked.input[1].as_js().map(ToString::to_string);
                let id = id.unwrap_or_else(|| format!("comment-{remote_id}"));
                held.comment = Some(obj! { "id" => &id, "body" => asked.text(2) });
                return Ok(id.into());
            }
            "setTierLabel" => {
                ensure(held.is_at(pull), Code::Conflict)?;
                held.remote.labels.retain(|label| !label.starts_with("milo:review-"));
                let tier = asked.input[1].as_js();
                held.remote.labels.extend(tier.map(|tier| format!("milo:review-{tier}")));
            }
            "requestReview" => {
                held.request_review(&asked.input[1]);
                let write = RuleWrite { at: now, remote_id: remote_id.clone(), rule: held.rule.clone() };
                self.rule_writes.push(write);
            }
            "withdrawReview" => {
                ensure(held.is_at(pull), Code::Conflict)?;
                let withdrawn: Vec<String> = asked.read(1);
                held.requested.retain(|identity| !withdrawn.contains(identity));
                held.rule = None;
            }
            "merge" => {
                ensure(is_on_target && held.may_merge(pull), Code::Conflict)?;
                held.remote.state = RemotePullState::Merged;
                self.merges += 1;
            }
            "cancelMerge" => held.remote.merge_queued = false,
            "closePull" => {
                ensure(held.remote.state != RemotePullState::Merged, Code::Conflict)?;
                held.remote.state = RemotePullState::Closed;
                held.is_branch_deleted = true;
                return Ok(true.into());
            }
            operation => return Err(Error::msg(format!("the provider has no {operation}"))),
        }
        Ok(Value::Null)
    }

    fn held(&mut self, remote_id: &str) -> &mut HeldPull {
        let held = self.pulls.iter_mut().find(|held| held.remote.remote_id == remote_id);
        held.unwrap_or_else(|| panic!("the provider has no pull request {remote_id}"))
    }

    fn on_branch(&self, branch: &str) -> Option<&HeldPull> {
        self.pulls.iter().find(|held| held.remote.branch == branch)
    }

    fn probe(&self, asked: &SourceQuestion) -> Value {
        let repository = asked.connection.repository.to_lowercase();
        let capabilities = obj! {
            "read" => true, "publish" => true, "checks" => true, "review" => true, "merge" => true,
            "mergeStrategy" => "protected-head", "reasons" => arr![],
        };
        let probe = obj! {
            "repositoryId" => format!("{}:fixture:{repository}", asked.connection.provider.as_str()),
            "repository" => repository, "branchSha" => &self.target,
            "cloneUrl" => "https://example.test/repository.git", "capabilities" => capabilities,
            "enforcedChecks" => arr!["test"],
        };
        probe.into()
    }

    /// The files at the commit: those of the project's first commit when no recorded read or push tells them.
    fn snapshot(&self, sha: &str) -> RuntimeSnapshot {
        let known = self.snapshots.get(sha).or_else(|| self.snapshots.get(&base_sha()));
        RuntimeSnapshot { sha: sha.to_owned(), ..known.expect("the files of the first commit").clone() }
    }

    /// Whether the version contains the commit; None when a commit whose parents nobody knows leaves that open.
    fn contains(&self, version: String, commit: &str) -> Option<bool> {
        let (mut pending, mut seen, mut is_known) = (vec![version], Vec::new(), true);
        while let Some(current) = pending.pop() {
            if current == commit {
                return Some(true);
            }
            if seen.contains(&current) {
                continue;
            }
            match self.commits.get(&current).and_then(|commit| commit.parents.as_ref()) {
                Some(parents) => pending.extend(parents.iter().cloned()),
                None => is_known = false,
            }
            seen.push(current);
        }
        is_known.then_some(false)
    }

    /// The reviews of the pull request with its commits down to one of Milo's.
    fn review_state(&mut self, remote_id: &str, milo_heads: &[String]) -> Value {
        let mut commits = Vec::new();
        let mut next = Some(self.held(remote_id).remote.head_sha.clone());
        while let Some(sha) = next.take_if(|sha| !milo_heads.contains(sha) && *sha != base_sha()) {
            let unknown = Commit::default();
            let commit = self.commits.get(&sha).unwrap_or(&unknown);
            commits.push(obj! {
                "authorIdentity" => Value::or_null(commit.author_identity.as_ref()),
                "authorEmail" => Value::or_null(commit.author_email.as_ref()),
                "parents" => commit.parents.as_ref().map_or(Value::Undefined, json),
                "sha" => sha,
            });
            next = commit.parents.as_ref().and_then(|parents| parents.first().cloned());
        }
        let held = self.held(remote_id);
        let rule = held.rule.as_ref().map(|rule| {
            obj! { "required" => rule.required, "members" => json(&rule.members), "overridden" => false }
        });
        let state = obj! {
            "headSha" => &held.remote.head_sha, "reviews" => held.reviews.iter().cloned().collect::<Value>(),
            "commits" => commits.into_iter().collect::<Value>(), "requested" => json(&held.requested),
            "rule" => Value::or_null(rule), "complete" => true,
        };
        state.into()
    }
}

/// The commits the recorded call read of the pull requests, and Milo's own, which it published on the target that the
/// record of their pull request names.
fn commits(call: &Call, pulls: &[Object]) -> HashMap<String, Commit> {
    let first = Commit { parents: Some(Vec::new()), ..Commit::default() };
    let mut commits = HashMap::from([(base_sha(), first)]);
    let states = call.ports.iter().filter(|asked| asked.port == "source" && asked.operation == "reviewState");
    let states = states.filter_map(|asked| asked.answered()?.as_object());
    for commit in states.flat_map(|state| objects(state, "commits")) {
        commits.entry(commit.text("sha")).or_insert_with(|| Commit {
            author_identity: commit.string("authorIdentity").map(ToString::to_string),
            author_email: commit.string("authorEmail").map(ToString::to_string),
            parents: commit.array("parents").map(|_| texts(commit, "parents")),
        });
    }
    for pull in pulls {
        for head in [text_at(pull, "remote.headSha"), pull.text("publishedHeadSha")] {
            let parents = Some(vec![text_at(pull, "remote.baseSha")]);
            commits.entry(head).or_insert_with(|| Commit { parents, ..Commit::default() });
        }
    }
    commits
}

/// The snapshots that the recorded test read, and the one of the first commit, which every recorded project began with.
fn snapshots(case: &Case) -> HashMap<String, RuntimeSnapshot> {
    let is_first = |snapshot: &&Value| {
        snapshot.as_object().and_then(|snapshot| snapshot.string("sha")).is_some_and(|sha| *sha == *base_sha())
    };
    let first = recorded().cases.iter().find_map(|case| snapshots_of(case).find(is_first));
    let snapshots = snapshots_of(case).chain(first).map(|snapshot| read::<RuntimeSnapshot>(snapshot.clone()));
    snapshots.map(|snapshot| (snapshot.sha.clone(), snapshot)).collect()
}

fn snapshots_of(case: &Case) -> impl Iterator<Item = &Value> {
    case.asked("source", "snapshot").filter_map(PortCall::answered)
}

/// A person with access to the repository, whose identity comes from the name.
fn reviewer(name: &str) -> Value {
    let name = name.trim();
    let check = obj! {
        "identity" => format!("user:{}", name.to_lowercase()), "displayName" => name, "person" => true,
        "access" => true, "reasons" => arr![],
    };
    check.into()
}
