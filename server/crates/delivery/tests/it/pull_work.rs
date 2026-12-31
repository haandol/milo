//! What Milo leaves to people on the open pull request of a request, against `testdata/typescript-delivery.json`.

use std::collections::HashSet;
use std::sync::LazyLock;

use apitest::store;
use async_trait::async_trait;
use base::Result;
use cstore::{Run, RunKind, RunStatus, WorkRequest};
use ctx::Ctx;
use delivery::{
    HELD_PULL_WORK, PullWorkStop, REVIEWING_PULL_WORK, TicketWaits, UNADMITTED_PULL_WORK, head_key_prefix,
    pull_work_reason, pull_work_stops, stopped_or_unconfirmed,
};
use domain::{Code, code_of};
use jsjson::{Object, Value, parse};
use platform::StateStore;
use records::required;
use store::{Kind, atomic};
use storetest::Table;

static RECORDED: LazyLock<Object> = LazyLock::new(|| {
    let recording = parse(include_str!("../../testdata/typescript-delivery.json")).expect("a recording");
    recording.as_object().expect("an object of rules").clone()
});

fn objects(value: &Value) -> impl Iterator<Item = &Object> {
    value.as_array().expect("a list").iter().map(|item| item.as_object().expect("an object"))
}

fn cases(rule: &str) -> impl Iterator<Item = &'static Object> {
    objects(RECORDED.member(rule))
}

fn stops(value: &Value) -> Vec<PullWorkStop> {
    jsjson::from_value(value.clone()).expect("known stops")
}

/// Stores every record at its recorded revision.
async fn seed(ctx: &Ctx, store: &dyn StateStore, records: &[(Kind, &Object)]) {
    let written = atomic(store, ctx, |ctx| async move {
        for (kind, record) in records {
            let revision = record.number("revision").expect("a revision") as i64;
            for expected in 0..revision {
                store.put(&ctx, *kind, record.to_json().into(), expected).await?;
            }
        }
        Ok(())
    });
    written.await.expect("the recorded state");
}

/// The requests that wait for their ticket.
struct Waiting(HashSet<String>);

#[async_trait]
impl TicketWaits for Waiting {
    async fn waits_for_ticket(&self, _: &Ctx, request: &WorkRequest) -> Result<bool> {
        Ok(self.0.contains(&request.id))
    }
}

#[tokio::test]
async fn a_request_that_no_longer_stands_behind_its_change_stops_the_work_on_its_pull_request() {
    let ctx = &Ctx::background();
    let state = RECORDED.object("state").expect("the state");
    let state: Vec<(Kind, &Object)> = state
        .iter()
        .flat_map(|(kind, records)| {
            let kind = Kind::parse(&kind.lossy()).expect("a kind of record");
            objects(records).map(move |record| (kind, record))
        })
        .collect();
    for case in cases("stops") {
        let Some(table) = Table::create().await else { return };
        let store = &*store(&table);
        let requests = objects(case.member("requests")).map(|request| (Kind::Requests, request));
        seed(ctx, store, &state.iter().copied().chain(requests).collect::<Vec<_>>()).await;

        let run = required::<Run>(ctx, store, &case.text("runId")).await.expect("the run").value;
        let waits = case.object("waits").expect("the waits").iter().filter(|(_, waits)| waits.truthy());
        let waiting = Waiting(waits.map(|(request, _)| request.lossy().into_owned()).collect());
        for (draft, wanted, reason) in [(false, "stops", "reason"), (true, "draftStops", "draftReason")] {
            let found = pull_work_stops(ctx, store, &waiting, &run, draft).await.expect("the stops");
            assert_eq!(found, stops(case.member(wanted)), "{}, draft {draft}", case.text("name"));
            assert_eq!(pull_work_reason(&found), case.text(reason), "{}, draft {draft}", case.text("name"));
        }
    }
}

#[tokio::test]
async fn the_work_of_a_missing_request_is_not_found() {
    let Some(table) = Table::create().await else { return };
    let run =
        Run { request_id: Some("missing-request".to_owned()), ..Run::new(RunKind::Change, RunStatus::Completed) };
    let store = &*store(&table);
    let found = pull_work_stops(&Ctx::background(), store, &Waiting(HashSet::new()), &run, false).await;
    assert_eq!(code_of(&found.expect_err("no request")), Code::NotFound);
}

#[test]
fn the_reason_follows_the_stops() {
    for case in cases("reasons") {
        assert_eq!(pull_work_reason(&stops(case.member("stops"))), case.text("reason"), "{case:?}");
    }
    let constants = RECORDED.object("constants").expect("the constants");
    assert_eq!(HELD_PULL_WORK, constants.text("held"));
    assert_eq!(REVIEWING_PULL_WORK, constants.text("reviewing"));
    assert_eq!(UNADMITTED_PULL_WORK, constants.text("unadmitted"));
}

#[test]
fn nothing_rests_on_a_run_that_was_stopped_or_whose_end_is_unconfirmed() {
    for case in cases("unconfirmed") {
        let run = case.clone().with("kind", RunKind::Change.as_str());
        let run: Run = jsjson::from_value(run.into()).expect("a run");
        assert_eq!(Some(stopped_or_unconfirmed(&run)), case.bool("result"), "{case:?}");
    }
}

/// Receipts already written share this start, so it never changes.
#[test]
fn the_receipts_of_one_head_share_the_start_of_their_key() {
    let recorded = RECORDED.object("constants").expect("the constants").text("headKeyPrefix");
    assert_eq!(head_key_prefix("pull-1", "head-1"), recorded);
}
