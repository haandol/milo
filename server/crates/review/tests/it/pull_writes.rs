//! The writes to a pull request that Milo reads back, and why it does not merge one.

use std::collections::HashMap;

use cstore::Operation;
use delivery::PullWorkStop;
use review::{merge_stopped, unclear_merge, unsettled_tier_write};

use crate::recording::{RECORDING, TierWrite};

/// A lost tier write is read back until it is settled, and a settled one is not read again.
#[test]
fn a_tier_write_is_unsettled_as_recorded() {
    for case in &RECORDING.tier_writes {
        let operation = case.operation();
        let unsettled = unsettled_tier_write(&operation, RECORDING.now as f64);
        assert_eq!(unsettled, case.unsettled, "{}", operation.id);
    }
}

#[test]
fn a_merge_is_unclear_as_recorded() {
    let operations = RECORDING.tier_writes.iter().map(TierWrite::operation);
    let operations: HashMap<String, Operation> =
        operations.map(|operation| (operation.id.clone(), operation)).collect();
    for case in &RECORDING.merges {
        let operation = &operations[&case.operation];
        let unclear = unclear_merge(operation, &case.pull_id, case.head.as_deref());
        assert_eq!(unclear, case.unclear, "{} with {:?}", operation.id, case.head);
    }
}

#[test]
fn every_stop_has_its_recorded_reason() {
    assert_eq!(PullWorkStop::ALL.len(), RECORDING.merge_stopped.len());
    for stop in PullWorkStop::ALL {
        assert_eq!(merge_stopped(*stop), RECORDING.merge_stopped[stop.as_str()], "{stop}");
    }
}
