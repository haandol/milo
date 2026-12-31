//! The record of what the runtime's probes last reported of its tools.

use cruntime::{CODEX_VERSION, RuntimeControlOperation as Operation, RuntimeError, RuntimeProbe, TOOL_VERSION};
use domain::Code;
use jsjson::{Value, obj};
use ports::{CheckedReadiness, Lifecycle, Runner};
use runtime_client::{READINESS_REFRESH_MS, Reply, TransportFailure, record_readiness};
use store::Kind;
use storetest::Document;

use crate::fixture::{
    Fixture, IMAGE_REVISION, ManualClock, OTHER_REVISION, assert_code, background, change, ready_probe, review,
    work,
};

const RECORD: &str = "runtime";
const INSTALLATION: &str = "installation";

fn checked(image_revision: &str, observed_at: i64) -> CheckedReadiness {
    CheckedReadiness { readiness: ready_probe().readiness, image_revision: image_revision.to_owned(), observed_at }
}

/// The record's stored revision; 0 when there is none.
async fn revision(f: &Fixture) -> f64 {
    let stored = f.store.get(&background(), Kind::RuntimeReadiness, RECORD).await.unwrap();
    stored.and_then(|raw| raw.object()?.number("revision")).unwrap_or_default()
}

/// A probe that reports the same again within the refresh time writes nothing; a changed report, or a later one, does.
#[tokio::test]
async fn the_probe_that_guards_an_execution_records_the_readiness_it_reported() {
    let Some(f) = Fixture::new().await else { return };
    let clock = ManualClock::at(1_000);
    let runner = f.runner_at(&clock);
    let recorded = async || runner.recorded_readiness(&background()).await.unwrap();
    assert_eq!(recorded().await, None);
    runner.perform(&background(), change(), &Lifecycle::default()).await.unwrap();
    let first = recorded().await.unwrap();
    assert_eq!(first, checked(IMAGE_REVISION, 1_000));
    let tools = [&first.readiness.codex, &first.readiness.adr_writer].map(|version| version.as_deref());
    assert_eq!(tools, [Some(CODEX_VERSION), Some(TOOL_VERSION)]);

    clock.advance(1_000);
    runner.assess(&background(), review(None), &Lifecycle::default()).await.unwrap();
    assert_eq!((revision(&f).await, recorded().await), (1.0, Some(first)));

    clock.advance(READINESS_REFRESH_MS);
    runner.readiness(&background()).await.unwrap();
    let refreshed = checked(IMAGE_REVISION, 2_000 + READINESS_REFRESH_MS);
    assert_eq!((revision(&f).await, recorded().await), (2.0, Some(refreshed)));

    // A tool that went missing is recorded at once, though the work it guards is refused.
    let mut probe = ready_probe();
    probe.readiness.adr_writer = None;
    let reported = probe.readiness.clone();
    f.runtime.on(Operation::Probe, move |_, _| Ok(Reply::Probe(probe.clone())));
    clock.advance(1);
    let answer = runner.perform(&background(), work("baseline", 60_000.0), &Lifecycle::default()).await;
    assert_code(&answer, Code::ToolUnavailable);
    let last = recorded().await.unwrap();
    assert_eq!((last.readiness, last.observed_at), (reported, 2_001 + READINESS_REFRESH_MS));
}

/// A probe of another image, or one refused because the session is busy, observed nothing of the current image's tools,
/// and a failed probe observed nothing at all.
#[tokio::test]
async fn only_a_probe_of_the_current_image_is_recorded() {
    let Some(f) = Fixture::new().await else { return };
    let other = RuntimeProbe { revision: OTHER_REVISION.to_owned(), ..ready_probe() };
    let busy = RuntimeProbe { error: Some(RuntimeError::NotReady), readiness: Default::default(), ..ready_probe() };
    for probe in [other, busy] {
        f.runtime.on(Operation::Probe, move |_, _| Ok(Reply::Probe(probe.clone())));
        assert_eq!(f.runner.readiness(&background()).await.unwrap(), Default::default());
    }
    f.runtime.on(Operation::Probe, |_, _| Err(TransportFailure::uncertain(Code::ProviderUnavailable).into()));
    assert_eq!(f.runner.readiness(&background()).await.unwrap(), Default::default());
    assert_eq!(revision(&f).await, 0.0);
    // Each probe used a session of its own, which was stopped.
    let sessions: std::collections::HashSet<String> = f.runtime.stops().into_iter().collect();
    assert_eq!(sessions.len(), 3);
    assert!(sessions.iter().all(|session| session.starts_with("milo-probe-")), "{sessions:?}");

    // A record of another image is not the current image's readiness.
    record_readiness(&background(), &*f.store, &checked(OTHER_REVISION, 5)).await.unwrap();
    assert_eq!(f.runner.recorded_readiness(&background()).await.unwrap(), None);
}

/// This release writes strictly, so the record of a later one is stored as that one wrote it. Recording over it writes the
/// current contract's members only.
#[tokio::test]
async fn a_record_with_a_member_of_a_later_release_is_read() {
    let Some(f) = Fixture::new().await else { return };
    record_readiness(&background(), &*f.store, &checked(IMAGE_REVISION, 5)).await.unwrap();
    let later = obj! {
        "id" => RECORD,
        "projectId" => INSTALLATION,
        "revision" => 1,
        "createdAt" => 1,
        "updatedAt" => 1,
        "imageRevision" => IMAGE_REVISION,
        "runtime" => true,
        "codex" => CODEX_VERSION,
        "adrWriter" => Value::Null,
        "ontologyWriter" => Value::Null,
        "modelConfigured" => false,
        "observedAt" => 7,
        "laterField" => "kept",
    };
    let document = Document::new(Kind::RuntimeReadiness.as_str(), RECORD, INSTALLATION, 1, later.to_json());
    f.table.write(&[document]).await;
    let read = f.runner.recorded_readiness(&background()).await.unwrap().unwrap();
    assert_eq!((read.observed_at, read.readiness.runtime, read.readiness.model_configured), (7, true, false));
    record_readiness(&background(), &*f.store, &checked(IMAGE_REVISION, 9)).await.unwrap();
    let recorded = f.runner.recorded_readiness(&background()).await.unwrap();
    assert_eq!((revision(&f).await, recorded), (2.0, Some(checked(IMAGE_REVISION, 9))));
}
