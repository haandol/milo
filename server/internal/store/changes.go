package store

import (
	"context"
	"sync"
)

// Changes are the kinds of documents written through a context (see WithChanges): what a request changed, so the
// API announces only a change the control loop reacts to.
type Changes struct {
	mu    sync.Mutex
	kinds map[Kind]bool
}

type changesKey struct{}

// WithChanges returns a context whose document writes (Put) are recorded in the Changes it returns, each once it
// was written in its transaction. A write whose transaction then fails stays recorded: the caller reads Changes
// after a success.
func WithChanges(ctx context.Context) (context.Context, *Changes) {
	changes := &Changes{kinds: map[Kind]bool{}}
	return context.WithValue(ctx, changesKey{}, changes), changes
}

// Wrote reports whether a document of a kind that matches was written.
func (c *Changes) Wrote(matches func(kind Kind) bool) bool {
	c.mu.Lock()
	defer c.mu.Unlock()
	for kind := range c.kinds {
		if matches(kind) {
			return true
		}
	}
	return false
}

func noteChange(ctx context.Context, kind Kind) {
	if changes, _ := ctx.Value(changesKey{}).(*Changes); changes != nil {
		changes.mu.Lock()
		changes.kinds[kind] = true
		changes.mu.Unlock()
	}
}
