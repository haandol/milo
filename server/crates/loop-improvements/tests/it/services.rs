//! The factory loop's services, composed as they were for the recorded calls.

use std::sync::{Arc, Weak};

use loop_evolutions::{ComparisonObserver, Evolutions, ImprovementDelivery};
use loop_improvements::{Improvements, PatternPeriods};
use loop_records::Runs;
use replaytest::World;

use crate::review_rules::evolution_ports;
use crate::runs::RecordedHooks;

pub struct Services {
    pub improvements: Arc<Improvements>,
    pub periods: PatternPeriods,
}

impl Services {
    /// The services over the world's context, with the other features' rules and these ports. They draw `ids` first, because
    /// digests contain them, and random ones after them.
    pub fn of(
        world: &World,
        runs: Arc<dyn Runs>,
        delivery: Arc<dyn ImprovementDelivery>,
        ids: Vec<String>,
    ) -> Services {
        let context = &world.context;
        let ports = evolution_ports(context, runs.clone(), ids);
        let benchmarks = ports.benchmarks.clone();
        let evolutions = Arc::new(Evolutions::new(context.clone(), ports));
        let improvements =
            Improvements::new(context.clone(), evolutions.clone(), benchmarks.clone(), delivery, runs);
        let improvements = Arc::new(improvements);
        let observer: Weak<dyn ComparisonObserver> = Arc::<Improvements>::downgrade(&improvements);
        benchmarks.observe(observer);
        let periods = PatternPeriods::new(context.clone(), evolutions, improvements.clone());
        Services { improvements, periods }
    }

    /// The services, which panic when they call another feature.
    pub fn alone(world: &World) -> Services {
        let hooks = Arc::new(RecordedHooks::new(Vec::new(), world.store.clone()));
        Services::of(world, hooks.clone(), hooks, Vec::new())
    }
}
