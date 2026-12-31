//! When each project's next tick is due, and which ticks a scheduled pass runs.

use std::collections::HashSet;

use control::{LANDING_WAIT, PassOptions, ProjectTicks, ScheduledTick, Status};
use control_testkit::{World, on_paused_clock, recorded, text_at};
use futures::FutureExt;
use store::Kind;

const EVERY_MINUTE: f64 = 60_000.0;
const EVERY_90_SECONDS: f64 = 90_000.0;

/// A world with one project, which its clock ticked never.
async fn one_project() -> Option<(World, String)> {
    let case = recorded().case("records the gauges once a scheduled pass, and a run end as progress");
    let world = World::at(case.call("dispatchPass", 0), |all| all).await?;
    let project = text_at(&world.one(Kind::Projects, |_| true).await, "id");
    Some((world, project))
}

/// Runs the pass the schedule starts now, which hands the jobs it leaves to a pass that nothing starts.
async fn pass(world: &World) -> Status {
    let options = PassOptions {
        scheduled_at: Some(world.clock.now()),
        announce: Some(std::sync::Arc::new(|_| async { Ok(()) }.boxed())),
        ..PassOptions::default()
    };
    world.pass(options).await.unwrap()
}

#[test]
fn a_tick_schedules_the_next_an_interval_after_the_instant_it_counts_for() {
    on_paused_clock(async || {
        let Some(world) = World::new(1_800_000_000_000, |all| all).await else { return };
        let (ctx, context, ticks) = (&world.ctx, &*world.services.context, ProjectTicks::default());
        // A project that was never ticked is due at once, by the polling interval in effect now.
        let at_once = ScheduledTick { due: f64::NEG_INFINITY, interval_ms: EVERY_MINUTE };
        assert_eq!(ticks.next(ctx, context, "project-1").await.unwrap(), at_once);
        for at in [1_000, 61_000, 180_000] {
            ticks.ticked(ctx, context, &HashSet::from(["project-1".to_owned()]), at).await.unwrap();
            let next = ScheduledTick { due: at as f64 + EVERY_MINUTE, interval_ms: EVERY_MINUTE };
            assert_eq!(ticks.next(ctx, context, "project-1").await.unwrap(), next, "ticked for {at}");
        }
        assert_eq!(ProjectTicks::default().next(ctx, context, "project-1").await.unwrap(), at_once);
    });
}

/// A project polled every 90 seconds so ticks at the scheduled minute before each of its ticks comes due, and never later
/// than its interval after the last one.
#[test]
fn the_projects_due_are_those_whose_tick_comes_before_the_next_scheduled_pass() {
    on_paused_clock(async || {
        let Some((world, project)) = one_project().await else { return };
        let ticks = ProjectTicks::default();
        let is_due = async |next_pass| {
            ticks.due(&world.ctx, &world.services.context, next_pass).await.unwrap().contains(&project)
        };
        assert!(is_due(60_000).await, "never ticked");
        ticks.schedule(&project, ScheduledTick { due: 90_000.0, interval_ms: EVERY_90_SECONDS });
        assert!(!is_due(90_000).await, "due at the next pass's instant");
        assert!(is_due(120_000).await, "due before the next pass's instant");
    });
}

#[test]
fn an_idle_scheduled_pass_ends_at_once() {
    on_paused_clock(async || {
        let start = 1_800_000_000_000;
        let Some(world) = World::new(start, |all| all).await else { return };
        assert_eq!(pass(&world).await, Status::Dispatched);
        assert_eq!(world.clock.now(), start);
    });
}

/// It counts for the pass's instant, and the pass does not stay awake until it comes due.
#[test]
fn a_tick_due_before_the_next_scheduled_pass_runs_at_once() {
    on_paused_clock(async || {
        let Some((world, project)) = one_project().await else { return };
        let start = world.clock.now();
        let tick = ScheduledTick { due: start as f64 + 30_000.0, interval_ms: EVERY_90_SECONDS };
        let ticks = world.application().project_ticks;
        ticks.schedule(&project, tick);
        assert_eq!(pass(&world).await, Status::Dispatched);
        // Only what the tick started beside itself is waited for.
        assert!(world.clock.now() - start <= LANDING_WAIT.as_millis() as i64);
        let next = ticks.next(&world.ctx, &world.services.context, &project).await.unwrap();
        assert_eq!(next.due, start as f64 + EVERY_MINUTE);
    });
}
