//! The records of requests Milo creates.

use cstore::{RequestSourceProvider, WorkRequest, WorkRequestState};
use jsjson::{Object, Value, obj};
use platform::{Context, hash};

/// The source of a request no tracker holds.
pub(crate) fn direct_source(object_id: impl Into<Value>, revision: impl Into<Value>) -> Object {
    obj! {
        "provider" => RequestSourceProvider::Direct.as_str(),
        "objectId" => object_id,
        "revision" => revision,
        "url" => Value::Null,
    }
}

/// The record of a subtask or a discovered request as far as its parent fixes it: received, with the parent's initiator
/// and assignee, and no predecessor, analysis or decision.
pub(crate) fn child_record(context: &Context, parent: &WorkRequest, id: &str) -> Object {
    context
        .entity(&parent.project_id, id)
        .object()
        .with("initiatorId", &parent.initiator_id)
        .with("assigneeId", Value::or_null(parent.assignee_id.as_deref()))
        .with("predecessorId", Value::Null)
        .with("analysis", Value::Null)
        .with("decisionIds", Value::Array(Vec::new()))
        .with("state", WorkRequestState::Received.as_str())
        .with("parentId", &parent.id)
}

/// The id of the child the identity names, so creating it twice finds the same record.
pub(crate) fn child_id(identity: Object) -> String {
    let mut id = hash(identity);
    id.truncate(36);
    id
}
