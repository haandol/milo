//! An administrator's own revisions of a profile.

use cstore::Project;
use domain::Code;
use jsjson::{Value, obj, parse};
use profile_candidate::{CandidateIssue, UI_TEST_WITHOUT_PREVIEW, parse_candidate};
use records::required;
use replaytest::{KINDS, World, failure};

use crate::services::{CALLS, projects_of, succeeded, with_decision_basis};

/// A revision is judged by the same rule as a repository definition: a UI test without the preview that starts its app is
/// invalid and stores nothing, and with the preview the revision is stored, the active profile staying as it is.
#[tokio::test]
async fn a_revision_refuses_a_ui_test_without_the_preview() {
    let case = succeeded("revise");
    let Some(world) = World::start(&CALLS, case, with_decision_basis).await else { return };
    let ui_test = parse(
        r#"{"accounts":{"member":{"username":"member@example.test","password":"local-only-pass"}},
            "login":{"route":"/login","username":{"by":"name","name":"Email"},
                     "password":{"by":"name","name":"Password"},
                     "submit":{"by":"role","role":"button","name":"Sign in"}}}"#,
    )
    .unwrap();
    let preview = parse(r#"{"command":["node","app.mjs"],"port":4100,"routes":["/login"]}"#).unwrap();
    // Without a parent there are no settings to carry over: the revision's own are the candidate's.
    let recorded = case.args.object("input").unwrap().clone().with("parentId", Value::Null);
    let without_preview = recorded.clone().with("factory", obj! { "uiTest" => &ui_test });
    let with_preview = recorded.with("factory", obj! { "preview" => preview, "uiTest" => ui_test });

    let issue = CandidateIssue { path: "factory.uiTest".into(), message: UI_TEST_WITHOUT_PREVIEW.into() };
    assert_eq!(parse_candidate(&(&without_preview).into()).unwrap_err(), [issue]);

    let (projects, ctx) = (projects_of(&world), &world.ctx);
    let (actor_id, project_id) = (&case.actor_id(), &case.args.text("projectId"));
    let expected = case.args.number("expected").unwrap();
    let before = world.records(&KINDS).await;
    let refused = projects.revise(ctx, actor_id, project_id, &without_preview, expected).await;
    assert_eq!(failure(&refused.unwrap_err()), Code::InvalidInput.to_string());
    assert_eq!(world.records(&KINDS).await, before);

    let stored = projects.revise(ctx, actor_id, project_id, &with_preview, expected).await.unwrap().value;
    assert!(stored.factory.and_then(|factory| factory.ui_test).and_then(|test| test.login).is_some());
    let project = required::<Project>(ctx, &*world.store, project_id).await.unwrap().value;
    assert_ne!(project.profile_id, stored.id);
}
