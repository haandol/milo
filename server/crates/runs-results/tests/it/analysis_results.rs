//! What an accepted analysis leaves on its request, its ticket's review and the project.

use cstore::{WorkRequest, WorkRequestOrigin, WorkRequestState};
use jsjson::{Object, Value, arr, obj};
use replaytest::Case;
use store::Kind;
use storetest::{Document, State};
use workscope::ticket::IMPORTANCE_UNKNOWN;

use crate::recording::{RECORDING, accepted, with_argument};
use crate::scene::Scene;

/// The call with the analysis the worker returned changed.
pub fn with_analysis(case: &Case, change: impl Fn(&mut Object)) -> Case {
    let set = |candidate: &mut Object| change(candidate.object_mut("analysis").expect("an analysis"));
    let case = with_argument(case, "candidate", set);
    with_argument(&case, "result", |result| set(result.object_mut("candidate").expect("the result's candidate")))
}

/// The first recorded analysis that classified its request so, of the tests whose name ends with this.
fn classified(kind: &str, test: &str) -> &'static Case {
    accepted("accept", |case| {
        let analysis = case.args.member("candidate").member("analysis");
        case.test.ends_with(test) && analysis.as_object().is_some_and(|analysis| analysis.text("kind") == kind)
    })
}

/// A list of the analysis's scope.
fn in_scope<'a>(analysis: &'a mut Object, list: &str) -> &'a mut Vec<Value> {
    let scope = analysis.object_mut("workScope").expect("the scope");
    scope.get_mut(list).and_then(Value::as_array_mut).expect("the scope's list")
}

/// The request the call's run analysed.
async fn analysed(scene: &Scene, case: &Case) -> WorkRequest {
    let id = scene.run(case).await.text("requestId");
    let requests: Vec<WorkRequest> = scene.listed().await;
    requests.into_iter().find(|request| request.id == id).expect("the run's request")
}

/// A scenario that no check can judge before the merge keeps nothing from going on, and what the ticket did not state is
/// told apart from what it did, on the request and on the ticket's review.
#[tokio::test(flavor = "multi_thread")]
async fn a_ticket_passes_with_a_supplemented_scenario_that_cannot_run_before_the_merge() {
    let reason = "Only the carrier's own service answers it.";
    let test = "passes a bug fix to code work, a contract change to decision confirmation and no change to its end";
    let case = with_analysis(classified("contract_change", test), |analysis| {
        let scenarios = in_scope(analysis, "scenarios");
        let supplemented = scenarios[0].as_object().expect("a scenario").clone();
        let verification = obj! {
            "source" => "supplemented", "kind" => "not_checkable", "detail" => reason, "evidence" => arr![],
        };
        let supplemented = supplemented.with("id", "carrier-refusal").with("source", "supplemented");
        scenarios.push(supplemented.with("verification", verification).into());
    });
    let Some(scene) = Scene::start(&case).await else { return };
    scene.make(&case).await.unwrap();

    let request = analysed(&scene, &case).await;
    assert_eq!(request.state, WorkRequestState::NeedsDecision);
    let records = scene.records().await;
    let reviews = records.objects(Kind::TicketReviews);
    let review = reviews.iter().find(|review| review.text("runId") == case.args.text("id")).expect("its review");
    assert_eq!(review.text("status"), "passed");
    let request = records.object(Kind::Requests, &request.id);
    for scenarios in
        [request.member("analysis").member("workScope").member("scenarios"), review.member("scenarios")]
    {
        let scenarios = scenarios.as_array().expect("the scenarios").iter().filter_map(Value::as_object);
        let marks = scenarios.map(|scenario| {
            let method = scenario.object("verification").expect("the scenario's check method");
            [scenario.text("source"), method.text("source"), method.text("kind"), method.text("detail")]
        });
        let expected = [
            ["request", "supplemented", "registered_check", "test"],
            ["supplemented", "supplemented", "not_checkable", reason],
        ];
        assert_eq!(marks.collect::<Vec<_>>(), expected);
    }
}

