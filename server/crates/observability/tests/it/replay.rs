//! Every recorded call, made again: its answer or failure, what it emitted, queried and recorded as alarm metrics, the
//! trackers it asked for and, for a call that reads records, that it changed none.
//!
//! The recording is older than four parts of the contract, which are taken out before the comparison and checked in their
//! place: the token limit's share and the enforcement measure of a view ([`without_later_measures`]), the daily tokens of an
//! alarm line ([`without_daily_tokens`]), the root span of a run ([`without_run_root`]) and the messages of an agent span,
//! which are metadata only ([`without_messages`]).

use std::sync::atomic::{AtomicUsize, Ordering::SeqCst};
use std::sync::{Arc, Mutex};

use base::Result;
use cstore::Document;
use ctx::Ctx;
use futures::future::join_all;
use jsjson::{Object, Value, obj};
use observability::{Dashboard, FactoryTelemetry, RunStop};
use platform::{Context, Dependencies};
use ports::ModelCallRound;
use replaytest::ports::sorted_json;
use rules::telemetry::{AlarmMetric, AlarmMetrics, Metric, alarm_metrics_document, run_root_span_id};
use store::atomic;
use storetest::Table;
use telemetry::{Attributes, Batch, Kind, SpanKind};

use crate::recorded_ports::{RecordedTelemetry, Trackers};
use crate::recording::{Case, RECORDING};
use crate::support::NoRecords;

/// How many calls are made at once, each on a table of its worker's own.
const WORKERS: usize = 8;

const NAMESPACE: &str = "milo";

#[tokio::test(flavor = "multi_thread")]
async fn the_dashboard_answers_as_recorded() {
    replay("dashboard").await;
}

#[tokio::test(flavor = "multi_thread")]
async fn the_factory_telemetry_observes_as_recorded() {
    replay("telemetry").await;
}

async fn replay(service: &'static str) {
    let cases: Vec<&Case> = RECORDING.cases.iter().filter(|case| case.service == service).collect();
    assert!(!cases.is_empty(), "no recorded call");
    let (cases, next) = (Arc::new(cases), Arc::new(AtomicUsize::new(0)));
    let work = |cases: Arc<Vec<&'static Case>>, next: Arc<AtomicUsize>| async move {
        let table = Table::create().await;
        let mut differences = Vec::new();
        while let Some(case) = cases.get(next.fetch_add(1, SeqCst)) {
            // A call that reads records needs the local DynamoDB; the others are made without it.
            if case.before.is_none() || table.is_some() {
                let found = differences_of(case, table.as_ref()).await;
                differences.extend(found.into_iter().map(|text| format!("{} / {}: {text}", case.test, case.call)));
            }
        }
        differences
    };
    let workers = join_all((0..WORKERS).map(|_| tokio::spawn(work(cases.clone(), next.clone())))).await;
    let differences: Vec<String> =
        workers.into_iter().flat_map(|found| found.expect("the replayed calls")).collect();
    assert!(differences.is_empty(), "{} differences\n{}", differences.len(), differences.join("\n"));
}

