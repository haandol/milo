use std::sync::Arc;

use apptest::{Installation, Setup, get, post};
use jsjson::{Object, obj};
use platform::Dependencies;
use services::{Services, new_context};

use crate::document::DOCUMENT;
use crate::objects;

/// The project's requests as its state and their list give them.
async fn given(installation: &Installation, project_id: &str) -> [Vec<Object>; 2] {
    let reads = [
        ("getProjectState", format!("/projects/{project_id}/state"), "requests"),
        ("listProjectRecords", format!("/projects/{project_id}/collections/requests"), "items"),
    ];
    let mut given = [const { Vec::new() }; 2];
    for ((operation, path, list), given) in reads.into_iter().zip(&mut given) {
        let answer = installation.send(get(&path)).await.expect(200, "");
        let documented = DOCUMENT.operations.values().find(|documented| documented.id == operation);
        let checked = DOCUMENT.check_answer(documented.expect("the operation"), 200, answer.body());
        assert!(checked.is_ok(), "{operation}: {checked:?}");
        *given = objects(&answer.given(), list).cloned().collect();
    }
    given
}

#[tokio::test]
async fn the_requests_of_a_project_show_which_is_a_canary_and_its_verdict() {
    let Some(installation) = Installation::new(Setup::default()).await else { return };
    let project_id = installation.create_project("Orders", "team/orders").await.text("id");
    let typed = obj! { "title" => "Fix guide", "body" => "Fix the spelling." };
    installation.send(post(&format!("/projects/{project_id}/requests")).json(typed)).await.given();
    let time = installation.time.clone();
    let context = new_context(Dependencies {
        canary_project: Some(project_id.clone()),
        clock: Arc::new(move || time.now()),
        ..Dependencies::new(installation.store.clone())
    });
    let services = Services::new(context.expect("the context of an installation with a canary"));

    services.canary.due(&installation.ctx).await.expect("the day's canary");
    for outcome in ["running", "failed"] {
        for requests in given(&installation, &project_id).await {
            let mut shown: Vec<(String, Option<String>)> = requests
                .iter()
                .map(|request| {
                    (request.text("title"), request.object("canary").map(|canary| canary.text("outcome")))
                })
                .collect();
            shown.sort_unstable();
            let canary = ("팩토리 카나리 · 2027-01-15".to_owned(), Some(outcome.to_owned()));
            assert_eq!(shown, [("Fix guide".to_owned(), None), canary]);
        }
        // Without a pull request it fails six hours after it was made.
        installation.time.set(installation.time.now() + 6 * 60 * 60 * 1000);
        services.canary.due(&installation.ctx).await.expect("the pass at its deadline");
    }
}
