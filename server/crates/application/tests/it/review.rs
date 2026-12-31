//! The routes of the review automation where no recorded request went, among them those that leave long work to the
//! worker.

use apptest::{Call, Installation, NOW, RECORDING, Setup, delete, post, put};
use cstore::ControlAction;
use jsjson::{Object, Value, arr, obj};
use store::{Kind, PAGE_SIZE};

use crate::assert_queued;

/// An installation that leaves long work to the worker.
fn deferring() -> Setup {
    Setup { defers_long_work: true, ..Setup::default() }
}

#[tokio::test]
async fn the_review_mode_is_checked_before_the_actor() {
    let Some(installation) = Installation::new(Setup::default()).await else { return };
    let project_id = installation.create_project("Orders", "team/orders").await.text("id");
    let path = format!("/projects/{project_id}/review-mode");
    let mode = |revision: Value, mode: &str| obj! { "revision" => revision, "mode" => mode };
    let refused = [
        mode(1.into(), "auto").to_json(),
        mode(0.into(), "apply").to_json(),
        mode(1.5.into(), "apply").to_json(),
        mode(1.into(), "apply").with("extra", true).to_json(),
        obj! { "mode" => "apply" }.to_json(),
        "{".to_owned(),
        "[]".to_owned(),
    ];
    let before = installation.everything().await;
    for body in refused {
        for call in [post(&path), post(&path).anonymous()] {
            installation.send(call.text(&*body)).await.expect(400, "invalid_input");
        }
    }
    let displayed = |revision: Value| post(&path).json(mode(revision, "display"));
    installation.send(displayed(1.into()).anonymous()).await.expect(401, "unauthenticated");
    assert_eq!(installation.everything().await, before);

    installation.user("stranger").await;
    let revision = installation.record(Kind::Projects, &project_id).await.member("revision").clone();
    installation.send(displayed(revision).by("stranger")).await.expect(403, "forbidden");
}

#[tokio::test]
async fn a_validation_names_its_examples_and_the_revision_it_reviewed() {
    for setup in [Setup::default(), deferring()] {
        let Some(installation) = Installation::new(setup).await else { return };
        let project_id = installation.create_project("Orders", "team/orders").await.text("id");
        let validate =
            |input: Object| post(&format!("/projects/{project_id}/policies/policy/validate")).json(input);
        let examples = |ids: Value| obj! { "revision" => 1, "exampleIds" => ids };
        let before = installation.everything().await;
        for refused in [
            examples(arr![]),
            examples(arr![1]),
            examples("a".into()),
            obj! { "exampleIds" => arr!["a"] },
            examples(arr!["a"]).with("step", Value::Null),
        ] {
            installation.send(validate(refused).anonymous()).await.expect(400, "invalid_input");
        }
        let valid = || validate(examples(arr!["a"]));
        installation.send(valid().anonymous()).await.expect(401, "unauthenticated");
        installation.send(valid()).await.expect(404, "not_found");
        assert_eq!(installation.everything().await, before);
    }
}

#[tokio::test]
async fn a_classification_is_left_to_the_worker_once_for_whoever_may_ask_for_it() {
    let case = RECORDING.find("POST /api/projects/:projectId/pulls/:id/classify", "", 200);
    let Some(installation) = RECORDING.start(case, deferring()).await else { return };
    installation.user("stranger").await;
    let before = installation.everything().await;
    installation.send(post(case.path()).by("stranger")).await.expect(403, "forbidden");
    assert_eq!(installation.everything().await, before);

    let job = assert_queued(&installation, case.sign(post(case.path())), ControlAction::PullClassify).await;
    assert_eq!((job.text("targetId").as_str(), job.member("expectedRevision")), (case.segment(3), &Value::Null));

    // Asked again, it is the same job.
    let again = assert_queued(&installation, case.sign(post(case.path())), ControlAction::PullClassify).await;
    assert_eq!(again, job);
    assert_eq!(installation.list(Kind::ControlJobs).await.len(), 1);
}

