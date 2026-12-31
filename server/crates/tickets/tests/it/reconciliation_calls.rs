//! Every recorded call of the ticket reconciliation, made again.

use std::collections::BTreeMap;
use std::sync::{Arc, PoisonError};

use async_trait::async_trait;
use base::Result;
use cstore::{EventConnection, FactoryDefinitionRecord, Run};
use ctx::Ctx;
use jsjson::{Object, Value, obj};
use platform::Context;
use profile::factory_definition_record_id;
use projects::project_operations;
use replaytest::HookCalls;
use storetest::Table;
use tickets::{Pending, RunControl, TicketRead, TicketReconciliation};

use crate::recording::{Case, RECONCILIATION, World, difference};
use crate::tracker::{canonical, recorded_events};

#[tokio::test(flavor = "multi_thread")]
async fn every_call_answers_and_writes_as_recorded() {
    let differences = RECONCILIATION.replay(replay).await;
    assert!(differences.is_empty(), "{} differences\n{}", differences.len(), differences.join("\n"));
}

/// Notes the runs that are interrupted and resumed and changes none.
#[derive(Default)]
pub struct NotedRuns(pub HookCalls);

#[async_trait]
impl RunControl for NotedRuns {
    async fn interrupt(&self, _: &Ctx, run_id: &str) -> Result<()> {
        self.0.note("interrupt", run_id);
        Ok(())
    }

    async fn resume_held(&self, _: &Ctx, run_id: &str) -> Result<()> {
        self.0.note("resumeHeld", run_id);
        Ok(())
    }
}

/// What a call answered and should have, and what else it did otherwise than recorded.
struct Made {
    result: Result<Value>,
    wanted: Value,
    differences: Vec<String>,
}

impl Made {
    fn new(case: &Case, result: Result<Value>) -> Made {
        Made { result, wanted: case.result.clone(), differences: Vec::new() }
    }
}

async fn replay(table: Arc<Table>, case: &'static Case) -> Vec<String> {
    if case.test.contains("a tracker added only in the connectors package") {
        // The record contract names the shipped trackers only: a connection of another one is no record.
        return Vec::new();
    }
    let world = World::on(table, &RECONCILIATION, case, |all| all).await;
    let runs = Arc::new(NotedRuns::default());
    let reconciliation = TicketReconciliation::new(world.context.clone(), runs.clone());
    let Made { result, wanted, mut differences } = call(case, &world, &reconciliation).await;

    differences.extend(case.outcome_difference(&result));
    differences.extend(world.tracker.differences());
    let (ids, records) = world.compared_with(&RECONCILIATION.records(case.after)).await;
    differences.extend(records);
    if let (Ok(answer), None) = (&result, &case.failure) {
        differences.extend(difference("answer", &ids.applied(&answer.to_json()), &wanted.to_json()));
    }
    // Connections are read side by side: what is noted of them has no order between them.
    let is_unordered = matches!(&*case.call, "reconcileAll" | "beforeStart");
    let lines = |mut lines: Vec<String>| {
        if is_unordered {
            lines.sort_unstable();
        }
        lines.join("\n")
    };
    differences.extend(difference("runs", &lines(runs.0.all()), &lines(case.hooks())));
    let logs = world.logs().iter().map(|entry| ids.applied(entry)).collect();
    differences.extend(difference("log entries", &lines(logs), &lines(case.logs())));
    differences.extend(world.audit_difference(&ids, &case.audits).await);
    differences
}

async fn call(case: &Case, world: &World, reconciliation: &TicketReconciliation) -> Made {
    let ctx = &world.ctx;
    match &*case.call {
        "reconcileAll" => reconcile_all(case, world, reconciliation).await,
        "beforeStart" => {
            let starting = case.args.member("starting").as_array().expect("the runs");
            let starting: Vec<Run> = starting.iter().map(run_of).collect();
            let failed = reconciliation.before_start(ctx, &starting.iter().collect::<Vec<_>>()).await;
            let sorted = |mut ids: Vec<String>| {
                ids.sort_unstable();
                Value::from(ids)
            };
            Made {
                result: failed.map(|ids| sorted(ids.into_iter().collect())),
                wanted: sorted(records::string_list(&case.result)),
                differences: Vec::new(),
            }
        }
        "reread" => {
            let count = reconciliation.reconcile(ctx, &case.arg("connectionId")).await;
            Made::new(case, count.map(|count| (count as i64).into()))
        }
        "read" => read(case, ctx, reconciliation).await,
        "applyRead" => {
            let applied = reconciliation.apply_read(ctx, &read_of(case.args.member("read"))).await;
            let answer = applied.map(|applied| {
                obj! { "count" => applied.count as i64, "settled" => applied.settled, "changed" => applied.changed }
            });
            Made::new(case, answer.map(Value::from))
        }
        "ticketOf" => {
            let ticket = reconciliation.ticket_of(ctx, &run_of(case.args.member("run"))).await;
            let answer = ticket.map(|ticket| {
                Value::or_null(ticket.map(|ticket| {
                    obj! { "connectionId" => ticket.connection_id, "objectId" => ticket.object_id }
                }))
            });
            Made::new(case, answer)
        }
        other => panic!("an unknown call: {other}"),
    }
}

fn run_of(run: &Value) -> Run {
    cstore::decode(run.to_json().as_bytes()).expect("a run")
}

