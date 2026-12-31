//! The recorded calls as the evolutions' tests make them again.

use std::sync::{Arc, LazyLock};

use loop_evolutions::Evolutions;
use replaytest::{Case, World};

use crate::recorded_calls::{Recording, Taken};
use crate::review_rules::evolution_ports;
use crate::runs::RecordedHooks;

pub static RECORDING: LazyLock<Recording> = LazyLock::new(|| Recording::read(|json| json));

/// The evolutions of the recorded call's world, and the runs service they call.
pub fn evolutions_of(case: &Case, world: &World) -> (Evolutions, Arc<RecordedHooks>) {
    let Taken { hook_calls, uuids } = RECORDING.taken(case);
    let runs = Arc::new(RecordedHooks::new(hook_calls, world.store.clone()));
    let ports = evolution_ports(&world.context, runs.clone(), uuids);
    (Evolutions::new(world.context.clone(), ports), runs)
}
