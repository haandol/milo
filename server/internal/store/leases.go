package store

import (
	"context"

	"github.com/haandol/milo/server/internal/domain"
	"github.com/jackc/pgx/v5"
)

// Lease is a named lease one owner holds until ExpiresAt (milliseconds). Each acquisition takes the next
// generation, which fences writes of an earlier holder; a local copy cannot repair lost ownership.
type Lease struct {
	Name       string `json:"name"`
	Owner      string `json:"owner"`
	Generation int64  `json:"generation"`
	ExpiresAt  int64  `json:"expiresAt"`
}

// AcquireLease takes the lease for owner until now+durationMs, unless another owner holds it unexpired (nil).
// Every acquisition, even by the same owner, takes the next generation.
func (s *Store) AcquireLease(ctx context.Context, name, owner string, now, durationMs int64) (*Lease, error) {
	var lease *Lease
	err := s.transaction(ctx, func(ctx context.Context) error {
		lease = nil
		type row struct {
			owner      string
			generation int64
			expiresAt  int64
		}
		var held *row
		if err := s.rows(ctx, "SELECT owner,generation,expires_at FROM leases WHERE name=$1", []any{name},
			func(rows pgx.Rows) error {
				held = &row{}
				return rows.Scan(&held.owner, &held.generation, &held.expiresAt)
			}); err != nil {
			return err
		}
		if held != nil && held.expiresAt > now && held.owner != owner {
			return nil
		}
		generation, expiresAt := int64(1), now+durationMs
		var err error
		if held == nil {
			_, err = s.write(ctx, "INSERT INTO leases(name,owner,generation,expires_at) VALUES($1,$2,$3,$4)",
				name, owner, generation, expiresAt)
		} else {
			generation = held.generation + 1
			_, err = s.write(ctx, "UPDATE leases SET owner=$1,generation=$2,expires_at=$3 WHERE name=$4",
				owner, generation, expiresAt, name)
		}
		if err == nil {
			lease = &Lease{Name: name, Owner: owner, Generation: generation, ExpiresAt: expiresAt}
		}
		return err
	}, false)
	if err != nil {
		return nil, err
	}
	return lease, nil
}

// RenewLease extends a lease its holder still holds unexpired at now to now+durationMs; nil when it lost it.
func (s *Store) RenewLease(ctx context.Context, lease Lease, now, durationMs int64) (*Lease, error) {
	var renewed *Lease
	err := s.transaction(ctx, func(ctx context.Context) error {
		renewed = nil
		expiresAt := now + durationMs
		result, err := s.write(ctx,
			"UPDATE leases SET expires_at=$1 WHERE name=$2 AND owner=$3 AND generation=$4 AND expires_at>$5",
			expiresAt, lease.Name, lease.Owner, lease.Generation, now)
		if err == nil && result.RowsAffected() == 1 {
			value := lease
			value.ExpiresAt = expiresAt
			renewed = &value
		}
		return err
	}, false)
	if err != nil {
		return nil, err
	}
	return renewed, nil
}

// ReleaseLease ends the holder's lease, keeping its generation so a later holder's is never the same.
func (s *Store) ReleaseLease(ctx context.Context, lease Lease) error {
	return s.transaction(ctx, func(ctx context.Context) error {
		_, err := s.write(ctx, "UPDATE leases SET expires_at=0 WHERE name=$1 AND owner=$2 AND generation=$3",
			lease.Name, lease.Owner, lease.Generation)
		return err
	}, false)
}

// AssertLease fails with not_ready unless the holder still holds the lease unexpired at now.
func (s *Store) AssertLease(ctx context.Context, lease Lease, now int64) error {
	count := 0
	if err := s.rows(ctx, "SELECT name FROM leases WHERE name=$1 AND owner=$2 AND generation=$3 AND expires_at>$4",
		[]any{lease.Name, lease.Owner, lease.Generation, now}, func(pgx.Rows) error {
			count++
			return nil
		}); err != nil {
		return err
	}
	if count != 1 {
		return fail(domain.NotReady)
	}
	return nil
}