/// How the outcome of the call, made again, differs from the recorded one.
async fn differences_of(case: &'static Case, table: Option<&Table>) -> Vec<String> {
    let ctx = &Ctx::background();
    let port = Arc::new(RecordedTelemetry::new(case));
    let trackers = Arc::new(Trackers::new(case));
    let alarms: Arc<Mutex<Vec<String>>> = Arc::default();
    let store = match (RECORDING.state(case), table) {
        (Some(state), Some(table)) => {
            table.replace(&state).await;
            let store = apitest::store(table);
            let saved = atomic(&*store, ctx, |ctx| {
                let store = &store;
                async move {
                    for secret in &case.secrets {
                        store.save_secret(&ctx, &secret.project_id, &secret.id, &secret.credential).await?;
                    }
                    Ok(())
                }
            });
            saved.await.expect("the saved credentials");
            case.sensitive.iter().for_each(|value| store.register_sensitive_value(value));
            Some(store)
        }
        _ => None,
    };
    let held = match table {
        Some(table) if store.is_some() => Some((table, table.everything().await)),
        _ => None,
    };
    let sink = alarms.clone();
    let dependencies = Dependencies {
        telemetry: port.clone(),
        events: Some(trackers.clone()),
        alarm_metrics: match case.alarms_enabled {
            true => AlarmMetrics::to(NAMESPACE, move |line| sink.lock().unwrap().push(line.to_owned())),
            false => AlarmMetrics::default(),
        },
        clock: Arc::new(|| case.now as i64),
        ..Dependencies::new(store.map_or_else(|| Arc::new(NoRecords) as _, |store| store as _))
    };
    let context = Arc::new(Context::new(dependencies).expect("the context of a recorded call"));

    let answer = call(ctx, case, context).await;
    let mut differences = Vec::new();
    let mut compare = |what: &str, got: String, wanted: String| {
        if got != wanted {
            differences.push(format!("{what}\n got {got}\nwant {wanted}"));
        }
    };
    let outcome = match &answer {
        Ok(None) => "null".to_owned(),
        Ok(Some(answer)) => answer.to_json(),
        Err(error) => replaytest::failure(error),
    };
    compare("outcome", outcome, case.failure.clone().unwrap_or_else(|| case.result.to_json()));

    // A run's spans hang under its root; a validation's rounds belong to no run.
    let run = matches!(&*case.call, "runEnded" | "roundRecorded").then(|| member(case, "run").text("id"));
    let emitted = port.emitted().into_iter().map(|batch| match &run {
        Some(run_id) => batch_json(&without_run_root(batch, run_id)),
        None => batch_json(&batch),
    });
    compare("emitted", lines(emitted), lines(case.emits.iter().map(|emit| recorded_batch(&emit.batch))));

    compare("queries", sorted(port.asked()), sorted(case.queries_today().map(|(query, _)| query)));
    compare("flushes", port.flushes().to_string(), case.flushes.to_string());
    let is_snapshot = case.call == "alarmSnapshot";
    let written = std::mem::take(&mut *alarms.lock().unwrap());
    let written = written.iter().map(|line| without_daily_tokens(line, is_snapshot));
    compare(
        "alarm metrics",
        lines(written),
        lines(case.alarms.iter().filter_map(|alarm| {
            let values: Vec<(AlarmMetric, f64)> = alarm
                .values
                .iter()
                .filter_map(|(name, value)| {
                    let named = |metric: &&AlarmMetric| metric.as_str().eq_ignore_ascii_case(&name.to_string());
                    Some((*AlarmMetric::ALL.iter().find(named)?, value.as_number()?))
                })
                .collect();
            Some(alarm_metrics_document(NAMESPACE, &values, alarm.at)?.to_json())
        })),
    );
    compare("trackers asked for", lines(trackers.asked()), lines(case.capabilities.keys().cloned()));
    if let Some((table, before)) = held {
        compare("records", table.everything().await, before);
    }
    differences
}

/// Makes the recorded call and answers what it answered.
async fn call(ctx: &Ctx, case: &Case, context: Arc<Context>) -> Result<Option<Object>> {
    let args = &case.args;
    let telemetry = FactoryTelemetry::new(context.clone());
    let dashboard = Dashboard::new(context);
    let reader = || (member(case, "actor").text("id"), args.text("projectId"));
    match &*case.call {
        "view" => {
            let (actor_id, project_id) = reader();
            return Ok(Some(without_later_measures(dashboard.view(ctx, &actor_id, &project_id).await?)));
        }
        "state" => {
            let (actor_id, project_id) = reader();
            return dashboard.state(ctx, &actor_id, &project_id).await.map(Some);
        }
        "metrics" => {
            let (actor_id, project_id) = reader();
            return dashboard.metrics(ctx, &actor_id, &project_id).await.map(Some);
        }
        "runEnded" => {
            let stop = RunStop {
                started: args.number("started"),
                earlier_rounds: args.number("earlierRounds").expect("earlier rounds") as usize,
                ended: args.bool("ended").expect("whether it ended"),
                first_end: args.bool("firstEnd").expect("whether it ended first"),
            };
            telemetry.run_stopped(&record(case, "run"), stop);
        }
        "merged" => telemetry.merged(&record(case, "pull")),
        "roundRecorded" => telemetry.round_recorded(ctx, &record(case, "run"), &round(case)).await,
        "validationRound" => {
            let policy = member(case, "policy");
            let revision = policy.number("revision").expect("a revision");
            let examples = records::string_list(args.member("exampleIds"));
            let (project_id, policy_id) = (policy.text("projectId"), policy.text("id"));
            telemetry.validation_round(ctx, &project_id, &policy_id, revision, &examples, &round(case)).await;
        }
        "snapshot" => {
            let earlier = member(case, "snapshots").iter();
            let earlier = earlier.map(|(id, at)| (id.to_string(), at.as_number().expect("a time") as i64));
            telemetry.snapshots().lock().unwrap().extend(earlier);
            telemetry.snapshot(ctx).await?;
            let queued: Object =
                telemetry.snapshots().lock().unwrap().iter().map(|(id, at)| (&**id, *at)).collect();
            let later = case.later.member("snapshots");
            assert_eq!(sorted_json(&queued.into()), sorted_json(later), "when the gauges were last queued");
        }
        "alarmSnapshot" => telemetry.alarm_snapshot(ctx).await?,
        other => panic!("no recorded call is a {other}"),
    }
    Ok(None)
}

