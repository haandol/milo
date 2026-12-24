package ticket

import (
	"slices"

	cstore "github.com/haandol/milo/server/internal/contract/store"
	"github.com/haandol/milo/server/internal/domain"
)

// TrackerStates are the provider states a factory definition names for Milo's ticket stages.
type TrackerStates = cstore.ProfileFactoryTrackerStates

// stageState returns the provider state the definition names for the stage, if it names one.
func stageState(states *TrackerStates, stage cstore.TicketStatusRecordStage) *string {
	if states == nil {
		return nil
	}
	switch stage {
	case cstore.TicketStatusRecordStageStarted:
		return states.Started
	case cstore.TicketStatusRecordStageReview:
		return states.Review
	case cstore.TicketStatusRecordStageDone:
		return states.Done
	case cstore.TicketReviewed:
		return states.TicketReviewed
	}
	return nil
}

// WrittenByMilo reports whether a ticket's current state is the one Milo's own last transition wrote. A
// transition still being settled also counts once the ticket reads back in its target: the state the factory
// definition names for its stage, or one its attempts were sent towards, however late the attempt landed. So an
// answer Milo lost does not turn its own transition into a person's change. Names are compared trimmed and
// without case, and a blank name matches nothing.
func WrittenByMilo(state *string, status *cstore.TicketStatusRecord, states *TrackerStates) bool {
	if state == nil || status == nil {
		return false
	}
	same := func(name *string) bool {
		if name == nil {
			return false
		}
		normal := domain.NormalizeName(*name)
		return normal != "" && normal == domain.NormalizeName(*state)
	}
	if written, ok := status.WrittenState.Get(); ok && same(&written) {
		return true
	}
	writing, ok := status.Writing.Get()
	if !ok {
		return false
	}
	return same(stageState(states, writing.Stage)) ||
		slices.ContainsFunc(writing.Targets, func(target string) bool { return same(&target) })
}
