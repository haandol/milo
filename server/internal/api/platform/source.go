package platform

import (
	"context"
	"encoding/json"
	"errors"
	"net/url"

	runtimeplatform "github.com/haandol/milo/server/internal/api/platform/runtime"
	sourceport "github.com/haandol/milo/server/internal/connectors/source"
	rt "github.com/haandol/milo/server/internal/contract/runtime"
	cstore "github.com/haandol/milo/server/internal/contract/store"
	"github.com/haandol/milo/server/internal/domain"
	"github.com/haandol/milo/server/internal/domain/reviewtier"
	"github.com/haandol/milo/server/internal/js"
	"github.com/haandol/milo/server/internal/jsjson"
)

// ExcludedContentReason replaces the content of a snapshot file that holds a project credential.
const ExcludedContentReason = "자격 증명과 일치하는 내용은 분석에서 제외합니다."

// contextSource is the source port as features use it: what a provider answers about repository content and
// pull requests is checked against the owning project's credentials before it is kept or dispatched, and pull
// request reads judge exactly the project's current required external CI.
type contextSource struct {
	ctx  *Context
	port sourceport.Port
}

var _ sourceport.Port = (*contextSource)(nil)

func (s *contextSource) owner(ctx context.Context, connection cstore.SourceConnection) (string, error) {
	return s.ctx.Store.SecretOwner(ctx, connection.CredentialID)
}

// withCI is the connection with the owning project's current required external CI, never a caller's list.
func (s *contextSource) withCI(ctx context.Context, target sourceport.Target) (sourceport.Target, error) {
	owner, err := s.owner(ctx, target.SourceConnection)
	if err != nil {
		return sourceport.Target{}, err
	}
	required := []string{}
	raw, err := s.ctx.Store.Get(ctx, "projects", owner)
	if err != nil {
		return sourceport.Target{}, err
	}
	if raw != nil {
		project, err := decode[cstore.Project]("projects", raw)
		if err != nil {
			return sourceport.Target{}, err
		}
		stored, err := s.ctx.Store.Get(ctx, "profiles", project.ProfileID)
		if err != nil {
			return sourceport.Target{}, err
		}
		if stored != nil {
			profile, err := decode[cstore.Profile]("profiles", stored)
			if err != nil {
				return sourceport.Target{}, err
			}
			required = profile.RequiredCi
		}
	}
	return sourceport.Target{SourceConnection: target.SourceConnection, RequiredCI: required}, nil
}

func (s *contextSource) Probe(ctx context.Context, connection sourceport.Target, credential sourceport.Credential) (*sourceport.ProbeResult, error) {
	return s.port.Probe(ctx, connection, credential)
}

func (s *contextSource) Snapshot(ctx context.Context, connection cstore.SourceConnection, credential sourceport.Credential, sha string) (*rt.RuntimeSnapshot, error) {
	owner, err := s.owner(ctx, connection)
	if err != nil {
		return nil, err
	}
	snapshot, err := s.port.Snapshot(ctx, connection, credential, sha)
	if err != nil {
		return nil, err
	}
	return s.ctx.SafeSnapshot(ctx, owner, snapshot)
}

func (s *contextSource) Pull(ctx context.Context, connection sourceport.Target, credential sourceport.Credential, remoteID string) (*cstore.RemotePull, error) {
	owner, err := s.owner(ctx, connection.SourceConnection)
	if err != nil {
		return nil, err
	}
	target, err := s.withCI(ctx, connection)
	if err != nil {
		return nil, err
	}
	pull, err := s.port.Pull(ctx, target, credential, remoteID)
	if err != nil {
		return nil, err
	}
	return s.ctx.SafeRemote(ctx, owner, pull)
}

func (s *contextSource) FindPull(ctx context.Context, connection sourceport.Target, credential sourceport.Credential, branch string) (*cstore.RemotePull, error) {
	target, err := s.withCI(ctx, connection)
	if err != nil {
		return nil, err
	}
	pull, err := s.port.FindPull(ctx, target, credential, branch)
	if err != nil || pull == nil {
		return nil, err
	}
	owner, err := s.owner(ctx, connection.SourceConnection)
	if err != nil {
		return nil, err
	}
	return s.ctx.SafeRemote(ctx, owner, pull)
}

