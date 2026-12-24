package store

import "context"

// stepKey keys the check of the conductor step a context's work belongs to. A nil Guard stored under it marks
// work that runs outside its step's check.
type stepKey struct{}

// WithinStep returns a context whose canonical transactions each first check guard, inside the transaction and
// before its writes: a conductor's step must still be its run's current conductor. The transaction serializes
// with every other writer, so nothing can supersede the step between that check and the commit.
func WithinStep(ctx context.Context, guard Guard) context.Context {
	return context.WithValue(ctx, stepKey{}, guard)
}

// WithinNarrowerStep returns a context whose transactions first check the enclosing step's check, when there is
// one, and then guard: a part of the work whose writes stop before the rest of its step's do.
func WithinNarrowerStep(ctx context.Context, guard Guard) context.Context {
	enclosing := stepOf(ctx)
	return context.WithValue(ctx, stepKey{}, Guard(func(ctx context.Context) error {
		if enclosing != nil {
			if err := enclosing(ctx); err != nil {
				return err
			}
		}
		return guard(ctx)
	}))
}

// OutsideStep returns a context whose transactions skip the current step's check: for the runner adapter's own
// execution records, whose refused write would otherwise read as a failed execution.
func OutsideStep(ctx context.Context) context.Context {
	return context.WithValue(ctx, stepKey{}, Guard(nil))
}

// CheckStep runs the current step's check; guarded transactions call it before their writes.
func CheckStep(ctx context.Context) error {
	if guard := stepOf(ctx); guard != nil {
		return guard(ctx)
	}
	return nil
}

func stepOf(ctx context.Context) Guard {
	guard, _ := ctx.Value(stepKey{}).(Guard)
	return guard
}
