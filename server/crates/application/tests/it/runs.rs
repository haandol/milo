//! The routes of requests, runs, their results and the views of the work where no recorded request went.

use apptest::{Installation, RECORDING, Setup, get, post, put};
use cstore::ControlAction;
use jsjson::{Object, Value, obj};
use store::{Kind, PAGE_SIZE};

use crate::assert_queued;

/// An installation with the project of an operator, and the path of the project.
async fn installation(setup: Setup) -> Option<(Installation, String)> {
    let installation = Installation::new(setup).await?;
    let project_id = installation.create_project("Orders", "team/orders").await.text("id");
    Some((installation, format!("/projects/{project_id}")))
}

/// Everyone else is refused before the intent is recorded, and the job itself is the worker's to run.
#[tokio::test]
async fn a_designated_domain_expert_leaves_an_adoption_to_the_worker() {
    let case = RECORDING.find(
        "POST /api/projects/:projectId/ontologies/:id/adopt",
        "lets a designated domain expert adopt through the deferred adoption job",
        200,
    );
    let setup = Setup { defers_long_work: true, ..Setup::default() };
    let Some(installation) = RECORDING.start(case, setup).await else { return };
    let (project_id, ontology_id) = (case.segment(1), case.segment(3));
    let ontology = installation.record(Kind::Ontologies, ontology_id).await;
    let revision = ontology.number("revision").expect("a revision");
    let adopt = |input: Object| case.sign(post(case.path())).json(input);
    let at = |revision: f64| obj! { "revision" => revision };

    let before = installation.everything().await;
    // A reader of the project does not own its meaning.
    installation.send(adopt(at(revision)).by("business-reader")).await.expect(403, "forbidden");
    installation.send(adopt(at(revision + 1.0))).await.expect(409, "conflict");
    installation.send(adopt(at(revision).with("extra", true))).await.expect(400, "invalid_input");
    assert_eq!(installation.everything().await, before);

    let job = assert_queued(&installation, adopt(at(revision)), ControlAction::OntologyAdopt).await;
    assert_eq!((job.text("projectId").as_str(), job.text("targetId").as_str()), (project_id, ontology_id));
    assert_eq!(job.number("expectedRevision"), Some(revision));
    // Asked again, it is the same job, and the request that queued nothing leaves no audit entry.
    let again = assert_queued(&installation, adopt(at(revision)), ControlAction::OntologyAdopt).await;
    assert_eq!(again, job);
    assert_eq!(installation.list(Kind::ControlJobs).await, [job]);
    let history = installation.store.history(&installation.ctx, project_id, 0, PAGE_SIZE).await.unwrap();
    let is_queued =
        |entry: &&store::AuditEntry| (&*entry.action, &*entry.target_id) == ("control_job.queued", ontology_id);
    assert_eq!(history.iter().filter(is_queued).count(), 1);
    assert_eq!(installation.record(Kind::Ontologies, ontology_id).await, ontology);
}

#[tokio::test]
async fn a_publication_is_left_to_the_worker_for_a_run_of_the_project_only() {
    let setup = Setup { defers_long_work: true, ..Setup::default() };
    let Some((installation, project)) = installation(setup).await else { return };
    let other = format!("/projects/{}", installation.create_project("Refunds", "team/refunds").await.text("id"));
    let run = installation.send(post(&format!("{other}/runs")).json(obj! { "kind" => "baseline" })).await.given();
    let run_id = run.text("id");
    let before = installation.everything().await;
    for run in ["missing", &run_id] {
        installation.send(post(&format!("{project}/runs/{run}/publish"))).await.expect(404, "not_found");
    }
    assert_eq!(installation.everything().await, before);
    let publish = post(&format!("{other}/runs/{run_id}/publish"));
    assert_queued(&installation, publish, ControlAction::RunPublish).await;
}

#[tokio::test]
async fn a_new_run_is_checked_before_the_actor() {
    let Some((installation, project)) = installation(Setup::default()).await else { return };
    let start = |input: Object| post(&format!("{project}/runs")).json(input);
    let baseline = || obj! { "kind" => "baseline" };
    for refused in [obj! { "kind" => "deploy" }, baseline().with("requestId", Value::Null).with("extra", 1)] {
        installation.send(start(refused).with_token("nobody")).await.expect(400, "invalid_input");
    }
    installation.send(start(baseline()).with_token("nobody")).await.expect(401, "unauthenticated");
    // A run of no request says so, though the input left it out.
    let run = installation.send(start(baseline())).await.given();
    assert_eq!(run.member("requestId"), &Value::Null);
}

