//! The routes of every feature, over the composed application.

testmods::dir!("tests/it");

use apptest::{Call, Installation};
use cstore::ControlAction;
use jsjson::{Object, Value, obj};
use store::Kind;

/// The objects of the list that `object` holds under this name.
fn objects<'a>(object: &'a Object, name: &str) -> impl Iterator<Item = &'a Object> {
    object.array(name).expect("a list").iter().filter_map(Value::as_object)
}

/// Fails the test unless the call leaves its work to the worker as a job of this action; the job as it was recorded.
async fn assert_queued(installation: &Installation, call: Call, action: ControlAction) -> Object {
    let answer = installation.send(call).await.given();
    let job_id = answer.text("jobId");
    assert_eq!(answer, obj! { "deferred" => true, "jobId" => &job_id });
    let job = installation.record(Kind::ControlJobs, &job_id).await;
    assert_eq!((job.text("action").as_str(), job.text("state").as_str()), (action.as_str(), "queued"));
    job
}