fn member<'a>(case: &'a Case, name: &str) -> &'a Object {
    case.args.object(name).unwrap_or_else(|| panic!("a {} without {name}", case.call))
}

fn record<T: Document>(case: &Case, name: &str) -> T {
    cstore::decode(member(case, name).to_json().as_bytes()).expect("a recorded record")
}

/// The recorded round as the runtime records it now: the length of each message part in place of its text, argument or
/// answer, and a call without messages marked so.
fn round(case: &Case) -> ModelCallRound {
    let mut round = member(case, "round").clone();
    for call in round.get_mut("calls").and_then(Value::as_array_mut).into_iter().flatten() {
        let call = call.as_object_mut().expect("a call");
        if let Some(omitted) = call.delete("contentOmitted") {
            call.set("messagesOmitted", omitted);
        }
        for side in ["input", "output"] {
            for message in call.get_mut(side).and_then(Value::as_array_mut).into_iter().flatten() {
                let parts = message.as_object_mut().and_then(|message| message.get_mut("parts"));
                for part in parts.and_then(Value::as_array_mut).into_iter().flatten() {
                    let part = part.as_object_mut().expect("a part");
                    for text in ["content", "arguments", "response"] {
                        if let Some(length) = part.string(text).map(|text| text.length()) {
                            part.delete(text);
                            part.set("length", length);
                        }
                    }
                }
            }
        }
    }
    ModelCallRound {
        work_id: round.text("workId"),
        model: round.string("model").map(|model| model.to_string()),
        calls: jsjson::from_value(round.member("calls").clone()).expect("recorded calls"),
        interrupted: round.bool("interrupted").unwrap_or_default(),
    }
}

/// The view without what it shows beside each loop's tension pair since requests have a token limit and improvements are
/// enforced: the share of the product loop's ended requests that limit stopped, a number or null, and how the factory
/// loop's activated improvements were enforced.
fn without_later_measures(mut view: Object) -> Object {
    let tension = view.object_mut("tension").expect("the tension pairs");
    let share = tension.delete("productTokenLimitEnded");
    assert!(matches!(share, Some(Value::Null | Value::Number(_))), "no share of the token limit: {share:?}");
    let enforcement = tension.delete("factoryEnforcement");
    assert!(matches!(enforcement, Some(Value::Object(_))), "no enforcement measure: {enforcement:?}");
    view
}

/// The alarm line without the installation's daily tokens and their cap, which every snapshot has and no other line.
fn without_daily_tokens(line: &str, is_snapshot: bool) -> String {
    let mut document = jsjson::parse(line).expect("an alarm line").as_object().expect("a document").clone();
    let is_daily = |name: String| name == "DailyTokens" || name == "DailyTokenLimit";
    for name in ["DailyTokens", "DailyTokenLimit"] {
        assert_eq!(document.delete(name).is_some(), is_snapshot, "{name} in {line}");
    }
    let definitions = document.object_mut("_aws").and_then(|aws| aws.get_mut("CloudWatchMetrics"));
    let definition =
        definitions.and_then(Value::as_array_mut).and_then(|definitions| definitions[0].as_object_mut());
    let metrics = definition.and_then(|definition| definition.get_mut("Metrics")).and_then(Value::as_array_mut);
    let metrics = metrics.expect("the metrics of an alarm line");
    metrics.retain(|metric| !is_daily(metric.as_object().expect("a metric").text("Name")));
    document.to_json()
}

/// The batch as it was before a run had one root span: without that root and its count among the spans exported, and with
/// the run's segments and rounds, which hang under it, as roots of their own.
fn without_run_root(mut batch: Batch, run_id: &str) -> Batch {
    let root = run_root_span_id(run_id);
    let exported = batch.spans.len();
    for span in batch.spans.iter().filter(|span| span.span_id == root) {
        assert_eq!(span.parent_span_id, None, "the root of a run is a root");
    }
    batch.spans.retain(|span| span.span_id != root);
    let removed = (exported - batch.spans.len()) as f64;
    for span in &mut batch.spans {
        assert_eq!(span.parent_span_id.take().as_ref(), Some(&root), "a segment hangs under the run's root");
    }
    for span in batch.agent_spans.iter_mut().filter(|span| span.name.starts_with("invoke_agent ")) {
        assert_eq!(span.parent_span_id.take().as_ref(), Some(&root), "a round hangs under the run's root");
    }
    if removed > 0.0 {
        let is_count = |name: &str| name == Metric::Spans.as_str();
        batch.points.iter_mut().filter(|point| is_count(&point.name)).for_each(|point| point.value -= removed);
        batch.points.retain(|point| !is_count(&point.name) || point.value > 0.0);
    }
    batch
}

