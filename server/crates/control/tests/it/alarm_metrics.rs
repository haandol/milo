//! The metrics of the installation's own alarms, as passes and conductor steps record them.

use std::time::Duration;

use base::Result;
use control::{PassOptions, StepLimits, conductor_step};
use control_testkit::{Lines, SourceQuestion, World, on_paused_clock, recorded, text_at};
use cstore::Run;
use jsjson::{Object, Value};
use platform::Dependencies;
use ports::StepOutcome;
use rules::budget::window_tokens;
use store::Kind;

const METRICS: [&str; 7] = [
    "WorkInFlight",
    "WorkProgressed",
    "EndsAwaitingConfirmation",
    "InfrastructureFailureStreak",
    "DailyTokens",
    "DailyTokenLimit",
    "UnansweredReadStops",
];

fn is_gauge(line: &&Object) -> bool {
    line.get("WorkInFlight").is_some()
}

/// Asserts that the line holds the metrics' numbers and nothing else.
#[track_caller]
fn assert_only_metrics(line: &Object) {
    assert_eq!(line.text("Installation"), "milo");
    for (key, value) in line.iter() {
        let is_metric = METRICS.iter().any(|metric| key == *metric) && value.as_number().is_some();
        assert!(is_metric || key == "_aws" || key == "Installation", "{line:?}");
    }
}

#[test]
fn a_scheduled_pass_records_the_gauges_once_and_a_runs_end_counts_as_progress() {
    on_paused_clock(async || {
        let lines = Lines::new();
        let case = recorded().case("records the gauges once a scheduled pass, and a run end as progress");
        let measured = |all| Dependencies { alarm_metrics: lines.alarm_metrics(), ..all };
        let Some(world) = World::at(case.call("dispatchPass", 0), measured).await else { return };
        world.answer_source_of(case);
        world.answer_work_of(case);
        let published: Vec<_> = case.asked("source", "publish").filter_map(|asked| asked.answered()).collect();
        let [Value::Object(published)] = &*published else { panic!("one publication: {published:?}") };
        let published = published.clone();
        world.source.on("publish").set(move |asked: SourceQuestion| -> Result<Value> {
            let input = asked.input[0].as_object().expect("the publication");
            Ok(published.clone().with("branch", input.member("branch").clone()).into())
        });
        let project = world.one(Kind::Projects, |_| true).await;
        let actor = world.one(Kind::Users, |_| true).await;
        let is_queued = |run: &Object| text_at(run, "status") == "queued" && text_at(run, "kind") == "change";
        let queued = text_at(&world.one(Kind::Runs, is_queued).await, "id");
        let request = world.one(Kind::Requests, |_| true).await;
        assert_eq!(text_at(&request, "title"), "Fix guide");
        assert!(text_at(&request, "body").contains("sk-test-secret"));

        let one_tick = PassOptions { budget_ms: 0, handoff_by: Some(0), ..PassOptions::default() };
        lines.take();
        world.pass(one_tick.clone()).await.unwrap();
        let mut written = lines.take();
        let gauges: Vec<_> = written.iter().filter(is_gauge).collect();
        let [gauges] = &*gauges else { panic!("the gauges, once: {gauges:?}") };
        // The tokens the dispatcher counts before it assigns work, and the daily cap an installation has by default.
        let runs = records::listed::<Run>(&world.ctx, &*world.services.context.store, None).await.unwrap();
        let runs = runs.iter().map(|run| &run.value);
        let tokens = window_tokens(runs, world.clock.now() as f64, 24.0 * 60.0 * 60.0 * 1_000.0);
        for (metric, value) in METRICS.into_iter().zip([1.0, 0.0, 0.0, 0.0, tokens, 400_000_000.0]) {
            assert_eq!(gauges.number(metric), Some(value), "{metric}");
        }

        let conductor = text_at(&world.record(Kind::Runs, &queued).await, "conductor.id");
        let event = format!(r#"{{"runId":"{queued}","conductor":"{conductor}","loop":0}}"#);
        let (runs, telemetry) = (&*world.services.runs, &*world.services.factory_telemetry);
        // The step follows the run's work until it settles.
        let limits = StepLimits { slice_ms: 24 * 60 * 60 * 1_000, telemetry_wait: Duration::ZERO };
        let step = conductor_step(&world.ctx, runs, telemetry, &*world.conductors, event.as_bytes(), limits);
        assert_eq!(step.await.unwrap().outcome, StepOutcome::End);
        assert_eq!(text_at(&world.record(Kind::Runs, &queued).await, "status"), "completed");
        let of_step = lines.take();
        assert_eq!(of_step.iter().filter(is_gauge).count(), 0, "{of_step:?}");
        let counted = of_step.iter().filter(|line| line.number("WorkProgressed") == Some(1.0)).count();
        assert_eq!(counted, 1, "{of_step:?}");
        written.extend(of_step);

        world.pass(PassOptions { is_notified: true, ..one_tick }).await.unwrap();
        let of_notified = lines.take();
        assert_eq!(of_notified.iter().filter(is_gauge).count(), 0, "{of_notified:?}");
        written.extend(of_notified);

        written.iter().for_each(assert_only_metrics);
        let written = format!("{written:?}");
        for text in [&*text_at(&project, "id"), &queued, "Fix guide", "sk-test-secret", &text_at(&actor, "id")] {
            assert!(!written.contains(text), "{text}");
        }
    });
}
