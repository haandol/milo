package source

import (
	"context"

	"github.com/haandol/milo/server/internal/contract/runtime"
	cstore "github.com/haandol/milo/server/internal/contract/store"
	"github.com/haandol/milo/server/internal/domain"
	"github.com/haandol/milo/server/internal/domain/reviewtier"
)

// Providers routes each connection to its provider's adapter; a provider without one is refused with
// not_ready before anything is sent.
type Providers struct {
	adapters map[cstore.Provider]Port
}

var _ Port = (*Providers)(nil)

// NewProviders routes to the given adapters by provider.
func NewProviders(adapters map[cstore.Provider]Port) *Providers {
	copied := make(map[cstore.Provider]Port, len(adapters))
	for provider, adapter := range adapters {
		if adapter != nil {
			copied[provider] = adapter
		}
	}
	return &Providers{adapters: copied}
}

func (p *Providers) adapter(provider cstore.Provider) (Port, error) {
	adapter, ok := p.adapters[provider]
	if !ok {
		return nil, domain.NewError(domain.NotReady)
	}
	return adapter, nil
}

func (p *Providers) Probe(ctx context.Context, connection Target, credential Credential) (*ProbeResult, error) {
	a, err := p.adapter(connection.Provider)
	if err != nil {
		return nil, err
	}
	return a.Probe(ctx, connection, credential)
}

func (p *Providers) Snapshot(ctx context.Context, connection cstore.SourceConnection, credential Credential, sha string) (*runtime.RuntimeSnapshot, error) {
	a, err := p.adapter(connection.Provider)
	if err != nil {
		return nil, err
	}
	return a.Snapshot(ctx, connection, credential, sha)
}

func (p *Providers) Pull(ctx context.Context, connection Target, credential Credential, remoteID string) (*cstore.RemotePull, error) {
	a, err := p.adapter(connection.Provider)
	if err != nil {
		return nil, err
	}
	return a.Pull(ctx, connection, credential, remoteID)
}

func (p *Providers) FindPull(ctx context.Context, connection Target, credential Credential, branch string) (*cstore.RemotePull, error) {
	a, err := p.adapter(connection.Provider)
	if err != nil {
		return nil, err
	}
	return a.FindPull(ctx, connection, credential, branch)
}

func (p *Providers) BranchPulls(ctx context.Context, connection cstore.SourceConnection, credential Credential, branch string) ([]BranchPull, error) {
	a, err := p.adapter(connection.Provider)
	if err != nil {
		return nil, err
	}
	return a.BranchPulls(ctx, connection, credential, branch)
}

func (p *Providers) ReadBranch(ctx context.Context, connection cstore.SourceConnection, credential Credential, branch string) (*string, error) {
	a, err := p.adapter(connection.Provider)
	if err != nil {
		return nil, err
	}
	return a.ReadBranch(ctx, connection, credential, branch)
}

func (p *Providers) ContainsCommit(ctx context.Context, connection cstore.SourceConnection, credential Credential, version, commit string) (*bool, error) {
	a, err := p.adapter(connection.Provider)
	if err != nil {
		return nil, err
	}
	return a.ContainsCommit(ctx, connection, credential, version, commit)
}

func (p *Providers) VerifyReviewer(ctx context.Context, connection cstore.SourceConnection, credential Credential, identity string) (*ReviewerCheck, error) {
	a, err := p.adapter(connection.Provider)
	if err != nil {
		return nil, err
	}
	return a.VerifyReviewer(ctx, connection, credential, identity)
}

func (p *Providers) Publish(ctx context.Context, connection cstore.SourceConnection, credential Credential, input PublishInput, authorize Authorize) (*cstore.RemotePull, error) {
	a, err := p.adapter(connection.Provider)
	if err != nil {
		return nil, err
	}
	return a.Publish(ctx, connection, credential, input, authorize)
}

