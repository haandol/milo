package store

import (
	"context"

	"github.com/haandol/milo/server/internal/domain"
	"github.com/jackc/pgx/v5"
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
	state.auditMu.Lock()
	defer state.auditMu.Unlock()
	if !state.auditLoaded {
		var maximum int64
		if err := s.rows(ctx, "SELECT COALESCE(MAX(sequence),0) AS maximum FROM audit", nil,
			func(rows pgx.Rows) error { return rows.Scan(&maximum) }); err != nil {
			return err
		}
		state.auditSequence, state.auditLoaded = maximum, true
	}
	state.auditSequence++
	if state.auditSequence > maxSafeInteger {
		return fail(domain.NotReady)
	}
	_, err = s.write(ctx, "INSERT INTO audit(sequence,project_id,actor_id,action,target_id,at) VALUES($1,$2,$3,$4,$5,$6)",
		state.auditSequence, projectID, actorID, action, targetID, at)
	return err
}

func (s *Store) entries(ctx context.Context, sql string, arguments ...any) ([]AuditEntry, error) {
	entries := []AuditEntry{}
	err := s.rows(ctx, sql, arguments, func(rows pgx.Rows) error {
		var entry AuditEntry
		if err := rows.Scan(&entry.Sequence, &entry.ActorID, &entry.Action, &entry.TargetID, &entry.At); err != nil {
			return err
		}
		entries = append(entries, entry)
		return nil
	})
	if err != nil {
		return nil, err
	}
	return entries, nil
}

// History returns up to limit (1 to PageSize) of the project's audit entries after the sequence after, oldest
// first.
func (s *Store) History(ctx context.Context, projectID string, after int64, limit int) ([]AuditEntry, error) {
	if after < 0 || limit <= 0 || limit > PageSize {
		return nil, fail(domain.InvalidInput)
	}
	return s.entries(ctx,
		"SELECT sequence,actor_id,action,target_id,at FROM audit WHERE project_id=$1 AND sequence>$2 ORDER BY sequence LIMIT $3",
		projectID, after, limit)
}

// RecentHistory returns the project's latest audit entries, up to limit (1 to PageSize), newest first.
func (s *Store) RecentHistory(ctx context.Context, projectID string, limit int) ([]AuditEntry, error) {
	if limit <= 0 || limit > PageSize {
		return nil, fail(domain.InvalidInput)
	}
	return s.entries(ctx,
		"SELECT sequence,actor_id,action,target_id,at FROM audit WHERE project_id=$1 ORDER BY sequence DESC LIMIT $2",
		projectID, limit)
}