/// The batch with only the members it has something of, its keys sorted and its agent spans without their messages.
fn batch_json(batch: &Batch) -> String {
    let named = |attributes: &Attributes| attributes.iter().map(|(key, value)| (*key, value)).collect::<Object>();
    let points: Value = batch
        .points
        .iter()
        .map(|point| {
            obj! {
                "name" => &point.name,
                "kind" => match point.kind { Kind::Gauge => "gauge", Kind::Sum => "sum" },
                "value" => point.value,
                "attributes" => named(&point.attributes),
                "at" => point.at,
            }
        })
        .collect();
    let spans: Value = batch
        .spans
        .iter()
        .map(|span| {
            obj! {
                "traceId" => &span.trace_id,
                "spanId" => &span.span_id,
                "parentSpanId" => Value::or_null(span.parent_span_id.as_ref()),
                "name" => &span.name,
                "start" => span.start,
                "end" => span.end,
                "attributes" => named(&span.attributes),
                "failed" => span.failed,
            }
        })
        .collect();
    let agent_spans: Value = batch
        .agent_spans
        .iter()
        .map(|span| {
            assert_messages_are_metadata(&span.attributes);
            obj! {
                "traceId" => &span.trace_id,
                "spanId" => &span.span_id,
                "parentSpanId" => Value::or_null(span.parent_span_id.as_ref()),
                "name" => &span.name,
                "kind" => match span.kind { SpanKind::Server => "server", SpanKind::Client => "client" },
                "start" => span.start,
                "end" => span.end,
                "attributes" => without_messages(span.attributes.clone()),
                "failed" => span.failed,
            }
        })
        .collect();
    without_empty(obj! { "points" => points, "spans" => spans, "agentSpans" => agent_spans })
}

/// The recorded batch as [`batch_json`] writes one.
fn recorded_batch(batch: &Value) -> String {
    let mut batch = batch.as_object().expect("a recorded batch").clone();
    for span in batch.get_mut("agentSpans").and_then(Value::as_array_mut).into_iter().flatten() {
        let attributes = span.as_object_mut().and_then(|span| span.object_mut("attributes")).expect("attributes");
        *attributes = without_messages(attributes.clone());
    }
    without_empty(batch)
}

/// A batch that says it has no points and one that says nothing of points are the same.
fn without_empty(mut batch: Object) -> String {
    batch.retain(|_, items| items.as_array().is_some_and(|items| !items.is_empty()));
    sorted_json(&batch.into())
}

fn is_message(key: &str) -> bool {
    ["milo.messages", "gen_ai.input.messages", "gen_ai.output.messages"].contains(&key)
        || key.starts_with("milo.messages.input.")
        || key.starts_with("milo.messages.output.")
}

fn without_messages(mut attributes: Object) -> Object {
    attributes.retain(|key, _| !is_message(&key.to_string()));
    attributes
}

/// An agent span carries no text, tool argument or tool answer: only what kind of parts its messages have, how long they
/// are and which files they change.
fn assert_messages_are_metadata(attributes: &Object) {
    for (key, value) in attributes.iter() {
        let key = key.to_string();
        if !is_message(&key) || key == "milo.messages" {
            continue;
        }
        assert!(key.ends_with(".messages"), "an agent span carries {key}");
        let messages = jsjson::parse(value.as_js().expect("a text")).expect("messages");
        for message in messages.as_array().expect("a list of messages") {
            for part in message.member("parts").as_array().expect("the parts of a message") {
                let fields = part.as_object().expect("a part").keys().map(ToString::to_string);
                let known = ["type", "id", "name", "length", "files", "omitted_files", "exit_code"];
                let others: Vec<String> = fields.filter(|field| !known.contains(&&**field)).collect();
                assert!(others.is_empty(), "{key} carries {others:?}");
            }
        }
    }
}

fn lines(texts: impl IntoIterator<Item = String>) -> String {
    texts.into_iter().collect::<Vec<_>>().join("\n     ")
}

fn sorted(texts: impl IntoIterator<Item = String>) -> String {
    let mut texts: Vec<String> = texts.into_iter().collect();
    texts.sort_unstable();
    lines(texts)
}