func (p *Providers) RerunChecks(ctx context.Context, connection cstore.SourceConnection, credential Credential, pull *cstore.RemotePull, names []string, authorize Authorize) ([]string, error) {
	a, err := p.adapter(connection.Provider)
	if err != nil {
		return nil, err
	}
	return a.RerunChecks(ctx, connection, credential, pull, names, authorize)
}

func (p *Providers) CIFailures(ctx context.Context, connection cstore.SourceConnection, credential Credential, pull *cstore.RemotePull, names []string) ([]CIFailure, error) {
	a, err := p.adapter(connection.Provider)
	if err != nil {
		return nil, err
	}
	return a.CIFailures(ctx, connection, credential, pull, names)
}

func (p *Providers) SetTierLabel(ctx context.Context, connection cstore.SourceConnection, credential Credential, pull *cstore.RemotePull, tier *reviewtier.Tier, authorize Authorize) error {
	a, err := p.adapter(connection.Provider)
	if err != nil {
		return err
	}
	return a.SetTierLabel(ctx, connection, credential, pull, tier, authorize)
}

func (p *Providers) UpsertTierComment(ctx context.Context, connection cstore.SourceConnection, credential Credential, pull *cstore.RemotePull, commentID *string, body string, authorize Authorize) (string, error) {
	a, err := p.adapter(connection.Provider)
	if err != nil {
		return "", err
	}
	return a.UpsertTierComment(ctx, connection, credential, pull, commentID, body, authorize)
}

func (p *Providers) ReviewState(ctx context.Context, connection cstore.SourceConnection, credential Credential, pull *cstore.RemotePull, miloHeads []string) (*PullReviewState, error) {
	a, err := p.adapter(connection.Provider)
	if err != nil {
		return nil, err
	}
	return a.ReviewState(ctx, connection, credential, pull, miloHeads)
}

func (p *Providers) RequestReview(ctx context.Context, connection cstore.SourceConnection, credential Credential, pull *cstore.RemotePull, request ReviewRequest, authorize Authorize) error {
	a, err := p.adapter(connection.Provider)
	if err != nil {
		return err
	}
	return a.RequestReview(ctx, connection, credential, pull, request, authorize)
}

func (p *Providers) WithdrawReview(ctx context.Context, connection cstore.SourceConnection, credential Credential, pull *cstore.RemotePull, identities []string, authorize Authorize) error {
	a, err := p.adapter(connection.Provider)
	if err != nil {
		return err
	}
	return a.WithdrawReview(ctx, connection, credential, pull, identities, authorize)
}

func (p *Providers) TierComment(ctx context.Context, connection cstore.SourceConnection, credential Credential, pull *cstore.RemotePull) (*TierComment, error) {
	a, err := p.adapter(connection.Provider)
	if err != nil {
		return nil, err
	}
	return a.TierComment(ctx, connection, credential, pull)
}

func (p *Providers) Merge(ctx context.Context, connection cstore.SourceConnection, credential Credential, pull *cstore.RemotePull, requiredCI []string, authorize Authorize) error {
	a, err := p.adapter(connection.Provider)
	if err != nil {
		return err
	}
	return a.Merge(ctx, connection, credential, pull, requiredCI, authorize)
}

func (p *Providers) CancelMerge(ctx context.Context, connection cstore.SourceConnection, credential Credential, pull *cstore.RemotePull, authorize Authorize) error {
	a, err := p.adapter(connection.Provider)
	if err != nil {
		return err
	}
	return a.CancelMerge(ctx, connection, credential, pull, authorize)
}

var _ Closer = (*Providers)(nil)

// ClosePull closes through the connection's adapter (see Closer); an adapter that cannot close is not_ready.
func (p *Providers) ClosePull(ctx context.Context, connection cstore.SourceConnection, credential Credential, pull *cstore.RemotePull, authorize Authorize) (bool, error) {
	a, err := p.adapter(connection.Provider)
	if err != nil {
		return false, err
	}
	closer, ok := a.(Closer)
	if !ok {
		return false, domain.NewError(domain.NotReady)
	}
	return closer.ClosePull(ctx, connection, credential, pull, authorize)
}
