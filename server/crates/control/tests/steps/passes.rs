//! What one dispatcher pass does and leaves: work claimed, executions ended, connections polled, and the leases it writes
//! under.

use std::sync::Arc;

use control::{BACKGROUND_LEASE, CONTROLLER_LEASE, ORPHAN_AGE_MS, PassOptions, Status};
use control_testkit::{Dispatch, Gate, Started, World, assert_holds, on_paused_clock, recorded, text_at};
use jsjson::Value;
use platform::hash_text;
use store::Kind;

use crate::change::{Change, one_tick};
use crate::loop_work::LoopWork;

/// A pass without an instant to hand over by, which waits for nothing beside its ticks.
fn without_budget() -> PassOptions {
    PassOptions { budget_ms: 0, ..PassOptions::default() }
}

#[test]
fn a_pass_claims_queued_work_for_a_new_conductor_and_leaves_no_lease() {
    on_paused_clock(async || {
        let test = "the dispatcher pass > claims queued work for a new conductor";
        let Some(change) = Change::queued(test).await else { return };
        change.pass(one_tick()).await;
        let run = change.record().await;
        assert_holds(&run, &[("status", "running".into()), ("conductor.confirmed", true.into())]);
        let conductor = text_at(&run, "conductor.id");
        assert_eq!(change.conductors.started(), [Started { run_id: change.run.clone(), conductor }]);
        assert_eq!(change.leases.held(CONTROLLER_LEASE), None);
        assert!(!change.leases.has_guard());
    });
}

#[test]
fn a_pass_stands_by_while_another_holds_the_lease_longer_than_it_waits() {
    on_paused_clock(async || {
        let test = "the dispatcher pass > stands by while another pass holds the lease";
        let Some(change) = Change::queued(test).await else { return };
        change.leases.give(CONTROLLER_LEASE, "another pass", change.clock.now() + 60_000);
        let status = change.world.pass(PassOptions { lease_wait_ms: 0, ..without_budget() }).await;
        assert_eq!(status.unwrap(), Status::Standby);
        assert_eq!(text_at(&change.record().await, "status"), "queued");
        assert_eq!(change.conductors.started(), []);
    });
}

#[test]
fn a_pass_ends_the_executions_no_work_follows_but_the_one_a_step_left_running() {
    on_paused_clock(async || {
        let test = "the dispatcher pass > ends executions that no running work follows";
        let Some(change) = Change::queued(test).await else { return };
        change.runner.hold();
        let conductor = change.claimed().await;
        change.start_round(&change.run, &conductor).await;
        change.pass(one_tick()).await;
        let sweep = change.runner.sweeps().pop().expect("a sweep");
        assert_eq!(sweep.followed, change.runner.builds());
        assert_eq!((sweep.followed.len(), sweep.older_than_ms), (1, ORPHAN_AGE_MS));
    });
}

#[test]
fn a_connection_is_polled_once_in_a_pass_and_again_once_its_interval_passed() {
    on_paused_clock(async || {
        let test = "polling shorter than the schedule > polls a connection again";
        let Some(dispatch) = Dispatch::at(test, "dispatchPass", |all| all).await else { return };
        let commit = |name| hash_text(name)[..40].to_owned();
        dispatch.provider.move_branch(&commit("base"));
        let started = dispatch.clock.now();
        dispatch.pass(without_budget()).await;
        assert_eq!(dispatch.tracker.polls(), [started]);
        assert_eq!(dispatch.clock.now(), started, "the pass waited");
        // By default the interval is the schedule's minute.
        dispatch.clock.pass(60_000).await;
        dispatch.pass(without_budget()).await;
        assert_eq!(dispatch.tracker.polls(), [started, started + 60_000]);

        // The definition of this commit makes it two.
        dispatch.provider.move_branch(&commit("slow-polling"));
        let project = text_at(&dispatch.one(Kind::Projects, |_| true).await, "id");
        let definitions = &dispatch.services.factory_definitions;
        definitions.observe(&dispatch.ctx, "admin", &project, &Default::default()).await.expect("the observation");
        dispatch.clock.pass(120_000).await;
        let first = dispatch.clock.now();
        for after in [0, 60_000, 120_000] {
            dispatch.clock.until(first + after).await;
            dispatch.pass(without_budget()).await;
            assert_eq!(dispatch.clock.now(), first + after, "the pass waited");
        }
        assert_eq!(dispatch.tracker.polls()[2..], [first, first + 120_000]);
    });
}