#[tokio::test]
async fn a_merge_is_left_to_the_worker_for_an_administrator_only() {
    let case = RECORDING.find("POST /api/projects/:projectId/pulls/:id/merge", "", 409);
    let Some(installation) = RECORDING.start(case, deferring()).await else { return };
    installation.user("stranger").await;
    let before = installation.everything().await;
    installation.send(post(case.path()).by("stranger")).await.expect(403, "forbidden");
    installation.send(post(case.path()).anonymous()).await.expect(401, "unauthenticated");
    assert_eq!(installation.everything().await, before);
    assert_queued(&installation, case.sign(post(case.path())), ControlAction::PullMerge).await;
}

#[tokio::test]
async fn a_validation_is_left_to_the_worker_at_the_revision_that_was_reviewed() {
    let case = RECORDING.find("POST /api/projects/:projectId/policies/:id/validate", "", 409);
    let Some(installation) = RECORDING.start(case, deferring()).await else { return };
    let revision =
        installation.record(Kind::Policies, case.segment(3)).await.number("revision").expect("a revision");
    let examples = case.input().member("exampleIds").clone();
    let validate = |revision: f64| {
        let input = obj! { "revision" => revision, "exampleIds" => examples.clone() };
        case.sign(post(case.path())).json(input)
    };
    let before = installation.everything().await;
    installation.send(validate(revision + 1.0)).await.expect(409, "conflict");
    assert_eq!(installation.everything().await, before);

    let job = assert_queued(&installation, validate(revision), ControlAction::PolicyValidate).await;
    assert_eq!((job.number("expectedRevision"), job.member("exampleIds")), (Some(revision), &examples));
}

/// An administrator of one project names another's pull requests and rubrics in the paths of their own. The same calls
/// find them in the project that owns them, so it is the project's boundary that refuses.
#[tokio::test]
async fn a_path_of_one_project_never_reaches_the_objects_of_another() {
    let case = RECORDING.find("POST /api/projects/:projectId/policies/:id/validate", "", 409);
    let Some(installation) = RECORDING.start(case, Setup::default()).await else { return };
    let (owner, policy_id) = (case.segment(1), case.segment(3));
    let revision = installation.record(Kind::Policies, policy_id).await.member("revision").clone();
    let pulls = installation.list(Kind::Pulls).await;
    let pull = pulls.iter().find(|pull| pull.text("projectId") == owner).expect("a pull request").text("id");
    let other = installation.create_project("A", "team/a").await.text("id");
    installation.user("alice").await;
    let administrator = put(&format!("/projects/{other}/members/alice")).json(obj! { "role" => "admin" });
    installation.send(administrator).await.expect(200, "");

    let owned = async || {
        let state = installation.table.state().await;
        let audit: Vec<_> = state.audit.into_iter().filter(|entry| entry.project_id == owner).collect();
        let documents = storetest::in_project(&state.documents, owner).into_iter().cloned().collect::<Vec<_>>();
        (documents, audit)
    };
    let before = owned().await;
    let reviewed = || obj! { "revision" => revision.clone() };
    let not_found = |project: &str| {
        let objection = obj! { "kind" => "objection", "tier" => "medium", "explanation" => "cross" };
        [
            post(&format!("/projects/{project}/pulls/{pull}/counterexamples")).json(objection),
            post(&format!("/projects/{project}/policies/{policy_id}/archive")).json(reviewed()),
        ]
    };
    for call in not_found(&other) {
        installation.send(call.by("alice")).await.expect(404, "not_found");
    }
    let of_pull = |action: &str| format!("/projects/{other}/pulls/{pull}/{action}");
    let of_policy = |action: &str| post(&format!("/projects/{other}/policies/{policy_id}/{action}"));
    let examples = case.input().member("exampleIds").clone();
    let refused: [(&str, Call); 8] = [
        ("refresh", post(&of_pull("refresh"))),
        ("classify", post(&of_pull("classify"))),
        ("merge", post(&of_pull("merge"))),
        ("raise", post(&of_pull("tier-floor")).json(obj! { "tier" => "high", "reason" => "cross" })),
        ("withdraw", delete(&of_pull("tier-floor"))),
        ("validate", of_policy("validate").json(reviewed().with("exampleIds", examples))),
        ("activate", of_policy("activate").json(reviewed())),
        ("pause", of_policy("pause").json(reviewed())),
    ];
    for (name, call) in refused {
        let reply = installation.send(call.by("alice")).await;
        assert!((400..500).contains(&reply.status), "{name}: {} {}", reply.status, reply.body());
    }
    assert_eq!(owned().await, before);

    for call in not_found(owner) {
        let reply = installation.send(call).await;
        assert!(reply.status != 404 && reply.status < 500, "{} {}", reply.status, reply.body());
    }
}