/// Reads all connections, starting from when each was last read, and compares when each counts as read afterwards.
///
/// The least polling interval and its default have grown since the recording. So each recorded last read is given earlier
/// by as much as its project's interval grew: a connection that was due is due under the new bounds too, and one that was
/// not is not. A connection the call did not read keeps the last read it was given.
async fn reconcile_all(case: &Case, world: &World, reconciliation: &TicketReconciliation) -> Made {
    let times = |object: Option<&Object>| -> BTreeMap<String, i64> {
        let times = object.into_iter().flat_map(Object::iter);
        times.map(|(id, at)| (id.to_string(), at.as_number().expect("a time") as i64)).collect()
    };
    let mut wanted = times(case.state.object("refreshed"));
    for (id, last) in times(case.args.member("refreshed").as_object()) {
        let shifted = last - interval_growth(&world.ctx, &world.context, &id).await;
        if wanted.get(&id) == Some(&last) {
            wanted.insert(id.clone(), shifted);
        }
        reconciliation.refreshed().lock().unwrap_or_else(PoisonError::into_inner).insert(id, shifted);
    }
    let result = reconciliation.reconcile_all(&world.ctx).await.map(|()| Value::Null);
    let refreshed = reconciliation.refreshed().lock().unwrap_or_else(PoisonError::into_inner).clone();
    let refreshed: BTreeMap<String, i64> = refreshed.into_iter().collect();
    let differences = difference("last reads", &format!("{refreshed:?}"), &format!("{wanted:?}"));
    Made { differences: differences.into_iter().collect(), ..Made::new(case, result) }
}

/// By how much the polling interval of the connection's project grew since the recording, which was made with one of 10 to
/// 600 seconds and 30 seconds by default.
async fn interval_growth(ctx: &Ctx, context: &Context, connection_id: &str) -> i64 {
    let store = &*context.store;
    let connection = records::stored::<EventConnection>(ctx, store, connection_id).await.expect("the connection");
    let Some(connection) = connection else { return 0 };
    let project_id = &connection.value.project_id;
    let definition_id = factory_definition_record_id(project_id);
    let definition = records::stored::<FactoryDefinitionRecord>(ctx, store, &definition_id).await;
    let definition = definition.expect("the definition");
    let applied = definition.as_ref().and_then(|definition| definition.value.operations.get()?.poll_interval_ms);
    let recorded = applied.map_or(30_000.0, |applied| applied.clamp(10_000.0, 600_000.0));
    let now = project_operations(ctx, context, project_id).await.expect("the operations").poll_interval_ms;
    (now - recorded) as i64
}

/// Reads the connection's tickets with the recorded selections, and compares what each was made from.
async fn read(case: &Case, ctx: &Ctx, reconciliation: &TicketReconciliation) -> Made {
    let selections = case.state.array("selections").unwrap_or_default();
    let mut differences = Vec::new();
    let mut is_selected = false;
    let mut is_sent = false;
    let pick = |pending: &Pending| {
        is_selected = true;
        let Some(selection) = selections.first() else { return Vec::new() };
        let identifiers = pending.identifiers.iter().map(|(id, identifier)| (id.as_str(), identifier));
        let given = obj! { "ids" => &*pending.ids, "identifiers" => identifiers.collect::<Object>() };
        let wanted = canonical(selection.member("pending"));
        differences.extend(difference("pending tickets", &canonical(&given.into()), &wanted));
        records::string_list(selection.member("ids"))
    };
    let read = reconciliation.read(ctx, &case.arg("connectionId"), pick, case.until(), || is_sent = true).await;
    let count = |is_done: bool| usize::from(is_done).to_string();
    differences.extend(difference("selections", &count(is_selected), &selections.len().to_string()));
    // A caller that did not ask when the read was sent was recorded with none.
    if case.args.member("sending").truthy() {
        let sent = case.state.number("sent").unwrap_or_default() as usize;
        differences.extend(difference("announced reads", &count(is_sent), &sent.to_string()));
    }
    let wanted = case.result.as_object().map(|read| {
        let of = |key: &str| read.member("connection").member(key).clone();
        read.clone().with("connection", obj! { "id" => of("id"), "revision" => of("revision") })
    });
    let result = read.map(|read| Value::or_null(read.as_ref().map(read_object)));
    Made { result, wanted: Value::or_null(wanted), differences }
}

/// A recorded read as the reconciliation applies it.
pub fn read_of(read: &Value) -> TicketRead {
    TicketRead {
        connection: cstore::decode(read.member("connection").to_json().as_bytes()).expect("a connection"),
        ids: records::string_list(read.member("ids")),
        events: recorded_events(read.member("events")),
        started_at: read.member("startedAt").as_number().unwrap_or_default() as i64,
    }
}

/// A read as it was recorded, its connection by id and revision.
fn read_object(read: &TicketRead) -> Object {
    let events = read.events.iter().map(|event| {
        let mut object = obj! {
            "objectId" => &event.object_id,
            "revision" => &event.revision,
            "occurredAt" => event.occurred_at,
            "kind" => event.kind.as_str(),
            "title" => &event.title,
            "body" => &event.body,
            "url" => Value::or_null(event.url.as_ref()),
        };
        if let Some(ticket) = &event.ticket {
            object.set(
                "ticket",
                obj! {
                    "identifier" => Value::or_null(ticket.identifier.as_ref()),
                    "state" => Value::or_null(ticket.state.as_ref()),
                    "labels" => &*ticket.labels,
                    "priority" => Value::or_null(ticket.priority),
                    "createdAt" => Value::or_null(ticket.created_at),
                },
            );
        }
        object
    });
    obj! {
        "connection" => obj! { "id" => &read.connection.id, "revision" => read.connection.revision },
        "ids" => &*read.ids,
        "events" => events.collect::<Value>(),
        "startedAt" => read.started_at,
    }
}