/// A character outside the Basic Multilingual Plane is one, and surrounding space of a reason is none.
#[tokio::test]
async fn a_reason_and_a_feedback_are_as_long_as_their_characters_are_many() {
    let Some((installation, project)) = installation(Setup::default()).await else { return };
    let emoji = |count: usize| "😀".repeat(count);
    let reason = |reason: String| obj! { "revision" => 1, "reason" => reason };
    let checked = || reason("checked".to_owned());
    let expect = async |path: &str, input: Object, status: u16| {
        let code = if status == 404 { "not_found" } else { "invalid_input" };
        installation.send(post(&format!("{project}{path}")).json(input)).await.expect(status, code);
    };
    let (run, operation) = ("/runs/missing/settle", "/operations/missing/settle");
    for path in [run, operation] {
        expect(path, reason(emoji(2000)), 404).await;
        expect(path, reason(format!(" {} ", emoji(2000))), 404).await;
        expect(path, reason(emoji(2001)), 400).await;
        expect(path, reason(" \t ".to_owned()), 400).await;
        for revision in [0.0, 1.5, 9_007_199_254_740_992.0] {
            expect(path, checked().with("revision", revision), 400).await;
        }
    }
    expect(operation, checked().with("outcome", "rewritten"), 404).await;
    expect(operation, checked().with("outcome", "ended_with_batch"), 400).await;
    expect(run, checked().with("outcome", "not_applied"), 400).await;

    let feedback = |body: String| obj! { "targetType" => "run", "targetId" => "missing", "body" => body };
    expect("/feedback", feedback(emoji(100_000)), 404).await;
    expect("/feedback", feedback(emoji(100_001)), 400).await;
    expect("/feedback", feedback(String::new()), 400).await;
    expect("/feedback", feedback("x".to_owned()).with("targetType", "ticket"), 400).await;
    installation.send(post(&format!("{project}/feedback")).text("{")).await.expect(400, "invalid_input");
}

#[tokio::test]
async fn a_request_sent_again_under_its_key_is_the_one_already_recorded() {
    let Some((installation, project)) = installation(Setup::default()).await else { return };
    let plain = || obj! { "title" => "Refunds", "body" => "Allow late refunds." };
    let request =
        |input: Object, key: &str| post(&format!("{project}/requests")).json(input).header("idempotency-key", key);
    let first = installation.send(request(plain(), "retry-plain")).await.given();
    assert!(first.object("source").is_some(), "{first:?}");
    let recorded = installation.list(Kind::Requests).await;
    assert_eq!(installation.send(request(plain(), "retry-plain")).await.given(), first);
    let other = request(plain().with("title", "Other refunds"), "retry-plain");
    installation.send(other).await.expect(409, "conflict");
    assert_eq!(installation.list(Kind::Requests).await, recorded);

    // A key is as long as its UTF-16 code units are many, and these characters are two each.
    installation.send(request(plain(), &"😀".repeat(101))).await.expect(400, "invalid_input");
    installation.send(request(plain(), &"k".repeat(200))).await.expect(200, "");
}

#[tokio::test]
async fn a_viewer_reads_the_views_of_the_work_and_changes_nothing() {
    let Some((installation, project)) = installation(Setup::default()).await else { return };
    installation.user("viewer").await;
    let member = put(&format!("{project}/members/viewer")).json(obj! { "role" => "viewer" });
    installation.send(member).await.expect(200, "");
    installation.user("stranger").await;
    let before = installation.everything().await;
    for view in ["dashboard", "dashboard/state", "patterns", "pattern-periods"] {
        installation.send(get(&format!("{project}/{view}")).by("viewer")).await.expect(200, "");
    }
    for (path, input) in [
        ("runs", obj! { "kind" => "baseline" }),
        ("requests", obj! { "title" => "x", "body" => "y" }),
        ("feedback", obj! { "targetType" => "run", "targetId" => "x", "body" => "y" }),
    ] {
        let call = post(&format!("{project}/{path}")).json(input);
        installation.send(call.by("viewer")).await.expect(403, "forbidden");
    }
    assert_eq!(installation.everything().await, before);

    // Someone who is no member reads none of it.
    for view in ["dashboard", "runs/x/screens"] {
        installation.send(get(&format!("{project}/{view}")).by("stranger")).await.expect(403, "forbidden");
    }
}

/// A batch of improvements belongs to no request.
#[tokio::test]
async fn a_run_of_no_request_is_not_published_as_the_change_of_one() {
    let case = RECORDING.find("POST /api/projects/:projectId/runs/:id/publish", "", 200);
    let Some(installation) = RECORDING.start(case, Setup::default()).await else { return };
    let run = installation.record(Kind::Runs, case.segment(3)).await;
    installation.put(Kind::Runs, run.with("requestId", Value::Null)).await;
    let before = installation.everything().await;
    installation.send(post(case.path())).await.expect(404, "not_found");
    assert_eq!(installation.everything().await, before);
}

#[tokio::test]
async fn a_review_of_patterns_starts_without_a_body() {
    let Some((installation, project)) = installation(Setup::default()).await else { return };
    let path = format!("{project}/patterns");
    installation.send(post(&path).json(obj! { "since" => 1 })).await.expect(400, "invalid_input");
    let started = installation.send(post(&path)).await.given();
    assert_eq!(format!("/projects/{}", started.text("projectId")), project);
}
