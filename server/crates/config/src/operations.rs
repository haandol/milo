//! What a component tells its operator.

use std::io::Write;
use std::sync::Arc;

use base::Result;
use domain::Code;
use persistence::{Environment, Settings};
use platform::{OperationsLog, OperationsLogEntry};
use rules::telemetry::AlarmMetrics;
use telemetry::{CloudWatch, Component, Disabled, Failure, Port, Resource, Source};

use crate::settings::namespace;

/// Receives each line of the operational log and of the alarm metrics, with its line feed. A line carries identifiers,
/// codes of closed sets and counts, never a request's or a model's text.
pub type Output = Arc<dyn Fn(&str) + Send + Sync>;

/// Writes each line to the standard output. One that cannot be written is lost: no work depends on it.
pub(crate) fn standard_output() -> Output {
    Arc::new(|line| {
        let _ = std::io::stdout().write_all(line.as_bytes());
    })
}

pub(crate) fn operations_log(output: Output) -> OperationsLog {
    Arc::new(move |entry| output(&entry.line()))
}

/// The metrics the installation's alarms watch: a production Lambda writes them as Embedded Metric Format lines in its own
/// log, whether or not it exports telemetry, and CloudWatch Logs makes the metrics of them. Elsewhere there are none.
pub(crate) fn alarm_metrics(environment: &Environment, settings: &Settings, output: Output) -> AlarmMetrics {
    if !settings.is_production() {
        return AlarmMetrics::default();
    }
    AlarmMetrics::to(namespace(environment), move |line| output(&format!("{line}\n")))
}

/// The operator telemetry: production exports to CloudWatch in its own Region as this component of the installation's
/// namespace, unless `MILO_TELEMETRY` is `off`; a local installation exports nothing. Making it reads no credentials and
/// sends nothing. A request that CloudWatch does not take has a line of its own in the operational log.
pub(crate) fn telemetry(
    environment: &Environment,
    settings: &Settings,
    component: Component,
    output: Output,
) -> Result<Arc<dyn Port>> {
    let Some(aws) = settings.aws().filter(|_| environment.get("MILO_TELEMETRY") != Some("off")) else {
        return Ok(Arc::new(Disabled));
    };
    let source = Source { namespace: namespace(environment).to_owned(), environment: "production".to_owned() };
    let options = telemetry::Options {
        on_failure: Some(Arc::new(move |failure| output(&failure_line(failure)))),
        ..telemetry::Options::default()
    };
    let credentials = aws.credentials_provider().ok_or(Code::NotReady)?;
    Ok(Arc::new(CloudWatch::new(&settings.region, credentials, Resource { source, component }, options)))
}

/// The line of a request CloudWatch did not take: its event, its time, and a code of the signal and the HTTP status. It
/// never holds what CloudWatch answered, the query or the data.
pub(crate) fn failure_line(failure: Failure) -> String {
    OperationsLogEntry {
        event: failure.event.as_str().to_owned(),
        at: failure.at,
        code: Some(failure.code()),
        ..OperationsLogEntry::default()
    }
    .line()
}
