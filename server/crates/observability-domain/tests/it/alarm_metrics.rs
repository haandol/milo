use cstore::{Operation, Run};
use jsjson::obj;
use observability_domain::alarm_gauges;
use rules::telemetry::{AlarmMetric, alarm_metrics_document};

use crate::support::{cases, record, recorded};

/// One document per record in the installation's namespace under its one dimension; names that are not alarm metrics and
/// values that are not finite are left out, and nothing empty is written.
#[test]
fn the_alarm_metrics_are_written_as_the_recorded_documents() {
    for case in cases("documents") {
        let mut values = Vec::new();
        for pair in case.array("values").expect("the recorded values") {
            let [name, value] = pair.as_array().expect("a name and a value") else { panic!("{pair:?}") };
            let (name, value) = (name.as_js().unwrap().to_string(), value.as_js().unwrap().to_string());
            // The recording names the metrics as fields, in camel case; one of another name is no alarm metric.
            let metric = AlarmMetric::ALL.iter().find(|metric| metric.as_str().eq_ignore_ascii_case(&name));
            values.extend(metric.map(|metric| (*metric, value.parse::<f64>().expect("a number"))));
        }
        let document = alarm_metrics_document("milo", &values, case.number("at").unwrap());
        let written = document.map_or("null".to_owned(), |document| document.to_json());
        assert_eq!(written, case.text("document"), "{}", case.to_json());
    }
}

/// Work in flight as the dashboard counts it; run ends that could not be confirmed and unclear commit writes; the most
/// consecutive infrastructure failures of a queued run.
#[test]
fn the_gauges_count_what_operators_have_to_know() {
    let recorded = recorded("gauges");
    let runs: Vec<Run> = recorded
        .member("runs")
        .as_array()
        .expect("the recorded runs")
        .iter()
        .map(|run| record(run, obj! { "kind" => "change" }))
        .collect();
    let operations: Vec<Operation> = recorded
        .member("operations")
        .as_array()
        .expect("the recorded operations")
        .iter()
        .map(|operation| record(operation, obj! {}))
        .collect();
    for (expected, gauges) in [("gauges", alarm_gauges(&runs, &operations)), ("empty", alarm_gauges([], []))] {
        let expected = recorded.member(expected);
        assert_eq!(expected.as_object().expect("recorded gauges").len(), gauges.len());
        assert_eq!(
            gauges,
            [
                (AlarmMetric::WorkInFlight, "workInFlight"),
                (AlarmMetric::EndsAwaitingConfirmation, "endsAwaitingConfirmation"),
                (AlarmMetric::InfrastructureFailureStreak, "infrastructureFailureStreak"),
            ]
            .map(|(metric, name)| (metric, expected.member(name).as_number().expect("a recorded gauge")))
        );
    }
}
