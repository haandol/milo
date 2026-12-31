//! What the loop does where a recorded call is changed: another processing mode, role, lease or source version.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use base::{Result, err};
use control_loop::LoopIntake;
use ctx::Ctx;
use domain::Code;
use replaytest::Records;
use store::Kind;
use tokio::sync::Barrier;
use tokio::time::timeout;

use crate::recording::{Call, RECORDING};
use crate::world::{World, edit};

/// The pass that withdraws the provider merge queue Milo started for a pull request whose delivering run was stopped, and
/// that pull request.
fn queued_merge() -> (&'static Call, String) {
    let test = "cancels the provider queue Milo started and merges nothing new once the delivering run is stopped";
    let call = RECORDING.find(test, "pass");
    let withdrawn = call.services.iter().find(|service| service.name() == "automation.cancelQueued");
    let args = withdrawn.and_then(|service| service.args.as_array()).expect("a withdrawn merge");
    (call, args[2].as_js().expect("its pull request").lossy().into_owned())
}

/// Nothing is merged or landed, whatever the change's request and judgment show.
#[tokio::test]
async fn a_queued_merge_outside_apply_mode_is_withdrawn_before_tier_processing() {
    let (call, pull_id) = queued_merge();
    let world = World::start(call, |records| {
        edit(records, Kind::Projects, |project| {
            project.set("reviewMode", "display");
        });
        edit(records, Kind::Runs, |run| {
            run.set("cancelRequested", false);
        });
    });
    let Some(world) = world.await else { return };
    world.call(call).await.expect("a pass");
    assert_eq!(
        world.calls_on(&pull_id),
        [
            "automation.reconciler",
            "delivery.refresh",
            "automation.cancelQueued",
            "automation.classify",
            "automation.showAdministered",
        ]
    );
}

/// Nobody's authority withdraws it, and the pull request gets nothing more in that pass, neither tier processing nor a
/// merge.
#[tokio::test]
async fn a_queued_merge_that_stops_without_an_administrator_is_left_alone() {
    let (call, pull_id) = queued_merge();
    let world = World::start(call, |records| {
        edit(records, Kind::Memberships, |member| {
            if member.text("role") == "admin" {
                member.set("role", "viewer");
            }
        });
    });
    let Some(world) = world.await else { return };
    world.call(call).await.expect("a pass");
    assert_eq!(world.calls_on(&pull_id), ["automation.reconciler", "delivery.refresh"]);
    assert!(!world.called("automation.withdrawAllDisallowed"), "a duty ran without an administrator");
}

/// The pass that moves a request whose source moved to confirmation.
fn moved_source() -> &'static Call {
    let test =
        "moves the request to confirmation after the source moves and re-analyses it against the renewed baseline";
    RECORDING.find(test, "pass")
}

/// The request keeps its record, nothing is audited or admitted for it, and the pass goes on.
#[tokio::test]
async fn a_lease_lost_at_the_premise_check_changes_nothing() {
    let mut call = moved_source().clone();
    assert!(!call.own.is_empty(), "the recorded pass moves no request");
    // The checks of the branch observation hold; that of the premise check's transaction does not.
    *call.controls.last_mut().expect("a lease check") = Code::NotReady.to_string();
    let Some(world) = World::start(&call, |_| {}).await else { return };
    world.call(&call).await.expect("a pass");
    let (left, audits) = world.left().await;
    assert!(left.of(Kind::Requests).eq(RECORDING.before(&call).of(Kind::Requests)), "a request changed");
    assert!(!audits.iter().any(|entry| entry.contains(" request.")), "{audits:?}");
    assert!(!world.called("runs.enqueue"), "work was admitted");
    assert!(world.called("telemetry.snapshot"), "the pass stopped at the refused check");
}

/// Polls that end only once every connection's poll started; one connection's then fails.
struct SideBySide {
    polled: Mutex<Vec<String>>,
    started: Barrier,
    failing: String,
}

#[async_trait]
impl LoopIntake for SideBySide {
    async fn poll(&self, _: &Ctx, connection_id: &str) -> Result<()> {
        self.polled.lock().expect("the polls").push(connection_id.to_owned());
        let started = timeout(Duration::from_secs(5), self.started.wait()).await;
        started.map_err(|_| err!("polled one after another"))?;
        if connection_id == self.failing { Err(Code::ProviderUnavailable.error()) } else { Ok(()) }
    }
}

/// No tracker delays another connection's poll, and a failing poll stops neither the others nor the pass.
#[tokio::test]
async fn connections_are_polled_side_by_side() {
    let call = moved_source();
    let first = RECORDING.before(call).of(Kind::EventConnections).next().expect("a connection").0.to_owned();
    let polls = Arc::new(SideBySide { polled: Mutex::default(), started: Barrier::new(2), failing: first.clone() });
    let another = |records: &mut Records| {
        let another = records.object(Kind::EventConnections, &first).with("id", "second");
        records.insert(Kind::EventConnections, "second".to_owned(), another.to_json());
    };
    let world = World::with(call, another, |_, services| services.intake = polls.clone()).await;
    let Some(world) = world else { return };
    timeout(Duration::from_secs(60), world.call(call)).await.expect("both polls").expect("a pass");
    let mut polled = polls.polled.lock().expect("the polls").clone();
    polled.sort_unstable();
    assert_eq!(polled, [first.as_str(), "second"]);
    assert!(world.called("patternPeriods.due"), "the pass stopped at the failing poll");
}

/// A changed harness or a reconnected repository invalidates a baseline at its own version. A run from before that read
/// the same version, and still another one prepares it; a run since then is not repeated.
#[tokio::test]
async fn a_baseline_invalidated_at_its_own_version_is_prepared_again() {
    let test = "waits for an administrator after the repository was reconnected, even when only a Milo change is merged \
                afterwards";
    let call = RECORDING.find(test, "pass");
    let branch = call.ports[0].answer.member("branchSha");
    assert!(branch.truthy(), "the recorded pass observes no branch");
    for (since, is_prepared) in [(-1.0, true), (1.0, false)] {
        let world = World::start(call, |records| {
            let mut invalidated_at = 0.0;
            edit(records, Kind::Baselines, |baseline| {
                baseline.set("sourceSha", branch.clone()).set("adoptedSha", branch.clone());
                baseline.set("invalidatedBy", "harness");
                invalidated_at = baseline.number("updatedAt").expect("when it was invalidated");
            });
            edit(records, Kind::Runs, |run| {
                if run.text("kind") == "baseline" {
                    run.set("sourceSha", branch.clone()).set("createdAt", invalidated_at + since);
                }
            });
        });
        let Some(world) = world.await else { return };
        world.call(call).await.expect("a pass");
        let calls = world.calls();
        let is_preparation = |call: &&String| call.starts_with("runs.enqueue") && call.contains(r#""baseline""#);
        assert_eq!(calls.iter().find(is_preparation).is_some(), is_prepared, "a run {since} ms since: {calls:?}");
    }
}
