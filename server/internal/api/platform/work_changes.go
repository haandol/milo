package platform

import (
	"context"

	"github.com/haandol/milo/server/internal/store"
)

// WorkListKind reports whether a kind is part of the canonical work list a dispatcher tick reads (see
// SnapshotStore): requests, runs, pull requests, operations, projects, event connections, control jobs and factory
// definitions. A change to one of them is what a pass reacts to.
func WorkListKind(kind store.Kind) bool { return snapshotKinds[kind] }

// TrackWorkChanges tracks the documents a request writes through ctx: it returns the request's context and, for
// once the request is answered, whether it wrote a kind of the work list (see WorkListKind), the change the API
// announces so a pass dispatches it, judges its stops and keeps its deadlines without waiting for the schedule.
// Signing in or out, a read, or a change no tick reads (a user's name, a membership) is not announced.
func TrackWorkChanges(ctx context.Context) (context.Context, func() bool) {
	ctx, changes := store.WithChanges(ctx)
	return ctx, func() bool { return changes.Wrote(WorkListKind) }
}