func (s *contextSource) BranchPulls(ctx context.Context, connection cstore.SourceConnection, credential sourceport.Credential, branch string) ([]sourceport.BranchPull, error) {
	return s.port.BranchPulls(ctx, connection, credential, branch)
}

func (s *contextSource) ReadBranch(ctx context.Context, connection cstore.SourceConnection, credential sourceport.Credential, branch string) (*string, error) {
	return s.port.ReadBranch(ctx, connection, credential, branch)
}

func (s *contextSource) ContainsCommit(ctx context.Context, connection cstore.SourceConnection, credential sourceport.Credential, version, commit string) (*bool, error) {
	return s.port.ContainsCommit(ctx, connection, credential, version, commit)
}

func (s *contextSource) VerifyReviewer(ctx context.Context, connection cstore.SourceConnection, credential sourceport.Credential, identity string) (*sourceport.ReviewerCheck, error) {
	return s.port.VerifyReviewer(ctx, connection, credential, identity)
}

func (s *contextSource) Publish(ctx context.Context, connection cstore.SourceConnection, credential sourceport.Credential, input sourceport.PublishInput,
	authorize sourceport.Authorize) (*cstore.RemotePull, error) {
	owner, err := s.owner(ctx, connection)
	if err != nil {
		return nil, err
	}
	pull, err := s.port.Publish(ctx, connection, credential, input, authorize)
	if err != nil {
		return nil, err
	}
	return s.ctx.SafeRemote(ctx, owner, pull)
}

func (s *contextSource) RerunChecks(ctx context.Context, connection cstore.SourceConnection, credential sourceport.Credential, pull *cstore.RemotePull,
	names []string, authorize sourceport.Authorize) ([]string, error) {
	return s.port.RerunChecks(ctx, connection, credential, pull, names, authorize)
}

func (s *contextSource) CIFailures(ctx context.Context, connection cstore.SourceConnection, credential sourceport.Credential, pull *cstore.RemotePull,
	names []string) ([]sourceport.CIFailure, error) {
	return s.port.CIFailures(ctx, connection, credential, pull, names)
}

func (s *contextSource) SetTierLabel(ctx context.Context, connection cstore.SourceConnection, credential sourceport.Credential, pull *cstore.RemotePull,
	tier *reviewtier.Tier, authorize sourceport.Authorize) error {
	return s.port.SetTierLabel(ctx, connection, credential, pull, tier, authorize)
}

func (s *contextSource) UpsertTierComment(ctx context.Context, connection cstore.SourceConnection, credential sourceport.Credential, pull *cstore.RemotePull,
	commentID *string, body string, authorize sourceport.Authorize) (string, error) {
	return s.port.UpsertTierComment(ctx, connection, credential, pull, commentID, body, authorize)
}

func (s *contextSource) ReviewState(ctx context.Context, connection cstore.SourceConnection, credential sourceport.Credential, pull *cstore.RemotePull,
	miloHeads []string) (*sourceport.PullReviewState, error) {
	return s.port.ReviewState(ctx, connection, credential, pull, miloHeads)
}

func (s *contextSource) RequestReview(ctx context.Context, connection cstore.SourceConnection, credential sourceport.Credential, pull *cstore.RemotePull,
	request sourceport.ReviewRequest, authorize sourceport.Authorize) error {
	return s.port.RequestReview(ctx, connection, credential, pull, request, authorize)
}

func (s *contextSource) WithdrawReview(ctx context.Context, connection cstore.SourceConnection, credential sourceport.Credential, pull *cstore.RemotePull,
	identities []string, authorize sourceport.Authorize) error {
	return s.port.WithdrawReview(ctx, connection, credential, pull, identities, authorize)
}

func (s *contextSource) TierComment(ctx context.Context, connection cstore.SourceConnection, credential sourceport.Credential, pull *cstore.RemotePull) (*sourceport.TierComment, error) {
	return s.port.TierComment(ctx, connection, credential, pull)
}

func (s *contextSource) Merge(ctx context.Context, connection cstore.SourceConnection, credential sourceport.Credential, pull *cstore.RemotePull,
	requiredCI []string, authorize sourceport.Authorize) error {
	return s.port.Merge(ctx, connection, credential, pull, requiredCI, authorize)
}

