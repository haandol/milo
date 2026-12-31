//! The execution snapshot of a project.

use std::collections::HashMap;

use cstore::{Run, RunStatus, WorkRequest};
use jsjson::{Object, Value, obj};
use records::Entry;
use rules::budget::{ended_active_ms, total_tokens};
use rules::run_cost::tokens;

use crate::canvas::active_since;

/// The snapshot from canonical state: the running work with its turns and source ticket, the work waiting for an
/// infrastructure retry, the held requests, the token and run-time totals, which are the sums of the runs' records, and
/// the latest rate limits the coding agent reported, as stored.
pub(crate) fn execution_state(runs: &[Entry<Run>], requests: &[Entry<WorkRequest>], now: f64) -> Object {
    let requests = || requests.iter().map(|request| &request.value);
    let by_id: HashMap<&str, &WorkRequest> = requests().map(|request| (request.id.as_str(), request)).collect();
    let ticket_of = |run: &Run| {
        let request = by_id.get(run.request_id.as_deref()?)?;
        let has_ticket =
            request.ticket.is_value() || request.source.url.as_deref().is_some_and(|url| !url.is_empty());
        has_ticket.then(|| ticket(request))
    };
    let work = |run: &Run| {
        obj! {
            "runId" => &run.id,
            "requestId" => Value::or_null(run.request_id.as_ref()),
            "kind" => run.kind.as_str(),
        }
    };
    let running = runs.iter().map(|run| &run.value).filter(|run| run.status == RunStatus::Running).map(|run| {
        work(run)
            .with("stage", &run.stage)
            .with("since", active_since(run))
            .with("turns", run.usage.as_ref().and_then(|usage| usage.turns).unwrap_or(0.0))
            .with("ticket", Value::or_null(ticket_of(run)))
    });
    let retrying =
        runs.iter().map(|run| &run.value).filter(|run| run.status == RunStatus::Queued).filter_map(|run| {
            let retry = run.retry.get()?;
            let waiting = work(run)
                .with("dueAt", retry.due_at)
                .with("failures", retry.failures)
                .with("reason", Value::or_null(run.reason.as_ref()))
                .with("ticket", Value::or_null(ticket_of(run)));
            Some(waiting)
        });
    let held = requests().filter_map(|request| {
        let hold = request.hold.get()?;
        Some(obj! {
            "requestId" => &request.id,
            "reason" => hold.reason.as_str(),
            "since" => hold.since,
            "ticket" => ticket(request),
        })
    });
    obj! {
        "running" => running.collect::<Value>(),
        "retrying" => retrying.collect::<Value>(),
        "held" => held.collect::<Value>(),
        "tokens" => token_totals(runs),
        "runtimeMs" => runs.iter().fold(0.0, |total, run| total + ended_active_ms(&run.value, now)),
        "rateLimits" => latest_rate_limits(runs),
    }
}

fn ticket(request: &WorkRequest) -> Object {
    let identifier = request.ticket.get().and_then(|ticket| ticket.identifier.as_ref());
    obj! { "identifier" => Value::or_null(identifier), "url" => Value::or_null(request.source.url.as_ref()) }
}

fn token_totals(runs: &[Entry<Run>]) -> Object {
    let (mut input, mut output, mut total) = (0.0, 0.0, 0.0);
    for run in runs {
        let spent = tokens(&run.value);
        input += spent.input;
        output += spent.output;
        total += run.value.usage.as_ref().map_or(0.0, total_tokens);
    }
    obj! { "input" => input, "output" => output, "total" => total }
}

fn latest_rate_limits(runs: &[Entry<Run>]) -> Value {
    let observed = runs.iter().filter_map(|run| Some((run.value.rate_limits.get()?.observed_at, run)));
    let latest = observed.reduce(|latest, next| if next.0 > latest.0 { next } else { latest });
    latest.map_or(Value::Null, |(_, run)| run.object().member("rateLimits").clone())
}
