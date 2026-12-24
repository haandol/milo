// Package source is the port Milo reads and writes repositories through, and the router that sends each
// connection to its provider's adapter. Mutation methods never retry after an ambiguous answer; callers
// reconcile by reading.
package source

import (
	"context"

	"github.com/haandol/milo/server/internal/contract/runtime"
	cstore "github.com/haandol/milo/server/internal/contract/store"
	"github.com/haandol/milo/server/internal/domain/reviewtier"
)

// Credential is a connection's sealed secret: a provider token, or for CodeCommit the serialized role
// delegation. Username is empty when absent.
type Credential struct {
	Token    string
	Username string
}

// Target is a connection together with the external CI names Milo requires, so a provider can read exactly
// those checks. A probe uses only its provider, origin, repository and branch.
type Target struct {
	cstore.SourceConnection
	RequiredCI []string
}

// ProbeResult is what a provider answered about a repository and the connection's capabilities on it.
type ProbeResult struct {
	RepositoryID   string
	Repository     string
	BranchSHA      string
	CloneURL       string
	Capabilities   cstore.Capabilities
	EnforcedChecks []string
}

// ReviewerCheck is the provider's own answer about a would-be reviewer. Person is false for shared or
// automated identities; Access is false when the provider says the identity cannot reach the repository. Nil
// in either means the provider did not answer, which never admits a registration.
type ReviewerCheck struct {
	// Identity is the stable provider key approvals are matched against: a GitHub numeric user id, or the
	// canonical IAM ARN the provider returned. A renamed login keeps its key, so it cannot be reclaimed.
	Identity string
	// DisplayName is the provider account name for people to read; never used for matching.
	DisplayName string
	Person      *bool
	Access      *bool
	// Reasons are fixed explanations, never provider text.
	Reasons []string
}

// PublishInput is one publication of a candidate onto a Milo branch and its pull request.
type PublishInput struct {
	TaskID       string
	Branch       string
	BaseSHA      string
	ExpectedHead *string
	// ExpectedPull is the pull request Milo recorded on Branch and updates, by its provider id: the adapter
	// reads that one by its id, whatever other pull requests a person opened from the branch, and refuses the
	// write (conflict) before anything is sent unless it is open on Branch at ExpectedHead. Nil for a write
	// that makes the branch's first pull request, which is refused while the branch shows any.
	ExpectedPull *string
	Changes      []cstore.FileChange
	Title        string
	Body         string
	Draft        bool
}

// BranchPull is one pull request whose source is a branch, and whether the connection's own identity (the
// account or role session Milo writes as) opened it.
type BranchPull struct {
	RemoteID string
	Milo     bool
}

// ReviewState is a review's latest state for one provider identity.
type ReviewState string

// The review states.
const (
	Approved         ReviewState = "approved"
	ChangesRequested ReviewState = "changes_requested"
	Dismissed        ReviewState = "dismissed"
)

// PullReview is the latest review of one provider identity.
type PullReview struct {
	Identity string
	State    ReviewState
	// SHA is the commit the review was left on; nil when the provider does not say.
	SHA *string
	Bot bool
}

// PullCommit is one commit of a pull request between its target and head.
type PullCommit struct {
	SHA string
	// AuthorIdentity is the provider account of the commit author; nil when the provider knows none.
	AuthorIdentity *string
	AuthorEmail    *string
	Bot            bool
	// Parents are the commit's parents in order; nil when the provider names none.
	Parents []string
}

// ApprovalRule is Milo's CodeCommit approval rule as the provider holds it.
type ApprovalRule struct {
	Required   int
	Members    []string
	Overridden bool
}

// PullReviewState is the reviews and commits of one pull request as the provider reports them: untrusted
// provider data used only to count qualified approvals; none of it is an approval by itself.
type PullReviewState struct {
	HeadSHA string
	Reviews []PullReview
	Commits []PullCommit
	// Requested are the identities the provider lists as requested reviewers or approval-rule members.
	Requested []string
	// Rule is Milo's CodeCommit approval rule, nil when there is none (or on GitHub).
	Rule *ApprovalRule
	// Complete reports that every list was read completely; otherwise the count cannot satisfy a merge.
	Complete bool
}

// Reviewer is one reviewer a review request names.
type Reviewer struct {
	Identity    string
	DisplayName string
}

// ReviewRequest asks for Required approvals from exactly Reviewers. Announce false (CodeCommit only) sets
// the rule without a comment naming anyone; nil means true.
type ReviewRequest struct {
	Required  int
	Reviewers []Reviewer
	Announce  *bool
}

// CIFailure is a failing check's failure text as the provider reports it: unredacted and untrusted.
type CIFailure struct {
	Name string
	Text string
}