func (s *contextSource) CancelMerge(ctx context.Context, connection cstore.SourceConnection, credential sourceport.Credential, pull *cstore.RemotePull,
	authorize sourceport.Authorize) error {
	return s.port.CancelMerge(ctx, connection, credential, pull, authorize)
}

var _ sourceport.Closer = (*contextSource)(nil)

// ClosePull closes through the provider's adapter (see sourceport.Closer); one that cannot close is not_ready.
func (s *contextSource) ClosePull(ctx context.Context, connection cstore.SourceConnection, credential sourceport.Credential, pull *cstore.RemotePull,
	authorize sourceport.Authorize) (bool, error) {
	closer, ok := s.port.(sourceport.Closer)
	if !ok {
		return false, domain.NewError(domain.NotReady)
	}
	return closer.ClosePull(ctx, connection, credential, pull, authorize)
}

// jsonValue is a contract value as a JSON value.
func jsonValue(value any) (any, error) {
	raw, err := json.Marshal(value)
	if err != nil {
		return nil, err
	}
	return jsjson.ParseBytes(raw)
}

// mapStrings replaces every string of a JSON value (object keys aside) with change's answer.
func mapStrings(value any, change func(string) string) any {
	switch v := value.(type) {
	case string:
		return change(v)
	case []any:
		mapped := make([]any, len(v))
		for i, item := range v {
			mapped[i] = mapStrings(item, change)
		}
		return mapped
	case *jsjson.Object:
		mapped := jsjson.NewObject()
		for _, key := range v.Keys() {
			item, _ := v.Get(key)
			mapped.Set(key, mapStrings(item, change))
		}
		return mapped
	}
	return value
}

// unchanged reports whether redaction leaves every string of a contract value as it is.
func unchanged(value any, redact func(string) string) (bool, error) {
	parsed, err := jsonValue(value)
	if err != nil {
		return false, err
	}
	same := true
	mapStrings(parsed, func(text string) string {
		same = same && redact(text) == text
		return text
	})
	return same, nil
}

// unsafe is the failure of a value that redaction would change, or of reading it.
func unsafe(err error) error {
	if err != nil {
		return err
	}
	return fail(domain.ProviderUnavailable)
}

// SafeSnapshot checks a provider's repository snapshot against the project's credentials before it is kept or
// dispatched. Source identity cannot be redacted into a different file: a snapshot whose identity or file
// metadata holds a credential is provider_unavailable. Skip reasons are redacted, and a file whose content
// (decoded when base64) holds one keeps no content and says why.
func (c *Context) SafeSnapshot(ctx context.Context, projectID string, snapshot *rt.RuntimeSnapshot) (*rt.RuntimeSnapshot, error) {
	redact, err := c.Store.Redactor(ctx, projectID)
	if err != nil {
		return nil, err
	}
	identity := *snapshot
	identity.Files = nil
	if safe, err := unchanged(identity, redact); err != nil || !safe {
		return nil, unsafe(err)
	}
	result := *snapshot
	result.Files = make([]rt.RuntimeSnapshotFile, len(snapshot.Files))
	for i, file := range snapshot.Files {
		metadata := file
		metadata.Content, metadata.Reason = nil, nil
		if safe, err := unchanged(metadata, redact); err != nil || !safe {
			return nil, unsafe(err)
		}
		if file.Reason != nil {
			reason := redact(*file.Reason)
			file.Reason = &reason
		}
		if file.Content != nil {
			text := *file.Content
			if file.Encoding == rt.Base64 {
				text = jsjson.DecodeUTF8(js.DecodeBase64(text))
			}
			if redact(text) != text {
				reason := ExcludedContentReason
				file.Content, file.Reason = nil, &reason
			}
		}
		result.Files[i] = file
	}
	return &result, nil
}

