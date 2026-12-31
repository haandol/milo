//! Every recorded call of the intake, the ticket write-back, the ticket wait and the ticket's view, made again.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use async_trait::async_trait;
use base::Result;
use cstore::{Pull, Run, TicketReview, WorkRequest, WorkRequestState};
use ctx::Ctx;
use domain::Code;
use jsjson::{Object, Value, obj};
use platform::{Dependencies, StateStore};
use replaytest::{HookCalls, Records};
use store::{Boxed, Kind, Transactions};
use storetest::Table;
use tickets::{
    Children, Intake, Removals, TicketReviewState, TicketView, TicketWriteBack, view_ticket, waits_for_ticket,
};

use crate::recording::{Case, SERVICES, World, difference};
use crate::tracker::{canonical, event_of};

#[tokio::test(flavor = "multi_thread")]
async fn every_call_answers_and_writes_as_recorded() {
    let differences = SERVICES.replay(replay).await;
    assert!(differences.is_empty(), "{} differences\n{}", differences.len(), differences.join("\n"));
}

async fn replay(table: Arc<Table>, case: &'static Case) -> Vec<String> {
    match &*case.call {
        // Milo receives no webhook delivery any more.
        "webhook" => Vec::new(),
        "ticketView" => view_difference(case).into_iter().collect(),
        _ => call_differences(table, &under_the_current_contract(case)).await,
    }
}

/// The case with the outcome of today's contract where a decision changed the recorded one.
fn under_the_current_contract(case: &Case) -> Case {
    let mut case = case.clone();
    let has_webhook_secret = || case.args.member("raw").as_object().is_some_and(|raw| raw.has("webhookSecret"));
    if case.call == "create" && has_webhook_secret() {
        // A new connection takes no webhook secret any more: it is refused and nothing is stored.
        case.failure = Some(Code::InvalidInput.to_string());
        case.after = case.before;
        case.audits.clear();
    }
    case
}

/// Fails the first transaction as one that lost against another writer.
struct LosesFirst {
    store: Arc<dyn StateStore>,
    has_lost: AtomicBool,
}

impl StateStore for LosesFirst {
    fn inner(&self) -> &dyn StateStore {
        &*self.store
    }
}

impl Transactions for LosesFirst {
    fn atomic_dyn<'a>(
        &'a self,
        ctx: &'a Ctx,
        operation: &'a (dyn Fn(Ctx) -> Boxed<'a, Result<()>> + Send + Sync),
    ) -> Boxed<'a, Result<()>> {
        if self.has_lost.swap(true, Ordering::SeqCst) {
            self.store.atomic_dyn(ctx, operation)
        } else {
            Box::pin(async { Err(Code::Conflict.into()) })
        }
    }
}

/// Notes the tickets reported removed.
struct NotedRemovals(HookCalls);

#[async_trait]
impl Removals for NotedRemovals {
    async fn removed(&self, _: &Ctx, connection_id: &str, object_id: &str) -> Result<()> {
        self.0.note("onRemoved", &format!("{connection_id} {object_id}"));
        Ok(())
    }
}

async fn call_differences(table: Arc<Table>, case: &Case) -> Vec<String> {
    let configure = |mut all: Dependencies| {
        if case.conflict_first {
            all.store = Arc::new(LosesFirst { store: all.store, has_lost: AtomicBool::new(false) });
        }
        all
    };
    let world = World::on(table, &SERVICES, case, configure).await;
    let hooks = HookCalls::default();
    let intake = Intake::new(world.context.clone(), Some(Arc::new(NotedRemovals(hooks.clone()))));
    let Some(result) = call(case, &world, &intake).await else {
        // An event of another shape than the contract's was refused; it cannot even be given to the intake now.
        return if case.failure.is_none() {
            vec!["an event of another shape was taken".to_owned()]
        } else {
            Vec::new()
        };
    };
    let mut differences: Vec<String> = case.outcome_difference(&result).into_iter().collect();
    differences.extend(world.tracker.differences());
    differences.extend(difference("hooks", &hooks.all().join("\n"), &case.hooks().join("\n")));
    let (records, answer) = expected(case);
    let (ids, records) = world.compared_with(&records).await;
    differences.extend(records);
    if let (Ok(result), None) = (&result, &case.failure) {
        differences.extend(difference("answer", &ids.applied(&result.to_json()), &answer.to_json()));
    }
    differences.extend(world.audit_difference(&ids, &case.audits).await);
    if let (Ok(connection), "create") = (&result, &*case.call) {
        differences.extend(sealed_credential_difference(case, &world, connection).await);
    }
    differences
}

/// Makes the recorded call; None when its event cannot be one of the tracker port.
async fn call(case: &Case, world: &World, intake: &Intake) -> Option<Result<Value>> {
    let ctx = &world.ctx;
    let [actor_id, project_id, id] = ["actor", "projectId", "id"].map(|key| case.arg(key));
    let count = |read: Result<usize>| read.map(|count| (count as i64).into());
    Some(match &*case.call {
        "create" => {
            let created = intake.create(ctx, &actor_id, &project_id, case.args.member("raw")).await;
            created.map(|connection| connection.object().clone().into())
        }
        "writeBack" => {
            let input = case.args.member("input");
            let enabled = input.member("enabled").as_bool().unwrap_or_default();
            let revision = input.member("revision").as_number().unwrap_or_default();
            let written = intake.write_back(ctx, &actor_id, &project_id, &id, enabled, revision).await;
            written.map(|connection| connection.object().clone().into())
        }
        "poll" => count(intake.poll(ctx, &actor_id, &id, case.until(), None).await),
        "pollScheduled" => count(intake.poll_scheduled(ctx, &id, case.until(), None).await),
        "receive" => {
            let event = event_of(case.args.member("event"))?;
            let received = intake.receive(ctx, &case.arg("connectionId"), &event).await;
            received.map(|request| Value::or_null(request.map(|request| request.object().clone())))
        }
        "reconcile" => {
            let write_back = TicketWriteBack::new(world.context.clone());
            write_back.reconcile(ctx, &project_id, case.until()).await.map(|()| Value::Null)
        }
        "waitsForTicket" => {
            let request = case.args.member("request").to_json();
            let request: WorkRequest = cstore::decode(request.as_bytes()).expect("the request");
            waits_for_ticket(ctx, &*world.context.store, &request).await.map(Value::from)
        }
        other => panic!("an unknown call: {other}"),
    })
}

