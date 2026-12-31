use std::sync::{Arc, Mutex};

use jsjson::obj;
use rules::telemetry::*;

use crate::support::recorded;

#[test]
fn the_metrics_have_the_recorded_names() {
    let names = obj! {
        "inFlight" => Metric::InFlight.as_str(),
        "awaitingHuman" => Metric::AwaitingHuman.as_str(),
        "merged" => Metric::Merged.as_str(),
        "firstRound" => Metric::FirstRound.as_str(),
        "finished" => Metric::Finished.as_str(),
        "spans" => Metric::Spans.as_str(),
    };
    assert_eq!(names.to_json(), recorded("metrics.json").to_json());
}

#[test]
fn a_runs_trace_and_root_span_are_named_by_its_id_alone() {
    assert_eq!(run_trace_id("run-1"), "4c2c038287bd9d9f63e251bc2b806cc0");
    assert_eq!(run_root_span_id("run-1"), "e1413d30639fdc6b");
    assert_eq!(run_trace_id("런-😀"), "432fa1704772506740f7fe2c9020fbd5");
}

/// Alarm metrics that keep their lines.
fn kept() -> (AlarmMetrics, Arc<Mutex<Vec<String>>>) {
    let lines = Arc::new(Mutex::new(Vec::new()));
    let written = lines.clone();
    let metrics = AlarmMetrics::to("milo", move |line| written.lock().unwrap().push(line.to_owned()));
    (metrics, lines)
}

#[test]
fn each_record_is_one_line_and_an_empty_one_is_none() {
    let (metrics, lines) = kept();
    assert!(metrics.enabled());
    let gauges = [(AlarmMetric::WorkInFlight, 3.0), (AlarmMetric::InfrastructureFailureStreak, 0.0)];
    metrics.record(&gauges, 1_764_400_000_123.6);
    metrics.clone().record(&[(AlarmMetric::WorkInFlight, 1.0)], 1.0);
    metrics.record(&[], 1.0);
    let lines = lines.lock().unwrap();
    assert_eq!(lines.len(), 2, "{lines:?}");
    assert_eq!(
        lines[0],
        concat!(
            r#"{"_aws":{"Timestamp":1764400000123,"CloudWatchMetrics":[{"Namespace":"Milo/milo","#,
            r#""Dimensions":[["Installation"]],"Metrics":[{"Name":"WorkInFlight","Unit":"Count"},"#,
            r#"{"Name":"InfrastructureFailureStreak","Unit":"Count"}]}]},"Installation":"milo","#,
            r#""WorkInFlight":3,"InfrastructureFailureStreak":0}"#
        )
    );
}

#[test]
fn a_metric_named_again_keeps_its_place_with_the_later_value_and_no_value_is_not_finite() {
    use AlarmMetric::{DailyTokens, WorkInFlight, WorkProgressed};
    let values = [(WorkProgressed, 1.0), (DailyTokens, 5.0), (WorkInFlight, 2.0), (WorkProgressed, 4.0)];
    let document = alarm_metrics_document("milo", &values, 0.0).expect("a document");
    let recorded: Vec<String> = document.keys().skip(2).map(ToString::to_string).collect();
    assert_eq!(recorded, ["WorkProgressed", "DailyTokens", "WorkInFlight"]);
    assert_eq!(document.number("WorkProgressed"), Some(4.0));

    let lost = [(WorkProgressed, 1.0), (DailyTokens, f64::INFINITY), (WorkProgressed, f64::NAN)];
    assert_eq!(alarm_metrics_document("milo", &lost, 0.0), None);
}

#[test]
fn nothing_is_recorded_without_a_writer_and_a_failing_one_never_reaches_the_caller() {
    let progressed = [(AlarmMetric::WorkProgressed, 1.0)];
    let none = AlarmMetrics::default();
    assert!(!none.enabled());
    none.record(&progressed, 1.0);
    AlarmMetrics::to("milo", |_| panic!("EPIPE")).record(&progressed, 1.0);
}