/// The recorded analysis is a repair that code work may start on. Each edit leaves something open, and a question names it.
#[tokio::test(flavor = "multi_thread")]
async fn what_an_analysis_cannot_settle_is_asked_instead_of_made_ready() {
    const REPOSITORY: &str = "example/warehouse";
    let edits: [(&str, &str, fn(&mut Object)); 3] = [
        ("another repository", REPOSITORY, |analysis| {
            analysis.set("otherRepositories", arr![REPOSITORY]);
        }),
        ("a rule stated in two ways", "authorized-lookup", |analysis| {
            in_scope(analysis, "rules")[0].as_object_mut().expect("a rule").set("sourceVerdict", "conflicting");
        }),
        ("importance without evidence", IMPORTANCE_UNKNOWN, |analysis| {
            analysis.set("importance", "unknown");
        }),
    ];
    let recorded = classified("bug", "records discovered work as new requests");
    for (name, asked, edit) in edits {
        let case = with_analysis(recorded, edit);
        let Some(scene) = Scene::start(&case).await else { return };
        scene.make(&case).await.unwrap();
        let request = analysed(&scene, &case).await;
        assert_eq!(request.state, WorkRequestState::NeedsClarification, "{name}");
        let questions = request.analysis.expect("the analysis").uncertainties;
        assert!(questions.iter().any(|question| question.contains(asked)), "{name}: {questions:?}");
    }
}

/// The analysis of another request discovers work with the title of the project's request "Fix guide", written in another
/// case and spacing.
#[tokio::test(flavor = "multi_thread")]
async fn work_like_that_of_a_finished_request_is_discovered_anew() {
    let test =
        "skips work another request discovers while the project has it open, recording the request it repeats";
    let recorded = RECORDING.cases.iter().rev().find(|case| case.call == "accept" && case.test.ends_with(test));
    let case = with_analysis(recorded.expect("the recorded analysis"), |analysis| {
        analysis
            .set("discoveries", arr![obj! { "title" => "FIX  guide", "summary" => "The guide is wrong again." }]);
    });
    let earlier = RECORDING.records(case.before).objects(Kind::Requests);
    let same = earlier.iter().find(|request| request.text("title") == "Fix guide").expect("the earlier request");
    let id = same.text("id");
    for (state, is_merged, is_finished) in [
        ("ready", false, false),
        ("needs_decision", false, false),
        ("ready", true, true),
        ("no_change", false, true),
        ("done", false, true),
        ("cancelled", false, true),
    ] {
        let set_state = |kind, record: &mut Object| {
            if kind == Kind::Requests && record.text("id") == id {
                record.set("state", state);
            }
        };
        let Some(scene) = Scene::edited(&case, set_state).await else { return };
        if is_merged {
            merge_work_of(&scene, &id).await;
        }
        scene.make(&case).await.unwrap();

        let parent = scene.run(&case).await.text("requestId");
        let requests: Vec<WorkRequest> = scene.listed().await;
        let is_discovered = requests.iter().any(|request| {
            request.parent_id.as_deref() == Some(&*parent)
                && request.origin.get() == Some(&WorkRequestOrigin::Discovery)
                && request.state == WorkRequestState::Received
        });
        let audit = scene.world.table.state().await.audit.into_iter();
        let repeated = audit.filter(|entry| entry.action == "request.discovery_duplicate");
        let repeated: Vec<String> = repeated.map(|entry| entry.target_id).collect();
        let name = format!("{state}, merged: {is_merged}");
        assert_eq!(is_discovered, is_finished, "{name}");
        assert_eq!(repeated, if is_finished { vec![] } else { vec![id.clone()] }, "{name}");
    }
}

/// Adds the merged pull request of a run of the request.
async fn merge_work_of(scene: &Scene, request_id: &str) {
    let mut pulls = RECORDING.cases.iter().flat_map(|case| RECORDING.records(case.after).objects(Kind::Pulls));
    let is_merged = |pull: &Object| pull.object("remote").is_some_and(|remote| remote.text("state") == "merged");
    let merged = pulls.find(is_merged).expect("a recorded merged pull request");
    let runs = scene.records().await.objects(Kind::Runs);
    let run = runs.iter().find(|run| run.text("requestId") == request_id).expect("a run of the request");
    let (run_id, project_id) = (run.text("id"), run.text("projectId"));
    let pull = merged.with("runId", run_id).with("projectId", &project_id).with("revision", 1);
    let document = Document::new(Kind::Pulls, pull.text("id"), project_id, 1, pull.to_json());
    scene.world.table.seed(&State { documents: vec![document], ..State::default() }).await;
}
