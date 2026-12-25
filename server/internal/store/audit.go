package store

import (
	"context"

	"github.com/haandol/milo/server/internal/domain"
	"github.com/haandol/milo/server/internal/store/table"
)

// maxSafeInteger is the largest integer a JavaScript number holds exactly; TypeScript readers of the audit
// sequence need it to stay below.
const maxSafeInteger = 1<<53 - 1

// AuditEntry is one recorded action of a project, in the installation's audit sequence.
type AuditEntry struct {
	Sequence int64  `json:"sequence"`
	ActorID  string `json:"actorId"`
	Action   string `json:"action"`
	TargetID string `json:"targetId"`
	At       int64  `json:"at"`
}

// Audit records an action in the transaction; entries take the next numbers of the installation's sequence.
func (s *Store) Audit(ctx context.Context, projectID, actorID, action, targetID string, at int64) error {
	state, err := s.requireTransaction(ctx)
	if err != nil {
		return err
	}
	state.mu.Lock()
	state.sequence++
	sequence := state.sequence
	state.mu.Unlock()
	if sequence > maxSafeInteger {
		return fail(domain.NotReady)
	}
	return s.put(ctx, table.AuditKey(projectID, sequence), item{
		table.Sequence: table.Number(sequence), table.Actor: table.Text(actorID), table.Action: table.Text(action), table.Target: table.Text(targetID),
		table.At: table.Number(at),
	})
}

func (s *Store) entries(ctx context.Context, q selection) ([]AuditEntry, error) {
	found, err := s.query(ctx, q)
	if err != nil {
		return nil, err
	}
	entries := make([]AuditEntry, len(found))
	for i, entry := range found {
		entries[i] = AuditEntry{
			Sequence: entry.Number(table.Sequence), ActorID: entry.Text(table.Actor), Action: entry.Text(table.Action),
			TargetID: entry.Text(table.Target), At: entry.Number(table.At),
		}
	}
	return entries, nil
}

// History returns up to limit (1 to PageSize) of the project's audit entries after the sequence after, oldest
// first.
func (s *Store) History(ctx context.Context, projectID string, after int64, limit int) ([]AuditEntry, error) {
	if after < 0 || limit <= 0 || limit > PageSize {
		return nil, fail(domain.InvalidInput)
	}
	return s.entries(ctx, selection{partition: table.AuditPartition(projectID), after: table.Ordered(after), limit: limit})
}

// RecentHistory returns the project's latest audit entries, up to limit (1 to PageSize), newest first.
func (s *Store) RecentHistory(ctx context.Context, projectID string, limit int) ([]AuditEntry, error) {
	if limit <= 0 || limit > PageSize {
		return nil, fail(domain.InvalidInput)
	}
	return s.entries(ctx, selection{partition: table.AuditPartition(projectID), descending: true, limit: limit})
}