// TierComment is the Milo tier comment of a pull request.
type TierComment struct {
	ID   string
	Body string
}

// Authorize rechecks Milo's authority right before a write is sent; its failure keeps the write unsent.
type Authorize func(ctx context.Context) error

// Port is one source provider's adapter.
type Port interface {
	Probe(ctx context.Context, connection Target, credential Credential) (*ProbeResult, error)
	Snapshot(ctx context.Context, connection cstore.SourceConnection, credential Credential, sha string) (*runtime.RuntimeSnapshot, error)
	Pull(ctx context.Context, connection Target, credential Credential, remoteID string) (*cstore.RemotePull, error)
	// FindPull answers nil when the branch has no pull request.
	FindPull(ctx context.Context, connection Target, credential Credential, branch string) (*cstore.RemotePull, error)
	// BranchPulls is read-only: every pull request, open or finished, whose source is branch, each with
	// whether the connection's own identity opened it. A read that cannot list them all fails.
	BranchPulls(ctx context.Context, connection cstore.SourceConnection, credential Credential, branch string) ([]BranchPull, error)
	// ReadBranch is read-only: the commit branch points to, or nil when the provider shows no such branch.
	ReadBranch(ctx context.Context, connection cstore.SourceConnection, credential Credential, branch string) (*string, error)
	// ContainsCommit is read-only: whether commit is version itself or in its history, nil when the provider
	// cannot say.
	ContainsCommit(ctx context.Context, connection cstore.SourceConnection, credential Credential, version, commit string) (*bool, error)
	// VerifyReviewer is read-only: whether an identity is one person who can reach the repository.
	VerifyReviewer(ctx context.Context, connection cstore.SourceConnection, credential Credential, identity string) (*ReviewerCheck, error)
	Publish(ctx context.Context, connection cstore.SourceConnection, credential Credential, input PublishInput, authorize Authorize) (*cstore.RemotePull, error)
	// RerunChecks re-runs the named required checks that failed on the pull request's head where the
	// provider supports it, and answers the names it re-ran.
	RerunChecks(ctx context.Context, connection cstore.SourceConnection, credential Credential, pull *cstore.RemotePull, names []string, authorize Authorize) ([]string, error)
	// CIFailures is the failure text the provider reports for the named failing checks of the head.
	CIFailures(ctx context.Context, connection cstore.SourceConnection, credential Credential, pull *cstore.RemotePull, names []string) ([]CIFailure, error)
	// SetTierLabel leaves exactly the label of tier (none for nil) among the Milo tier labels and keeps every
	// other label. Providers without labels refuse with not_ready.
	SetTierLabel(ctx context.Context, connection cstore.SourceConnection, credential Credential, pull *cstore.RemotePull, tier *reviewtier.Tier, authorize Authorize) error
	// UpsertTierComment creates the one Milo tier comment, or updates the one commentID names; answers its id.
	UpsertTierComment(ctx context.Context, connection cstore.SourceConnection, credential Credential, pull *cstore.RemotePull, commentID *string, body string, authorize Authorize) (string, error)
	// ReviewState is read-only; miloHeads are heads Milo published, where a provider walking history stops.
	ReviewState(ctx context.Context, connection cstore.SourceConnection, credential Credential, pull *cstore.RemotePull, miloHeads []string) (*PullReviewState, error)
	RequestReview(ctx context.Context, connection cstore.SourceConnection, credential Credential, pull *cstore.RemotePull, request ReviewRequest, authorize Authorize) error
	WithdrawReview(ctx context.Context, connection cstore.SourceConnection, credential Credential, pull *cstore.RemotePull, identities []string, authorize Authorize) error
	// TierComment is read-only: the Milo tier comment, or nil when there is none.
	TierComment(ctx context.Context, connection cstore.SourceConnection, credential Credential, pull *cstore.RemotePull) (*TierComment, error)
	Merge(ctx context.Context, connection cstore.SourceConnection, credential Credential, pull *cstore.RemotePull, requiredCI []string, authorize Authorize) error
	CancelMerge(ctx context.Context, connection cstore.SourceConnection, credential Credential, pull *cstore.RemotePull, authorize Authorize) error
}

// Closer is the part of a provider's adapter that ends a pull request without merging it, so the factory canary
// leaves nothing behind. An adapter without it cannot close (not_ready).
type Closer interface {
	// ClosePull closes the pull request without merging it — one already closed stays as it is, and a merged one
	// is refused (conflict) — and then deletes its source branch while that branch still points at the pull
	// request's head. A branch that moved past the head stays. It answers whether the branch is gone (deleted
	// now or before); the authority check runs right before each write.
	ClosePull(ctx context.Context, connection cstore.SourceConnection, credential Credential, pull *cstore.RemotePull, authorize Authorize) (bool, error)
}
