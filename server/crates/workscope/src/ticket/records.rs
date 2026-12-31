pub use cstore::ProfileFactoryTrackerStates as TrackerStates;
use cstore::{TicketStatusRecord, TicketStatusRecordStage};
use domain::normalize_name;

/// The provider state the factory definition names for the stage.
fn stage_state(states: &TrackerStates, stage: TicketStatusRecordStage) -> Option<&str> {
    match stage {
        TicketStatusRecordStage::Started => &states.started,
        TicketStatusRecordStage::Review => &states.review,
        TicketStatusRecordStage::Done => &states.done,
        TicketStatusRecordStage::TicketReviewed => &states.ticket_reviewed,
    }
    .as_deref()
}

/// Whether a ticket's current state is the one Milo's own last transition wrote. A transition still being settled also
/// counts once the ticket reads back in its target: the state the factory definition names for its stage, or one its
/// attempts were sent towards, however late the attempt landed. So an answer Milo lost does not turn its own transition
/// into a person's change. A blank name matches nothing.
pub fn written_by_milo(
    state: Option<&str>,
    status: Option<&TicketStatusRecord>,
    states: Option<&TrackerStates>,
) -> bool {
    let (Some(state), Some(status)) = (state, status) else { return false };
    let state = normalize_name(state);
    if state.is_empty() {
        return false;
    }
    let is_current = |name: &str| normalize_name(name) == state;
    status.written_state.get().is_some_and(|written| is_current(written))
        || status.writing.get().is_some_and(|writing| {
            states.and_then(|states| stage_state(states, writing.stage)).is_some_and(is_current)
                || writing.targets.iter().flatten().any(|target| is_current(target))
        })
}
