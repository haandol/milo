//! The texts people read, what a run's record says of its state, and the request a benchmark replay renders.

use std::sync::Arc;

use base::Error;
use cruntime::RuntimeOutput;
use cstore::{RunKind, RunStatus, WorkRequest, WorkRequestState};
use ctx::Ctx;
use domain::{Code, code_of, run_ended};
use jsjson::{Value, obj};
use liquid::TemplateError;
use platform::{Context, Dependencies, StateStore};
use ports::ModelCallRound;
use runs_results::SCOPE_REVIEW;
use storetest::Table;

use crate::fixtures::{cases, edited_run, read_run, recorded, seed};
use crate::support::*;
use crate::{MAX_TIMER_MS, is_active};

fn context(store: Arc<dyn StateStore>) -> Context {
    let clock = Arc::new(|| recorded("now").as_number().expect("the recorded time") as i64);
    Context::new(Dependencies { clock, ..Dependencies::new(store) }).expect("a context")
}

fn request() -> WorkRequest {
    jsjson::from_value(recorded("request").clone()).expect("a request")
}

#[test]
fn a_status_is_active_or_ended_as_recorded() {
    let constants = recorded("constants");
    for status in RunStatus::ALL {
        let is_among = |name: &str| items(constants.member(name)).contains(&status.as_str().into());
        assert_eq!(is_active(*status), is_among("ACTIVE_STATUSES"), "{status}");
        assert_eq!(run_ended(*status), is_among("ENDED_STATUSES"), "{status}");
    }
}

#[test]
fn the_shared_texts_and_timings_are_as_recorded() {
    let constants = recorded("constants");
    let ours: [(&str, Value); 12] = [
        ("MAX_TIMER_MS", MAX_TIMER_MS.into()),
        ("STEP_CHECK_MS", (STEP_CHECK_MS as f64).into()),
        ("INTERRUPTED_ROUND", INTERRUPTED_ROUND.into()),
        ("UNACCEPTED_ROUND", UNACCEPTED_ROUND.into()),
        ("SCOPE_REVIEW", SCOPE_REVIEW.into()),
        ("ISOLATION_ROUND", ISOLATION_ROUND.into()),
        ("MODEL_OUTPUT_REJECTED_REASON", MODEL_OUTPUT_REJECTED_REASON.into()),
        ("ISOLATION_REASON", ISOLATION_REASON.into()),
        ("ENDED_REASON", ENDED_REASON.into()),
        ("HELD_REASON", HELD_REASON.into()),
        ("TEMPLATE_REASON_parse", template_reason(TemplateError::Parse).into()),
        ("TEMPLATE_REASON_render", template_reason(TemplateError::Render).into()),
    ];
    for (name, ours) in ours {
        assert_eq!(ours, *constants.member(name), "{name}");
    }
}

#[test]
fn a_run_is_judged_by_its_record_as_recorded() {
    let now = recorded("now").as_number().unwrap();
    let request = request();
    let request_in = |state| WorkRequest { state, ..request.clone() };
    let (ready, cancelled) = (request_in(WorkRequestState::Ready), request_in(WorkRequestState::Cancelled));
    for case in cases("predicates") {
        let run = read_run(&edited_run(case));
        let ours = obj! {
            "name" => case.text("name"),
            "edit" => case.member("edit"),
            "attachable" => Value::or_null(attachable(&run)),
            "occupiesSlot" => occupies_slot(&run),
            "requeued" => is_requeued(&run),
            "modifyingPullTask" => modifies_pull(run.kind),
            "knownUsage" => has_known_usage(&run),
            "stopSince" => stop_since(&run, now),
            "heldStop" => obj! {
                "none" => stopped_held(&run, None, true),
                "ready" => stopped_held(&run, Some(&ready), true),
                "cancelled" => stopped_held(&run, Some(&cancelled), true),
                "inactive" => stopped_held(&run, Some(&ready), false),
            },
        };
        assert_eq!(ours.to_json(), case.to_json());
    }
}

/// A recorded rendering without its ticket's url: the record contract has no such member, and a stored record is read
/// without the members its contract does not know, so the request a replay renders from it has none.
fn without_ticket_url(result: &Value) -> Value {
    let mut result = result.clone();
    if let Value::Object(rendered) = &mut result
        && let Some(ticket) = rendered.object_mut("ticket")
    {
        ticket.delete("url");
    }
    result
}

/// A benchmark replay renders its work template over its case's request as the comparison read it.
#[tokio::test]
async fn a_replay_renders_its_case_request() {
    let Some(table) = Table::create().await else { return };
    // The recorded benchmark holds only the members a replay reads.
    seed(&table, "benchmarks", recorded("benchmark").as_object().unwrap()).await;
    let context = context(apitest::store(&table));
    for case in cases("replays") {
        let replayed = replayed_request(&Ctx::background(), &context, &edited_run(case)).await;
        let failure = replayed.as_ref().err().map(|failure| code_of(failure).as_str());
        assert_eq!(Value::or_null(failure).to_json(), case.member("failure").to_json(), "{case:?}");
        let result = Value::or_null(replayed.ok().flatten());
        assert_eq!(result.to_json(), without_ticket_url(case.member("result")).to_json(), "{case:?}");
    }
}

#[test]
fn a_new_conductor_is_unconfirmed_and_has_an_identity_of_its_own() {
    let now = recorded("now").as_number().unwrap();
    let (first, second) = (new_conductor(now).unwrap(), new_conductor(now).unwrap());
    assert_eq!(first.text("id").len(), 36);
    assert_ne!(first.text("id"), second.text("id"));
    assert_eq!(
        first.with("id", "x").to_json(),
        r#"{"id":"x","since":1900000000000,"confirmed":false,"step":null}"#
    );
}

#[test]
fn a_collected_round_is_kept_with_its_run() {
    let collecting = Collecting::default();
    let round = |work_id: &str| ModelCallRound::of(work_id, &RuntimeOutput::default(), false);
    let report = collecting.reporter();
    report(round("w1"), Some("run-1"));
    report(round("w2"), None);
    let collected = [
        CollectedRound { run_id: Some("run-1".to_owned()), round: round("w1") },
        CollectedRound { run_id: None, round: round("w2") },
    ];
    assert_eq!(collecting.take(), collected);
    assert_eq!(collecting.take(), []);
}

/// A request split into subtasks does no code work of its own.
#[tokio::test]
async fn split_work_is_refused_and_other_work_passes() {
    let Some(table) = Table::create().await else { return };
    seed(&table, "requests", recorded("request").as_object().unwrap()).await;
    let context = context(apitest::store(&table));
    let refusal = async |request: &WorkRequest| {
        refuse_by_decomposition(&Ctx::background(), &context, request, RunKind::Change, false).await
    };
    let request = request();
    refusal(&request).await.unwrap();
    let split = WorkRequest { state: WorkRequestState::Split, ..request };
    assert_eq!(code_of(&refusal(&split).await.unwrap_err()), Code::NotReady);
}

#[test]
fn a_retry_and_a_stop_are_found_in_a_failure() {
    let retry = InfrastructureRetry { code: Code::NotReady, active_ms: 5.0, rounds: 1.0, is_window: false };
    let failure = Error::from(retry);
    assert_eq!(failure.to_string(), "infrastructure_retry");
    assert_eq!(failure.find::<InfrastructureRetry>(), Some(&retry));
    let stop = Error::from(Stop { since: 7.0 });
    assert_eq!(stop.find::<Stop>(), Some(&Stop { since: 7.0 }));
}