#[test]
fn a_pass_ends_although_a_connection_cannot_be_polled_and_records_that_with_the_connection() {
    on_paused_clock(async || {
        let case = recorded().case("polling shorter than the schedule > ends the pass when a connection cannot");
        let Some(mut world) = World::at(case.call("dispatchPass", 0), |all| all).await else { return };
        let loop_work = LoopWork::of(&mut world);
        let dispatch = Dispatch::over(world, case);
        // The administrator who owns the enabled connection was disabled.
        let connection = dispatch.one(Kind::EventConnections, |_| true).await;
        assert_holds(&connection, &[("enabled", true.into())]);
        assert!(!dispatch.user(&text_at(&connection, "ownerId")).await.enabled);

        let started = dispatch.clock.now();
        dispatch.pass(without_budget()).await;
        let took = dispatch.clock.now() - started;
        assert!(took <= 55_000, "the pass took {took} ms");
        let passes = loop_work.passes();
        assert!((1..=3).contains(&passes), "{passes} passes of the loop");
        // The tracker is never asked with a standing the owner lost.
        assert!(dispatch.tracker.polls().is_empty());
        let failed = dispatch.record(Kind::EventConnections, &text_at(&connection, "id")).await;
        assert!(!text_at(&failed, "lastError").is_empty() && failed.number("lastPolledAt").is_some());
        assert_holds(&failed, &[("cursor", Value::Null)]);
    });
}

/// The recorded test's queued change in a world whose reads of definitions wait at the gate.
async fn with_waiting_reads(test: &str) -> Option<(Change, Arc<LoopWork>, Gate)> {
    let case = recorded().case(test);
    let mut world = World::at(case.call("dispatchPass", 0), |all| all).await?;
    let (loop_work, gate) = (LoopWork::of(&mut world), Gate::closed());
    let opened = gate.clone();
    loop_work.beside.wait(move |()| {
        let gate = opened.clone();
        async move {
            gate.passed().await;
            Ok(())
        }
    });
    Some((Change::over(world, case).await, loop_work, gate))
}

#[test]
fn work_a_pass_started_beside_itself_ends_before_the_pass_does() {
    on_paused_clock(async || {
        let test = "work a pass starts beside itself > is awaited before the pass ends";
        let Some((change, loop_work, gate)) = with_waiting_reads(test).await else { return };
        let (dispatch, waited_for) = (change.dispatch.clone(), loop_work.clone());
        let pass = tokio::spawn(async move {
            Box::pin(dispatch.pass(PassOptions { budget_ms: 5_000, ..one_tick() })).await;
            waited_for.reads()
        });
        change.clock.pass(50).await;
        assert_eq!(loop_work.reads(), (1, 0));
        assert!(!pass.is_finished());
        gate.open();
        assert_eq!(pass.await.unwrap(), (1, 1));
    });
}

#[test]
fn a_tick_lets_the_controller_lease_go_and_its_work_beside_writes_under_the_background_lease_only() {
    on_paused_clock(async || {
        let test = "the leases a pass writes under > let the controller lease go";
        let Some((change, loop_work, gate)) = with_waiting_reads(test).await else { return };
        let dispatch = change.dispatch.clone();
        let pass = tokio::spawn(async move {
            Box::pin(dispatch.pass(PassOptions { budget_ms: 5_000, ..one_tick() })).await;
        });
        change.clock.pass(50).await;
        assert_eq!(loop_work.reads(), (1, 0));
        assert_eq!(text_at(&change.record().await, "status"), "running");
        assert_eq!(change.leases.held(CONTROLLER_LEASE), None);
        assert!(change.leases.held(BACKGROUND_LEASE).is_some());
        let guard = change.leases.guard().expect("a guard while work beside the tick goes on");
        guard(change.ctx.clone()).await.expect("a write under the background lease");

        change.leases.give(BACKGROUND_LEASE, "another process", change.clock.now() + 60_000);
        guard(change.ctx.clone()).await.expect_err("a write under a lease another process holds");
        gate.open();
        pass.await.unwrap();
        assert!(!change.leases.has_guard());
    });
}

#[test]
fn a_tick_starts_no_background_work_while_another_process_runs_its_own() {
    on_paused_clock(async || {
        let test = "the leases a pass writes under > leaves a tick no background work";
        let Some((change, loop_work, _)) = with_waiting_reads(test).await else { return };
        change.leases.give(BACKGROUND_LEASE, "another process", change.clock.now() + 60_000);
        change.pass(one_tick()).await;
        assert_eq!(text_at(&change.record().await, "status"), "running");
        assert_eq!(loop_work.reads(), (0, 0));
    });
}
