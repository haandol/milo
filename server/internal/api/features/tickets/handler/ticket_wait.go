package ticketshandler

import (
	"context"

	ticketsdomain "github.com/haandol/milo/server/internal/api/features/tickets/domain"
	"github.com/haandol/milo/server/internal/api/platform"
	cstore "github.com/haandol/milo/server/internal/contract/store"
	"github.com/haandol/milo/server/internal/domain/ticket"
	"github.com/haandol/milo/server/internal/store"
)

// TicketKeepsWaiting reports whether a recorded ticket keeps its request's new work from starting under ticket
// selection: under named active states it is not active (a state Milo wrote counts as active), or it lacks a
// required label, as the next re-read would hold it. A request without a recorded ticket, such as an alarm's, is
// never judged by one. status is the ticket's status record, nil for none.
func TicketKeepsWaiting(snapshot *cstore.TicketSnapshot, settings *ticket.Tracker, status *cstore.TicketStatusRecord) bool {
	if snapshot == nil || !ticketsdomain.SelectsTickets(settings) {
		return false
	}
	var states *ticket.TrackerStates
	if settings != nil {
		states = settings.States
	}
	activity := ticket.Active
	if !ticket.WrittenByMilo(snapshot.State, status, states) {
		activity = ticket.TicketActivity(snapshot.State, settings)
	}
	return ticketsdomain.StateExcludes(activity, settings) || !ticket.Routable(snapshot.Labels, settings)
}

// Waits is the ticket wait rule (WaitsForTicket) over the context's store, as delivery, landing, review
// automation, the runs feature and the control loop read it.
type Waits struct{ Ctx *platform.Context }

// WaitsForTicket is WaitsForTicket over the context's store.
func (w Waits) WaitsForTicket(ctx context.Context, request *cstore.WorkRequest) (bool, error) {
	return WaitsForTicket(ctx, w.Ctx.Store, request)
}

// Reviews are the ticket review rules over the context, as the requests feature reads them.
type Reviews struct{ Ctx *platform.Context }

// NeedsTicketReview is NeedsTicketReview over the context.
func (r Reviews) NeedsTicketReview(request *cstore.WorkRequest) bool {
	return NeedsTicketReview(r.Ctx, request)
}

// PassedTicketReview reports whether the request's ticket has a passed review no person withdrew.
func (r Reviews) PassedTicketReview(ctx context.Context, request *cstore.WorkRequest) (bool, error) {
	review, err := PassedTicketReview(ctx, r.Ctx, request)
	return review != nil, err
}

// WaitsForTicket reports whether a request starts no new work now: it is held, it is an edit recorded while
// Milo's ticket review label gated the ticket, or the ticket an event last showed is already outside the adopted
// profile's selection, so work does not start in the time before the next re-read holds it. A subtask carries the
// ticket of the request it was split from: while that request waits for its ticket, so does every subtask split
// from it, whichever revision, including one split after the hold began.
func WaitsForTicket(ctx context.Context, s platform.StateStore, request *cstore.WorkRequest) (bool, error) {
	if _, held := request.Hold.Get(); held || isTrue(request.Unapplied) {
		return true, nil
	}
	if origin, _ := request.Origin.Get(); origin == cstore.Subtask {
		if parentID, _ := request.ParentID.Get(); parentID != "" {
			parent, err := getValue[cstore.WorkRequest](ctx, s, "requests", parentID)
			if err != nil {
				return false, err
			}
			if parent != nil && parent.State != cstore.WorkRequestStateCancelled {
				waits, err := WaitsForTicket(ctx, s, parent)
				if err != nil || waits {
					return waits, err
				}
			}
		}
	}
	snapshot, ok := request.Ticket.Get()
	if !ok {
		return false, nil
	}
	project, err := requireValue[cstore.Project](ctx, s, "projects", request.ProjectID)
	if err != nil {
		return false, err
	}
	profile, err := requireValue[cstore.Profile](ctx, s, "profiles", project.ProfileID)
	if err != nil {
		return false, err
	}
	settings := tracker(profile)
	if !ticketsdomain.SelectsTickets(settings) {
		return false, nil
	}
	status, err := getValue[cstore.TicketStatusRecord](ctx, s, "ticketStatuses", TicketStatusID(request.LogicalKey))
	if err != nil {
		return false, err
	}
	return TicketKeepsWaiting(&snapshot, settings, status), nil
}

func getValue[T any](ctx context.Context, s platform.StateStore, kind store.Kind, id string) (*T, error) {
	raw, err := s.Get(ctx, kind, id)
	if err != nil || raw == nil {
		return nil, err
	}
	return decode[T](kind, raw)
}

func requireValue[T any](ctx context.Context, s platform.StateStore, kind store.Kind, id string) (*T, error) {
	raw, err := s.Require(ctx, kind, id)
	if err != nil {
		return nil, err
	}
	return decode[T](kind, raw)
}

// ReopenMiloCausedReview is ReopenMiloCausedReview over the context.
func (r Reviews) ReopenMiloCausedReview(ctx context.Context, request *cstore.WorkRequest) (bool, error) {
	return ReopenMiloCausedReview(ctx, r.Ctx, request)
}

// MiloCausedReview is MiloCausedReview over the context.
func (r Reviews) MiloCausedReview(ctx context.Context, request *cstore.WorkRequest) (bool, error) {
	return MiloCausedReview(ctx, r.Ctx, request)
}
