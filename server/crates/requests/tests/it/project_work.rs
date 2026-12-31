//! Which dependencies of a request still hold it back.

use cstore::{Pull, PullMergeState, RemotePullState, Run, RunKind, RunStatus, WorkRequest, WorkRequestState};
use jsjson::{Object, obj};

use requests::ProjectWork;

use crate::support::record;

fn request(id: &str, state: WorkRequestState, more: Object) -> WorkRequest {
    let mut fields = obj! { "id" => id, "state" => state.as_str(), "source" => obj! { "provider" => "direct" } };
    fields.extend(more);
    record(fields)
}

fn subtask(id: &str, state: WorkRequestState, depends_on: &[String]) -> WorkRequest {
    request(id, state, obj! { "origin" => "subtask", "parentId" => "parent", "dependsOn" => depends_on })
}

fn unfinished<'a>(work: &ProjectWork<'a>, request: &WorkRequest) -> Vec<&'a str> {
    work.unfinished_dependencies(request).into_iter().map(|dependency| dependency.id.as_str()).collect()
}

/// A cancelled subtask has ended for its parent, but nothing is built on it.
#[test]
fn a_cancelled_dependency_stays_unfinished() {
    let schema = subtask("schema", WorkRequestState::Cancelled, &[]);
    let api = subtask("api", WorkRequestState::Received, &["schema".to_owned()]);
    let requests = [&schema, &api];
    let work = ProjectWork::new(requests, [], []);
    assert_eq!(unfinished(&work, &api), ["schema"]);
    assert!(work.is_finished(&schema));

    let run: Run = record(obj! {
        "id" => "run",
        "requestId" => "schema",
        "kind" => RunKind::Change.as_str(),
        "status" => RunStatus::Completed.as_str(),
    });
    let pull: Pull = record(obj! {
        "runId" => "run",
        "mergeState" => PullMergeState::Merged.as_str(),
        "remote" => obj! { "state" => RemotePullState::Merged.as_str() },
    });
    let merged = ProjectWork::new(requests, [&run], [&pull]);
    assert_eq!(unfinished(&merged, &api), [""; 0], "the dependency merged");

    let answered = request("schema-2", WorkRequestState::NoChange, obj! { "predecessorId" => "schema" });
    let work = ProjectWork::new([&schema, &api, &answered], [], []);
    assert_eq!(unfinished(&work, &api), [""; 0], "its latest revision ended without a change");
}

/// An edit that is not applied yet carries no work, so it is no revision a dependent could build on or wait for.
#[test]
fn an_edit_not_applied_yet_does_not_take_a_dependency_over() {
    let schema = subtask("schema", WorkRequestState::NoChange, &[]);
    let api = subtask("api", WorkRequestState::Received, &["schema".to_owned()]);
    let edit = |unapplied: bool| {
        let more = obj! { "predecessorId" => "schema", "unapplied" => unapplied };
        request("schema-2", WorkRequestState::Received, more)
    };
    let (waiting, applied) = (edit(true), edit(false));
    assert_eq!(unfinished(&ProjectWork::new([&schema, &waiting, &api], [], []), &api), [""; 0]);
    assert_eq!(unfinished(&ProjectWork::new([&schema, &applied, &api], [], []), &api), ["schema-2"]);
}
