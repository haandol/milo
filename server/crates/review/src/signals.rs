//! What people and providers said about finished work: direct feedback on it, and how its pull requests ended and were
//! commented on.

use std::collections::HashSet;

use cstore::{FeedbackTargetType, ReviewKind, Run};
use jsjson::{JsStr, Object, Value, arr, obj};
use platform::hash;
use records::Entry;

use crate::values::{by_creation, is_text, items};

/// The observations about runs that a review reads besides the runs themselves. A pull request counts once it is closed or
/// a person commented on it; a refresh of an open one is no observation.
pub(crate) struct ReviewSignals {
    pub feedback: Vec<Object>,
    pub pulls: Vec<Object>,
}

/// What the signals say about one review target.
#[derive(Default)]
pub(crate) struct TargetSignals<'a> {
    pub feedback: Vec<&'a Object>,
    pub outcomes: Vec<Object>,
    pub comments: Vec<Object>,
    /// What the signals are compared by; None when there is no signal.
    pub digest: Option<String>,
    /// The pull requests of the target's runs.
    pub pulls: Vec<&'a Object>,
}

impl ReviewSignals {
    pub(crate) fn of_target(&self, kind: ReviewKind, runs: &[&Entry<Run>]) -> TargetSignals<'_> {
        let run_ids: HashSet<&JsStr> = runs.iter().filter_map(|run| run.object().string("id")).collect();
        let is_of_target = |pull: &&Object| pull.string("runId").is_some_and(|id| run_ids.contains(id));
        let mut pulls: Vec<&Object> = self.pulls.iter().filter(is_of_target).collect();
        pulls.sort_by(|a, b| by_creation(a, b));

        let pull_ids: HashSet<&JsStr> = pulls.iter().filter_map(|pull| pull.string("id")).collect();
        let request_ids: HashSet<&JsStr> =
            runs.iter().filter_map(|run| run.object().string("requestId")).filter(|id| !id.is_empty()).collect();
        let is_about_target = |item: &&Object| {
            let is_in = |ids: &HashSet<&JsStr>| item.string("targetId").is_some_and(|id| ids.contains(id));
            match FeedbackTargetType::parse(&item.text("targetType")) {
                Some(FeedbackTargetType::Run) => is_in(&run_ids),
                Some(FeedbackTargetType::Pull) => is_in(&pull_ids),
                Some(FeedbackTargetType::Request) => kind == ReviewKind::Workflow && is_in(&request_ids),
                _ => false,
            }
        };
        let mut feedback: Vec<&Object> = self.feedback.iter().filter(is_about_target).collect();
        feedback.sort_by(|a, b| by_creation(a, b));

        let outcomes: Vec<Object> = pulls.iter().filter_map(|pull| outcome(pull)).collect();
        let comments: Vec<Object> = pulls.iter().flat_map(|pull| comments_on(pull)).collect();
        let digest = signal_digest(&feedback, &outcomes, &comments);
        TargetSignals { feedback, outcomes, comments, digest, pulls }
    }
}

/// How a pull request ended; None while it is open.
fn outcome(pull: &Object) -> Option<Object> {
    let remote = pull.member("remote");
    let ended = !is_text(remote.member("state"), "open");
    ended.then(|| {
        obj! {
            "pullId" => pull.member("id"),
            "runId" => pull.member("runId"),
            "state" => remote.member("state"),
            "mergeState" => pull.member("mergeState"),
            "headSha" => remote.member("headSha"),
            "url" => remote.member("url"),
        }
    })
}

fn comments_on(pull: &Object) -> impl Iterator<Item = Object> {
    let comments = items(pull.member("remote").member("comments"));
    comments.iter().filter_map(Value::as_object).map(|comment| {
        let named = comment.clone().with("pullId", pull.member("id"));
        named.with("runId", pull.member("runId"))
    })
}

fn signal_digest(feedback: &[&Object], outcomes: &[Object], comments: &[Object]) -> Option<String> {
    if feedback.is_empty() && outcomes.is_empty() && comments.is_empty() {
        return None;
    }
    let feedback: Value = feedback.iter().map(|item| arr![item.member("id"), item.member("revision")]).collect();
    let mut digested = obj! { "feedback" => feedback, "outcomes" => outcomes };
    if !comments.is_empty() {
        let comment = |item: &Object| arr![item.member("pullId"), item.member("id"), hash(item.member("body"))];
        digested.set("comments", comments.iter().map(comment).collect::<Value>());
    }
    Some(hash(digested))
}