/// What the call leaves and answers today.
///
/// An alarm that fired while its latest request had not ended once started its next revision. Now no request starts, the
/// intake answers none, and the receipt names the open request instead.
fn expected(case: &Case) -> (Records, Value) {
    let (records, answer) = (SERVICES.records(case.after), case.result.clone());
    let is_alarm = case.args.member("event").member("kind").as_js().is_some_and(|kind| kind == "alarm");
    if case.call != "receive" || case.failure.is_some() || !is_alarm {
        return (records, answer);
    }
    let before = SERVICES.records(case.before);
    let request = |json: &str| cstore::decode::<WorkRequest>(json.as_bytes()).expect("a recorded request");
    let started = records.of(Kind::Requests).find(|(id, _)| before.json(Kind::Requests, id).is_none());
    let Some(started) = started.map(|(_, json)| request(json)) else { return (records, answer) };
    let previous = started.predecessor_id.as_deref().and_then(|id| before.json(Kind::Requests, id)).map(request);
    let ended = [WorkRequestState::Cancelled, WorkRequestState::NoChange, WorkRequestState::Done];
    let Some(open) = previous.filter(|previous| !ended.contains(&previous.state)) else { return (records, answer) };
    let named = |id: &str| format!(r#""requestId":"{id}""#);
    let mut today = Records::default();
    for kind in records.kinds() {
        for (id, json) in records.of(kind).filter(|(id, _)| *id != started.id) {
            let is_new_receipt = kind == Kind::EventReceipts && before.json(kind, id).is_none();
            let json =
                if is_new_receipt { json.replace(&named(&started.id), &named(&open.id)) } else { json.to_owned() };
            today.insert(kind, id.to_owned(), json);
        }
    }
    (today, Value::Null)
}

/// The credential of a created connection is sealed under the id its record names.
async fn sealed_credential_difference(case: &Case, world: &World, connection: &Value) -> Option<String> {
    let id = |connection: &Value| connection.member("credentialId").as_js().map(|id| id.to_string());
    let recorded = SERVICES.secret(&id(&case.result)?)?;
    let sealed = world.store.secret(&world.ctx, &recorded.project_id, &id(connection)?).await;
    let is_theirs = sealed.is_ok_and(|sealed| sealed == recorded.credential);
    (!is_theirs).then(|| "the created connection's credential is another one".to_owned())
}

/// How the view of the recorded records differs from the recorded view.
fn view_difference(case: &Case) -> Option<String> {
    fn listed<T: cstore::Document>(case: &Case, kind: Kind) -> Vec<T> {
        let records = SERVICES.listed(case.before, kind).into_iter();
        records.map(|record| cstore::decode(record.to_json().as_bytes()).expect("a record")).collect()
    }
    let requests: Vec<WorkRequest> = listed(case, Kind::Requests);
    let runs: Vec<Run> = listed(case, Kind::Runs);
    let pulls: Vec<Pull> = listed(case, Kind::Pulls);
    let args = case.args.as_array().expect("the arguments");
    let children = args.first().and_then(Value::as_object).map(|children| {
        let count = |key: &str| children.number(key).unwrap_or_default() as usize;
        Children { finished: count("finished"), total: count("total") }
    });
    let nothing = Object::new();
    let state = args.get(1).and_then(Value::as_object).unwrap_or(&nothing);
    let review = state.object("review").map(|review| review.to_json());
    let review = review.map(|review| cstore::decode::<TicketReview>(review.as_bytes()).expect("the review"));
    let [seal, payload] = ["seal", "payload"].map(|key| state.string(key).map(|text| text.to_string()));
    let is = |key: &str| state.bool(key).unwrap_or_default();
    let state = TicketReviewState {
        needed: is("needed"),
        review: review.as_ref(),
        seal: seal.as_deref(),
        payload: payload.as_deref(),
        failed: is("failed"),
        labelled: is("labelled"),
        unapplied: is("unapplied"),
        questions: records::string_list(state.member("questions")),
        awaits_model: false,
    };
    let view = view_ticket(
        &requests.iter().collect::<Vec<_>>(),
        &runs.iter().collect::<Vec<_>>(),
        &pulls.iter().collect::<Vec<_>>(),
        children,
        &state,
        false,
    );
    difference("view", &canonical(&Value::or_null(view.as_ref().map(view_object))), &canonical(&case.result))
}

fn view_object(view: &TicketView) -> Object {
    let review = view.ticket_review.as_ref().map(|review| {
        obj! {
            "digest" => &review.digest,
            "status" => review.status.as_str(),
            "section" => &review.section,
            "labelConfirmed" => review.label_confirmed,
        }
    });
    obj! {
        "stage" => Value::or_null(view.stage.map(|stage| stage.as_str())),
        "lines" => view.lines.iter().collect::<Value>(),
        "ticketReview" => Value::or_null(review),
    }
}
