use apptest::{Installation, RECORDING, Setup, get};
use jsjson::{Object, obj};
use platform::{Context, Dependencies};
use store::{Kind, atomic};

use crate::document::DOCUMENT;
use crate::objects;

/// Ends the running run as a feature does, at this price of a million tokens and of an hour, or without prices.
async fn end(installation: &Installation, run: Object, price: Option<f64>) {
    let mut dependencies = Dependencies::new(installation.store.clone());
    let prices = &mut dependencies.prices;
    prices.input_per_million = price;
    prices.cached_input_per_million = price;
    prices.output_per_million = price;
    prices.runtime_per_hour = price;
    let context = Context::new(dependencies).expect("a context");
    let run = &installation.put(Kind::Runs, run.with("revision", 0).with("status", "running")).await;
    let revision = run.number("revision").expect("a revision") as i64;
    let ended = atomic(&*context.store, &installation.ctx, |ctx| {
        let (store, run) = (&context.store, run.clone().with("status", "completed"));
        async move { store.put(&ctx, Kind::Runs, run.to_json().into(), revision).await }
    });
    ended.await.expect("the ended run");
}

/// What a management screen adds up of a request's runs: the estimated cost of those that have one, how many ended
/// without, and the tokens and active time of all.
#[tokio::test]
async fn the_runs_of_a_request_add_up_to_its_estimated_cost_and_show_which_have_none() {
    let case = RECORDING.find("POST /api/projects/:projectId/pulls/:id/refresh", "connection authority", 200);
    let Some(installation) = RECORDING.start(case, Setup::default()).await else { return };
    let (project_id, pull_id) = (case.segment(1), case.segment(3));
    let recorded = installation.record(Kind::Pulls, pull_id).await.text("runId");
    let recorded = installation.record(Kind::Runs, &recorded).await;
    let usage = obj! { "inputTokens" => 1_000_000, "cachedInputTokens" => 500_000, "outputTokens" => 250_000 };
    let request_id = "priced-request";
    for (id, request_id, price) in [
        ("run-1", request_id, Some(2.0)),
        ("run-2", request_id, Some(4.0)),
        ("run-3", request_id, None),
        ("run-4", "another-request", Some(8.0)),
    ] {
        let run = recorded.clone().with("id", id).with("logicalKey", id).with("requestId", request_id);
        end(&installation, run.with("usage", usage.clone()).with("activeMs", 1_800_000), price).await;
    }

    for (operation, path, list) in [
        ("getProjectState", format!("/projects/{project_id}/state"), "runs"),
        ("listProjectRecords", format!("/projects/{project_id}/collections/runs"), "items"),
    ] {
        let answer = installation.send(case.sign(get(&path))).await.expect(200, "");
        let documented = DOCUMENT.operations.values().find(|documented| documented.id == operation);
        let checked = DOCUMENT.check_answer(documented.expect("the operation"), 200, answer.body());
        assert!(checked.is_ok(), "{operation}: {checked:?}");

        let answer = answer.given();
        let runs: Vec<&Object> = objects(&answer, list).filter(|run| run.text("requestId") == request_id).collect();
        let usd = |run: &&Object| run.object("costEstimate").and_then(|estimate| estimate.number("usd"));
        // 1.25 million tokens and half an hour, at 2 and at 4.
        assert_eq!(runs.iter().filter_map(usd).sum::<f64>(), 3.5 + 7.0, "{operation}");
        assert_eq!(runs.iter().filter(|run| usd(run).is_none()).count(), 1, "{operation}");
        let tokens = |run: &&Object| run.object("usage").and_then(|usage| usage.number("inputTokens"));
        assert_eq!(runs.iter().filter_map(tokens).sum::<f64>(), 3_000_000.0, "{operation}");
        assert_eq!(runs.iter().filter_map(|run| run.number("activeMs")).sum::<f64>(), 5_400_000.0, "{operation}");
    }
}
