package store

import (
	"context"

	"github.com/haandol/milo/server/internal/domain"
	"github.com/haandol/milo/server/internal/store/table"
)

// Lease is a named lease one owner holds until ExpiresAt (milliseconds). Each acquisition takes the next
// generation, which fences writes of an earlier holder; a local copy cannot repair lost ownership.
type Lease struct {
	Name       string `json:"name"`
	Owner      string `json:"owner"`
	Generation int64  `json:"generation"`
	ExpiresAt  int64  `json:"expiresAt"`
}

// lease reads the lease, nil when nobody ever held it.
func (s *Store) lease(ctx context.Context, name string) (*Lease, error) {
	stored, err := s.get(ctx, table.LeaseKey(name))
	if err != nil || stored == nil {
		return nil, err
	}
	return &Lease{Name: name, Owner: stored.Text(table.Owner), Generation: stored.Number(table.Generation),
		ExpiresAt: stored.Number(table.ExpiresAt)}, nil
}

func (s *Store) putLease(ctx context.Context, lease Lease) error {
	return s.put(ctx, table.LeaseKey(lease.Name), item{
		table.Owner: table.Text(lease.Owner), table.Generation: table.Number(lease.Generation), table.ExpiresAt: table.Number(lease.ExpiresAt),
	})
}

// heldBy reports whether the lease is still the one its holder took.
func (l *Lease) heldBy(holder Lease) bool {
	return l != nil && l.Owner == holder.Owner && l.Generation == holder.Generation
}

// AcquireLease takes the lease for owner until now+durationMs, unless another owner holds it unexpired (nil).
// Every acquisition, even by the same owner, takes the next generation.
func (s *Store) AcquireLease(ctx context.Context, name, owner string, now, durationMs int64) (*Lease, error) {
	var acquired *Lease
	err := s.transaction(ctx, func(ctx context.Context) error {
		acquired = nil
		held, err := s.lease(ctx, name)
		if err != nil || held != nil && held.ExpiresAt > now && held.Owner != owner {
			return err
		}
		lease := Lease{Name: name, Owner: owner, Generation: 1, ExpiresAt: now + durationMs}
		if held != nil {
			lease.Generation = held.Generation + 1
		}
		acquired = &lease
		return s.putLease(ctx, lease)
	}, false)
	if err != nil {
		return nil, err
	}
	return acquired, nil
}

// RenewLease extends a lease its holder still holds unexpired at now to now+durationMs; nil when it lost it.
func (s *Store) RenewLease(ctx context.Context, lease Lease, now, durationMs int64) (*Lease, error) {
	var renewed *Lease
	err := s.transaction(ctx, func(ctx context.Context) error {
		renewed = nil
		held, err := s.lease(ctx, lease.Name)
		if err != nil || !held.heldBy(lease) || held.ExpiresAt <= now {
			return err
		}
		value := lease
		value.ExpiresAt = now + durationMs
		renewed = &value
		return s.putLease(ctx, value)
	}, false)
	if err != nil {
		return nil, err
	}
	return renewed, nil
}

// ReleaseLease ends the holder's lease, keeping its generation so a later holder's is never the same.
func (s *Store) ReleaseLease(ctx context.Context, lease Lease) error {
	return s.transaction(ctx, func(ctx context.Context) error {
		held, err := s.lease(ctx, lease.Name)
		if err != nil || !held.heldBy(lease) {
			return err
		}
		held.ExpiresAt = 0
		return s.putLease(ctx, *held)
	}, false)
}

// AssertLease fails with not_ready unless the holder still holds the lease unexpired at now.
func (s *Store) AssertLease(ctx context.Context, lease Lease, now int64) error {
	held, err := s.lease(ctx, lease.Name)
	if err != nil {
		return err
	}
	if !held.heldBy(lease) || held.ExpiresAt <= now {
		return fail(domain.NotReady)
	}
	return nil
}