/// The choice keeps who made it and when, as the project's audit does.
#[tokio::test]
async fn solo_operation_is_off_until_an_administrator_chooses_it() {
    let Some(installation) = Installation::new(Setup::default()).await else { return };
    let project_id = installation.create_project("Orders", "team/orders").await.text("id");
    let project = async || installation.record(Kind::Projects, &project_id).await;
    assert_eq!(project().await.member("soloOperation"), &Value::Undefined);

    for role in ["contributor", "viewer"] {
        installation.user(role).await;
        let member = put(&format!("/projects/{project_id}/members/{role}")).json(obj! { "role" => role });
        installation.send(member).await.expect(200, "");
    }
    installation.user("stranger").await;
    let path = format!("/projects/{project_id}/solo-operation");
    let choose = |is_enabled: bool, revision: f64| {
        post(&path).json(obj! { "enabled" => is_enabled, "revision" => revision })
    };
    let revision = project().await.number("revision").expect("a revision");
    let before = installation.everything().await;
    for refused in [
        obj! { "enabled" => "yes", "revision" => revision }.to_json(),
        obj! { "enabled" => true }.to_json(),
        obj! { "enabled" => true, "revision" => 0 }.to_json(),
        obj! { "enabled" => true, "revision" => revision, "extra" => 1 }.to_json(),
        "{".to_owned(),
    ] {
        installation.send(post(&path).text(refused).anonymous()).await.expect(400, "invalid_input");
    }
    installation.send(choose(true, revision).anonymous()).await.expect(401, "unauthenticated");
    for user in ["contributor", "viewer", "stranger"] {
        installation.send(choose(true, revision).by(user)).await.expect(403, "forbidden");
    }
    installation.send(choose(true, revision + 1.0)).await.expect(409, "conflict");
    assert_eq!(installation.everything().await, before);

    let chosen_at = NOW + 60_000;
    installation.time.set(chosen_at);
    let choice = |is_enabled: bool| {
        Value::from(obj! { "enabled" => is_enabled, "changedBy" => "admin", "changedAt" => chosen_at })
    };
    let answer = installation.send(choose(true, revision)).await.given();
    assert_eq!(answer.member("soloOperation"), &choice(true));
    assert_eq!(project().await.member("soloOperation"), &choice(true));
    let history = installation.store.history(&installation.ctx, &project_id, 0, PAGE_SIZE).await.unwrap();
    let is_choice = |entry: &store::AuditEntry| {
        (&*entry.action, &*entry.actor_id, entry.at) == ("project.solo_operation", "admin", chosen_at)
    };
    assert!(history.iter().any(is_choice), "{history:?}");

    let revision = project().await.number("revision").expect("a revision");
    installation.send(choose(true, revision).by("contributor")).await.expect(403, "forbidden");
    installation.send(choose(false, revision)).await.expect(200, "");
    assert_eq!(project().await.member("soloOperation"), &choice(false));
}
