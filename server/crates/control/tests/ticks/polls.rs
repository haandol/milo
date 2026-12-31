//! What scheduled passes do of their own: the polls of connections, the gauges, and a tick that finds the lease taken.

use std::sync::Arc;

use control::{CONTROLLER_LEASE, SCHEDULE_MS, Status};
use control_testkit::{Dispatch, RecordingTelemetry, Schedule, on_paused_clock};
use platform::Dependencies;

use crate::longest_gap;
use crate::ticket_work::TicketWork;

#[test]
fn a_connection_is_polled_once_in_each_scheduled_pass_at_the_shortest_interval() {
    on_paused_clock(async || {
        for (interval, latency_ms) in [(10_000, 200), (10_000, 1_000), (25_000, 200), (25_000, 1_000)] {
            let test = format!(
                "at most its interval of {interval} ms after the last, when a tick takes {latency_ms} ms before its first \
                 read"
            );
            let Some(dispatch) = Dispatch::at(&test, "dispatchPass", |all| all).await else { return };
            let start = dispatch.clock.now() + 1_000;
            let scheduled =
                dispatch.schedule(Schedule { start, passes: 4, latency_ms, ..Schedule::default() }).await;
            scheduled.assert_handed_over();
            let polls = dispatch.tracker.polls();
            assert!(polls.len() >= 3 && longest_gap(&polls) <= SCHEDULE_MS, "{polls:?}");
        }
    });
}

#[test]
fn every_scheduled_pass_of_a_quiet_installation_records_the_gauges_once() {
    on_paused_clock(async || {
        for interval in [30_000, 600_000] {
            let test = format!("of a quiet installation whose project polls every {interval} ms");
            let telemetry = Arc::new(RecordingTelemetry::new());
            let recording = |all| Dependencies { telemetry: telemetry.clone(), ..all };
            // A request that waits for a person gives the gauges something to count.
            let Some(dispatch) = Dispatch::at(&test, "dispatchPass", recording).await else { return };
            let start = dispatch.clock.now();
            let scheduled =
                dispatch.schedule(Schedule { start, passes: 5, latency_ms: 200, ..Schedule::default() }).await;
            scheduled.assert_handed_over();
            assert_eq!(scheduled.ran.len(), 5);
            let points = telemetry.points("milo.factory.in_flight");
            for pass in scheduled.ran {
                let during = pass.begun as f64..=pass.ended as f64;
                assert_eq!(points.iter().filter(|point| during.contains(&point.at)).count(), 1, "{pass:?}");
            }
        }
    });
}

#[test]
fn a_tick_that_could_not_take_the_lease_stays_due_and_runs_in_the_first_pass_after_it_is_let_go() {
    on_paused_clock(async || {
        for interval in [600_000, 120_000, 30_000] {
            let test = format!(
                "its project ticks at the first scheduled pass after the lease is let go (interval {interval} ms)"
            );
            let Some(work) = TicketWork::new(&test).await else { return };
            let dispatch = &work.dispatch;
            dispatch.leases.set_latency(200);
            // The project's tick comes due again at this scheduled minute, while another tick holds the lease for longer than
            // the pass waits for it.
            let due_minute = (interval / SCHEDULE_MS).max(1);
            let blocked = work.first + due_minute * SCHEDULE_MS;
            let let_go = blocked + 35_000;
            let mut statuses = Vec::new();
            for minute in 1..=due_minute + 2 {
                dispatch.clock.until(work.first + minute * SCHEDULE_MS).await;
                if minute == due_minute {
                    dispatch.leases.give(CONTROLLER_LEASE, "another tick", let_go);
                }
                statuses.push(dispatch.scheduled_pass().await.expect("a pass that ends"));
            }
            let standbys: Vec<_> = (1..).zip(&statuses).filter(|(_, status)| **status == Status::Standby).collect();
            assert_eq!(standbys, [(due_minute, &Status::Standby)]);
            let read_at =
                work.read_instants().into_iter().find(|at| *at > blocked).expect("a read after that minute");
            assert!(read_at > let_go, "read {} ms before the lease was let go", let_go - read_at);
            // One polling interval and a minute at most after the tick before the one that could not run.
            let after_last_tick = read_at - (blocked - interval);
            assert!(
                after_last_tick <= interval + SCHEDULE_MS + 1_000,
                "read {after_last_tick} ms after the last tick"
            );
        }
    });
}
