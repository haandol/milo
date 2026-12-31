use std::fmt;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::Arc;

use jsjson::{Object, Value, arr, obj};

schemaset::text_enum! {
    /// A CloudWatch metric Milo's operational alarms watch, by its name in CloudWatch, which the infrastructure's
    /// alarms name too. They carry counts only: no project, request, person, repository content or secret, and they
    /// never gate work.
    pub enum AlarmMetric {
        /// Gauge, each scheduled dispatcher pass: runs queued, running or awaiting an external result now.
        WorkInFlight = "WorkInFlight",
        /// Count: runs that ended and Milo pull requests merged, each once, by the write that records it; each
        /// scheduled dispatcher pass adds 0.
        WorkProgressed = "WorkProgressed",
        /// Gauge: run ends and commit writes whose outcome reads could not establish.
        EndsAwaitingConfirmation = "EndsAwaitingConfirmation",
        /// Gauge: the most consecutive infrastructure failures of a queued run.
        InfrastructureFailureStreak = "InfrastructureFailureStreak",
        /// Count: work a conductor step stopped because its status reads went unanswered for the stall time.
        UnansweredReadStops = "UnansweredReadStops",
        /// Gauge, each scheduled dispatcher pass while the factory canary is on: 1 when the latest judged canary failed
        /// or the day's canary could not start, 0 otherwise.
        CanaryFailing = "CanaryFailing",
        /// Gauge, each scheduled dispatcher pass: the tokens the installation's runs recorded within the last 24 hours,
        /// counted as the dispatcher counts them before it assigns new work.
        DailyTokens = "DailyTokens",
        /// Gauge, each scheduled dispatcher pass: the installation's daily token cap.
        DailyTokenLimit = "DailyTokenLimit",
    }
}

/// The only dimension of the alarm metrics; its value is the installation namespace.
const DIMENSION: &str = "Installation";

/// Where a process writes its alarm metrics. Whoever composes the server makes one and hands clones of it to what
/// records them: a production Lambda writes to its own log, where CloudWatch Logs turns each line into the metrics, so
/// writing one needs no permission; a local installation or a test keeps the default, which records nothing.
///
/// Recording never fails and never panics: alarm metrics never change the work they describe.
#[derive(Clone, Default)]
pub struct AlarmMetrics(Option<Arc<Sink>>);

struct Sink {
    namespace: String,
    write: Box<dyn Fn(&str) + Send + Sync>,
}

impl AlarmMetrics {
    /// Writes each record of the installation of this namespace as one line, which `write` gets without a line break.
    pub fn to(namespace: impl Into<String>, write: impl Fn(&str) + Send + Sync + 'static) -> AlarmMetrics {
        AlarmMetrics(Some(Arc::new(Sink { namespace: namespace.into(), write: Box::new(write) })))
    }

    /// Whether alarm metrics are recorded at all; a caller skips reading what nobody records.
    pub fn enabled(&self) -> bool {
        self.0.is_some()
    }

    /// Writes the values at `at` (milliseconds since the epoch) as one line (see [`alarm_metrics_document`]).
    pub fn record(&self, values: &[(AlarmMetric, f64)], at: f64) {
        let Some(sink) = &self.0 else { return };
        if let Some(document) = alarm_metrics_document(&sink.namespace, values, at) {
            let line = document.to_json();
            // A writer that panics, as one on a closed output may, loses its line and nothing else.
            let _ = catch_unwind(AssertUnwindSafe(|| (sink.write)(&line)));
        }
    }
}

impl fmt::Debug for AlarmMetrics {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_tuple("AlarmMetrics").field(&self.0.as_ref().map(|sink| &sink.namespace)).finish()
    }
}

/// One Embedded Metric Format document of the values at `at` (milliseconds since the epoch, floored): the namespace, the
/// one installation dimension and the metrics' names and counts, and nothing else. A metric named again keeps its first
/// place and takes the later value; values that are not finite are left out. None when nothing is left.
pub fn alarm_metrics_document(namespace: &str, values: &[(AlarmMetric, f64)], at: f64) -> Option<Object> {
    let mut counts = Object::new();
    for (metric, value) in values {
        counts.set(metric.as_str(), *value);
    }
    counts.retain(|_, value| value.as_number().is_some_and(f64::is_finite));
    if counts.is_empty() {
        return None;
    }
    let metrics: Value = counts.keys().map(|name| obj! { "Name" => name, "Unit" => "Count" }).collect();
    let mut document = obj! {
        "_aws" => obj! {
            "Timestamp" => at.floor(),
            "CloudWatchMetrics" => arr![obj! {
                "Namespace" => format!("Milo/{namespace}"),
                "Dimensions" => arr![arr![DIMENSION]],
                "Metrics" => metrics,
            }],
        },
        DIMENSION => namespace,
    };
    document.extend(counts);
    Some(document)
}
