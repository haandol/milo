//! What a run cost: whatever the prices and the use, Milo decides the same about the work and exports the same metrics.

use std::collections::BTreeSet;
use std::sync::Arc;

use control_testkit::{Lines, RecordingTelemetry, number_at, on_paused_clock};
use jsjson::{Object, obj};
use rules::run_cost::Prices;
use store::{Kind, atomic};
use telemetry::Attributes;

use crate::scenario::{Scenario, revision_of};

#[derive(Debug, PartialEq)]
struct Outcome {
    /// What an administrator's activation of the rubric made of it.
    activated: (String, f64),
    /// What each minute left of the pull request until Milo merged it.
    course: Vec<[String; 3]>,
    /// The exported metrics, each with its labels.
    metrics: BTreeSet<(String, Attributes)>,
    /// The names of the alarms' metrics.
    alarm_metrics: BTreeSet<String>,
    /// Both loops' goal and tension as the dashboard shows them.
    tension: Object,
}

impl Scenario {
    /// Ends the run that delivered the pull request as a feature does, after it used these tokens, and answers the
    /// estimate its end froze.
    async fn end_delivery(&self, tokens: i64) -> Option<f64> {
        let id = self.pull().await.text("runId");
        let usage = obj! { "inputTokens" => tokens, "outputTokens" => tokens, "totalTokens" => 2 * tokens };
        let working = |run: &mut Object| {
            run.set("status", "running").set("usage", usage).set("activeMs", 60_000);
        };
        let run = &self.edit(Kind::Runs, &id, working).await;
        let store = &*self.services.context.store;
        let ended = atomic(store, &self.ctx, |ctx| async move {
            let ended = run.clone().with("status", "completed").to_json();
            store.put(&ctx, Kind::Runs, ended.into(), revision_of(run) as i64).await
        });
        ended.await.expect("the ended run").object()?.object("costEstimate")?.number("usd")
    }
}

/// What becomes of a pull request at this price of everything, after the run that delivered it used these tokens; None
/// skips the test.
async fn outcome(price: Option<f64>, tokens: i64) -> Option<Outcome> {
    let test = "keeps them until judged again when an administrator pauses the active revision";
    let (telemetry, lines) = (Arc::new(RecordingTelemetry::new()), Lines::new());
    let scenario = Scenario::at(test).await?.deployed_with(|dependencies| {
        dependencies.prices = Prices {
            input_per_million: price,
            cached_input_per_million: price,
            output_per_million: price,
            runtime_per_hour: price,
        };
        dependencies.telemetry = telemetry.clone();
        dependencies.alarm_metrics = lines.alarm_metrics();
    });
    assert_eq!(scenario.end_delivery(tokens).await.is_some(), price.is_some());

    let id = scenario.active_policy().await.text("id");
    scenario.pause_policy().await;
    let revision = revision_of(&scenario.record(Kind::Policies, &id).await);
    let automation = &scenario.services.automation;
    let activated = automation.activate(&scenario.ctx, &scenario.admin, &scenario.project_id, &id, revision).await;
    let activated = activated.expect("the activation").object().clone();
    let course = scenario.course().await;
    let points = telemetry.batches().into_iter().flat_map(|batch| batch.points);
    scenario.clock.pass(1).await;
    let dashboard = &scenario.services.dashboard;
    let shown = dashboard.view(&scenario.ctx, &scenario.admin.id, &scenario.project_id).await;
    Some(Outcome {
        activated: (activated.text("status"), revision_of(&activated)),
        course,
        metrics: points.map(|point| (point.name, point.attributes)).collect(),
        alarm_metrics: lines.take().iter().flat_map(|line| line.iter().map(|(name, _)| name.to_string())).collect(),
        tension: shown.expect("the dashboard").object("tension").expect("the measures").clone(),
    })
}

#[test]
fn neither_prices_nor_a_dearer_run_change_what_milo_decides_or_which_metrics_it_exports() {
    on_paused_clock(async || {
        let Some(unpriced) = outcome(None, 1_000).await else { return };
        assert_eq!(unpriced.activated.0, "active");
        for price in [0.01, 1_000_000.0] {
            assert_eq!(outcome(Some(price), 1_000).await.expect("the same table"), unpriced, "at {price}");
        }

        // Only the measured cost rises: the tokens of a completed request, never an amount.
        let dearer = outcome(Some(1_000_000.0), 50_000).await.expect("the same table");
        let tokens = |outcome: &Outcome| number_at(&outcome.tension, "product.tokensPerCompleted");
        assert_eq!(tokens(&dearer) - tokens(&unpriced), 2 * 49_000);
        assert_eq!(Outcome { tension: unpriced.tension.clone(), ..dearer }, unpriced);
    });
}
