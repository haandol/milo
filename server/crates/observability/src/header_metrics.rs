//! The five header values of the dashboard, which CloudWatch answers.

use std::panic::AssertUnwindSafe;

use ctx::Ctx;
use futures::FutureExt;
use futures::future::join_all;
use jsjson::{Object, Value, obj};
use rules::telemetry::Metric;
use telemetry::Port;

/// Why a header value is unknown when its query failed; the provider's own error text is never shown.
pub(crate) const UNREADABLE_METRIC: &str = "CloudWatch 지표를 조회할 수 없습니다.";

/// The days the rate of first passes of the required CI counts.
const FIRST_PASS_DAYS: usize = 7;

/// Whether the text can be quoted into a PromQL label matcher as it is. Identifiers are generated, and anything else could
/// not be quoted safely.
pub(crate) fn is_label(text: &str) -> bool {
    !text.is_empty() && text.bytes().all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
}

/// The header values of a project by their name, read at once. One that cannot be read is unknown with its reason and
/// leaves the others.
pub(crate) async fn header_metrics(ctx: &Ctx, port: &dyn Port, project_id: &str) -> Object {
    let queries = metric_queries(project_id, port.namespace().filter(|namespace| is_label(namespace)));
    let answers = join_all(queries.iter().map(|(_, promql)| read(ctx, port, promql))).await;
    let mut values = Object::new();
    values.extend(queries.iter().map(|(name, _)| *name).zip(answers));
    values
}

async fn read(ctx: &Ctx, port: &dyn Port, promql: &str) -> Object {
    let answer = AssertUnwindSafe(port.query(ctx, promql)).catch_unwind().await;
    match answer {
        Ok(telemetry::Value::Known(value)) => obj! { "value" => value, "reason" => Value::Null },
        Ok(telemetry::Value::Unknown(reason)) => obj! { "value" => Value::Null, "reason" => reason },
        Err(_) => obj! { "value" => Value::Null, "reason" => UNREADABLE_METRIC },
    }
}

/// The queries of the header values, in the order the dashboard answers them.
///
/// Every selector names the project and, when the installation's namespace is known, the namespace its metrics carry as the
/// resource attribute `service.namespace`, so installations that share an account never mix. No range is longer than a
/// day, the longest CloudWatch accepts: the week of first rounds is the sum of seven consecutive days.
pub(crate) fn metric_queries(project_id: &str, namespace: Option<&str>) -> [(&'static str, String); 5] {
    let installation = namespace.map(|namespace| format!(r#","@resource.service.namespace"="{namespace}""#));
    let installation = installation.unwrap_or_default();
    let selector = |metric: Metric, outcome: &str| {
        format!(r#"{{"{metric}","milo.project.id"="{project_id}"{installation}{outcome}}}"#)
    };
    let latest = |metric| format!("max(last_over_time({}[10m]))", selector(metric, ""));
    // A counter without a data point in the window is 0 only while the project's gauge proves that export is on.
    let counted = |metric| {
        let exporting = format!("(0 * {})", latest(Metric::InFlight));
        format!("(sum(sum_over_time({}[24h])) or {exporting})", selector(metric, ""))
    };
    let passed = weekly_count(&selector(Metric::FirstRound, r#","milo.outcome"="passed""#));
    let all = weekly_count(&selector(Metric::FirstRound, ""));
    [
        ("inFlight", latest(Metric::InFlight)),
        ("awaitingHuman", latest(Metric::AwaitingHuman)),
        ("merged", counted(Metric::Merged)),
        // A week without a first round has no rate: its count of 0 is filtered out rather than divided by.
        ("ciFirstPass", format!("{passed} / ({all} > 0)")),
        ("spans", counted(Metric::Spans)),
    ]
}

/// The count of the last seven days, one day at a time; a day without data points adds 0.
fn weekly_count(selector: &str) -> String {
    let days = (0..FIRST_PASS_DAYS).map(|day| {
        let offset = if day == 0 { String::new() } else { format!(" offset {day}d") };
        format!("(sum(sum_over_time({selector}[1d]{offset})) or vector(0))")
    });
    format!("({})", days.collect::<Vec<_>>().join(" + "))
}
