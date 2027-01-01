//! What the management API gives of a pull request's flaky required CI.

use apptest::{RECORDING, Setup, get};
use jsjson::{Object, Value, arr, obj};
use store::Kind;

use crate::document::DOCUMENT;
use crate::objects;

fn flaky(head: &str, at: i64) -> Object {
    obj! { "name" => "test", "headSha" => head, "first" => "failed", "rerun" => "passed", "at" => at }
}

/// The project's state and its list of pull requests give the check, the head and both results of each record, and the head
/// the pull request is on, which tells the current head's records from those of an earlier one.
#[tokio::test]
async fn a_pull_request_shows_its_flaky_checks_and_which_are_of_its_current_head() {
    let case = RECORDING.find("POST /api/projects/:projectId/pulls/:id/refresh", "connection authority", 200);
    let Some(installation) = RECORDING.start(case, Setup::default()).await else { return };
    let (project, id) = (case.segment(1), case.segment(3));
    let mut pull = installation.record(Kind::Pulls, id).await;
    let head = pull.member("remote").member("headSha").as_js().expect("the head").to_string();
    let recorded = arr![flaky("an-earlier-head", 1), flaky(&head, 2)];
    pull.set("ciFlaky", &recorded);
    installation.put(Kind::Pulls, pull).await;

    for (operation, path, list) in [
        ("getProjectState", format!("/projects/{project}/state"), "pulls"),
        ("listProjectRecords", format!("/projects/{project}/collections/pulls"), "items"),
    ] {
        let answer = installation.send(case.sign(get(&path))).await.expect(200, "");
        let documented = DOCUMENT.operations.values().find(|documented| documented.id == operation);
        let documented = documented.expect("the operation");
        assert!(DOCUMENT.check_answer(documented, 200, answer.body()).is_ok(), "{operation}");

        let answer = answer.given();
        let shown = objects(&answer, list).find(|pull| pull.text("id") == id).expect("the pull request");
        assert_eq!(shown.member("ciFlaky"), &recorded, "{operation}");
        let current = shown.member("remote").member("headSha");
        let of_current: Vec<Value> = objects(shown, "ciFlaky")
            .filter(|record| record.member("headSha") == current)
            .map(Value::from)
            .collect();
        assert_eq!(of_current, [Value::from(flaky(&head, 2))], "{operation}");
    }
}