// SafeRemote checks a provider's pull request against the project's credentials before it is kept: its URL
// must be HTTPS without credentials (provider_unavailable otherwise), and every credential in its text is
// redacted, which leaves it incomplete.
func (c *Context) SafeRemote(ctx context.Context, projectID string, remote *cstore.RemotePull) (*cstore.RemotePull, error) {
	address, err := url.Parse(remote.URL)
	if err != nil || address.Scheme == "" || address.Opaque != "" {
		return nil, errors.New("platform: a pull request URL that is not a URL")
	}
	if address.Scheme != "https" || (address.User != nil && (address.User.Username() != "" || password(address.User) != "")) {
		return nil, fail(domain.ProviderUnavailable)
	}
	redact, err := c.Store.Redactor(ctx, projectID)
	if err != nil {
		return nil, err
	}
	parsed, err := jsonValue(remote)
	if err != nil {
		return nil, err
	}
	redacted := false
	mapped := mapStrings(parsed, func(text string) string {
		result := redact(text)
		redacted = redacted || result != text
		return result
	})
	var safe cstore.RemotePull
	if err := json.Unmarshal(jsjson.MustStringify(mapped), &safe); err != nil {
		return nil, err
	}
	if redacted {
		safe.Complete = false
	}
	return &safe, nil
}

func password(user *url.Userinfo) string {
	value, _ := user.Password()
	return value
}

// contractRunner sends the runner only what the runtime contract defines of each input, as its projection
// allows; reads pass through. A runner without an optional capability answers errors.ErrUnsupported for it.
type contractRunner struct {
	runner runtimeplatform.Runner
	inputs runtimeplatform.InputProjection
}

var (
	_ runtimeplatform.Runner             = contractRunner{}
	_ runtimeplatform.Sweeper            = contractRunner{}
	_ runtimeplatform.Observer           = contractRunner{}
	_ runtimeplatform.WorkspaceDiscarder = contractRunner{}
	_ runtimeplatform.ReadinessRecords   = contractRunner{}
)

func (r contractRunner) Readiness(ctx context.Context) (runtimeplatform.ToolReadiness, error) {
	return r.runner.Readiness(ctx)
}

func (r contractRunner) Perform(ctx context.Context, input any, lifecycle *runtimeplatform.Lifecycle) (*runtimeplatform.WorkResult, error) {
	return r.runner.Perform(ctx, r.inputs.Work(input), lifecycle)
}

func (r contractRunner) Assess(ctx context.Context, input *jsjson.Object, lifecycle *runtimeplatform.Lifecycle) (*rt.RuntimeReviewResult, error) {
	return r.runner.Assess(ctx, r.inputs.Review(input), lifecycle)
}

func (r contractRunner) Check(ctx context.Context, input *jsjson.Object, lifecycle *runtimeplatform.Lifecycle) (*rt.RuntimeCheckResult, error) {
	return r.runner.Check(ctx, r.inputs.Check(input), lifecycle)
}

func (r contractRunner) Recover(ctx context.Context, followed map[string]bool, collected runtimeplatform.CollectedRounds) (runtimeplatform.Recovery, error) {
	return r.runner.Recover(ctx, followed, collected)
}

func (r contractRunner) Sweep(ctx context.Context, followed map[string]bool, olderThanMS int64, collected runtimeplatform.CollectedRounds) error {
	sweeper, ok := r.runner.(runtimeplatform.Sweeper)
	if !ok {
		return errors.ErrUnsupported
	}
	return sweeper.Sweep(ctx, followed, olderThanMS, collected)
}

func (r contractRunner) Observe(ctx context.Context, runID string, collected runtimeplatform.CollectedRounds) (runtimeplatform.Observation, error) {
	observer, ok := r.runner.(runtimeplatform.Observer)
	if !ok {
		return "", errors.ErrUnsupported
	}
	return observer.Observe(ctx, runID, collected)
}

func (r contractRunner) RecordedReadiness(ctx context.Context) (*runtimeplatform.CheckedReadiness, error) {
	records, ok := r.runner.(runtimeplatform.ReadinessRecords)
	if !ok {
		return nil, errors.ErrUnsupported
	}
	return records.RecordedReadiness(ctx)
}

func (r contractRunner) DiscardWorkspace(ctx context.Context, owner runtimeplatform.WorkspaceOwner, hook any) (*rt.RuntimeDiscard, error) {
	discarder, ok := r.runner.(runtimeplatform.WorkspaceDiscarder)
	if !ok {
		return nil, errors.ErrUnsupported
	}
	return discarder.DiscardWorkspace(ctx, owner, r.inputs.DiscardHook(hook))
}
