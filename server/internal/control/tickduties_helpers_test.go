package control

import (
	"context"
	"crypto/sha256"
	"encoding/hex"
	"encoding/json"
	"errors"
	"slices"
	"sort"
	"strconv"
	"strings"
	"sync"
	"testing"
	"time"

	controlhandler "github.com/haandol/milo/server/internal/api/features/control/handler"
	projectshandler "github.com/haandol/milo/server/internal/api/features/projects/handler"
	"github.com/haandol/milo/server/internal/api/platform"
	runtimeplatform "github.com/haandol/milo/server/internal/api/platform/runtime"
	sourceport "github.com/haandol/milo/server/internal/connectors/source"
	rt "github.com/haandol/milo/server/internal/contract/runtime"
	cstore "github.com/haandol/milo/server/internal/contract/store"
	"github.com/haandol/milo/server/internal/domain"
	"github.com/haandol/milo/server/internal/domain/reviewtier"
	"github.com/haandol/milo/server/internal/jsjson"
	"github.com/haandol/milo/server/internal/store"
)

// This file is the support of the dispatcher tick-duty tests (tests/dispatch-tick-duties.test.ts): a stateful
// source provider modelled on the TypeScript FixtureSource, a runner that reviews and checks as the TypeScript
// FixtureRunner does, a world seeded with a recorded TypeScript case's state, and the case's scheduled passes.

const tdMinute = 60_000

// tdSHA is the TypeScript fixtures' sha: the first 40 hex digits of the text's SHA-256.
func tdSHA(text string) string {
	sum := sha256.Sum256([]byte(text))
	return hex.EncodeToString(sum[:])[:40]
}

func tdDigest(text string) string {
	sum := sha256.Sum256([]byte(text))
	return hex.EncodeToString(sum[:])
}

// tdBase is the fixtures' base commit.
var tdBase = tdSHA("base")

// tdIdentity is the identity the fixture connection writes as (FIXTURE_IDENTITY).
const tdIdentity = "milo-fixture-bot"

// tdBaseFiles are the fixtures' baseFiles.
var tdBaseFiles = [][2]string{
	{"AGENTS.md", "Use node --test. Preserve the approved order lookup contract.\n"},
	{"DESIGN.md", "The order lookup screen uses labelled keyboard controls.\n"},
	{"docs/adr/.mapping.json", `{"categories":{"orders":{"adrs":[{"path":"docs/adr/orders/0001-order.md","status":"Accepted (2026-01-01)","summary":"Authorized order lookup"}],"dependsOn":[]}}}`},
	{"docs/adr/orders/0001-order.md", "# Order lookup\n\n## Status\n\nAccepted (2026-01-01)\n\nOnly authorized users may read orders.\nThe customer requests an order lookup and receives only the permitted order.\n"},
	{"src/order.ts", "export const message = \"broken\"\n"},
	{"docs/guide.md", "Order lookup guide has a spelling eror.\n"},
}

// tdSnapshot is the fixtures' snapshot of files at sha.
func tdSnapshot(files [][2]string, sha string) *rt.RuntimeSnapshot {
	snapshot := &rt.RuntimeSnapshot{SHA: sha, Complete: true, Files: []rt.RuntimeSnapshotFile{}}
	for _, file := range files {
		content := file[1]
		snapshot.Files = append(snapshot.Files, rt.RuntimeSnapshotFile{Path: file[0], Content: &content,
			Digest: tdDigest(content), Encoding: "utf8", Kind: "text"})
	}
	return snapshot
}

// tdClone is a deep copy of a JSON-shaped value.
func tdClone[T any](value *T) *T {
	if value == nil {
		return nil
	}
	raw, err := json.Marshal(value)
	if err != nil {
		panic(err)
	}
	var out T
	if err := json.Unmarshal(raw, &out); err != nil {
		panic(err)
	}
	return &out
}

// tdRule is Milo's CodeCommit approval rule as the fixture provider keeps it.
type tdRule struct {
	Required   int
	Members    []string
	Overridden bool
}

type tdAuthor struct{ Identity, Email *string }

type tdRerun struct {
	HeadSHA string
	Names   []string
}

// tdCall is one call the fixture source was asked for, with its arguments after connection and credential.
type tdCall struct {
	Operation string
	Args      []any
}

// tdAround wraps an operation of the source as a vi.spyOn mock implementation does: next is the operation itself.
type tdAround func(args []any, next func() (any, error)) (any, error)

// tdSource is the TypeScript FixtureSource: a deterministic provider substitute keeping pull requests, their
// rules, reviews, comments and commits, with an around hook per operation and every call kept.
type tdSource struct {
	mu            sync.Mutex
	branchSHA     string
	pulls         map[string]*cstore.RemotePull
	order         []string
	snapshots     map[string]*rt.RuntimeSnapshot
	parents       map[string][]string
	refs          map[string]string
	rules         map[string]tdRule
	requested     map[string][]string
	reviews       map[string][]sourceport.PullReview
	commitAuthors map[string]tdAuthor
	comments      map[string]sourceport.TierComment
	ciFailureText map[string]string
	reruns        []tdRerun
	calls         []tdCall
	around        map[string]tdAround
	canMerge      bool
	// deleted are the branches a close deleted.
	deleted      map[string]bool
	publishCount int
	mergeCount   int
	labelCount   int
	commentCount int
	requestCount int
}

var _ sourceport.Port = (*tdSource)(nil)

func newTDSource() *tdSource {
	return &tdSource{branchSHA: tdBase, pulls: map[string]*cstore.RemotePull{},
		snapshots: map[string]*rt.RuntimeSnapshot{tdBase: tdSnapshot(tdBaseFiles, tdBase)},
		parents:   map[string][]string{tdBase: {}}, refs: map[string]string{}, rules: map[string]tdRule{},
		requested: map[string][]string{}, reviews: map[string][]sourceport.PullReview{},
		commitAuthors: map[string]tdAuthor{}, comments: map[string]sourceport.TierComment{},
		ciFailureText: map[string]string{}, around: map[string]tdAround{}, canMerge: true}
}

// wrap sets the around hook of an operation; nil removes it (mockRestore).
func (s *tdSource) wrap(operation string, around tdAround) {
	s.mu.Lock()
	defer s.mu.Unlock()
	if around == nil {
		delete(s.around, operation)
		return
	}
	s.around[operation] = around
}

// through records the call and runs it through its around hook.
func (s *tdSource) through(operation string, args []any, body func() (any, error)) (any, error) {
	s.mu.Lock()
	s.calls = append(s.calls, tdCall{Operation: operation, Args: args})
	around := s.around[operation]
	s.mu.Unlock()
	if around != nil {
		return around(args, body)
	}
	return body()
}

// mark is the number of calls so far, from which count counts.
func (s *tdSource) mark() int {
	s.mu.Lock()
	defer s.mu.Unlock()
	return len(s.calls)
}

// count is how many calls of the operation were made since the mark whose first argument, when match is set, is it.
func (s *tdSource) count(since int, operation string, match func(args []any) bool) int {
	s.mu.Lock()
	defer s.mu.Unlock()
	n := 0
	for _, call := range s.calls[since:] {
		if call.Operation == operation && (match == nil || match(call.Args)) {
			n++
		}
	}
	return n
}

// readOf matches a read of the remote id, as pull's third argument.
func tdReadOf(remoteID string) func(args []any) bool {
	return func(args []any) bool { return len(args) > 0 && args[0] == remoteID }
}

// setPull sets a pull request as the provider holds it.
func (s *tdSource) setPull(pull *cstore.RemotePull) {
	s.mu.Lock()
	defer s.mu.Unlock()
	if _, ok := s.pulls[pull.RemoteID]; !ok {
		s.order = append(s.order, pull.RemoteID)
	}
	s.pulls[pull.RemoteID] = tdClone(pull)
}

// edit changes the provider's pull request of the remote id in place.
func (s *tdSource) edit(remoteID string, change func(pull *cstore.RemotePull)) {
	s.mu.Lock()
	defer s.mu.Unlock()
	change(s.pulls[remoteID])
}

// pull is a copy of the provider's pull request of the remote id.
func (s *tdSource) pull(remoteID string) *cstore.RemotePull {
	s.mu.Lock()
	defer s.mu.Unlock()
	return tdClone(s.pulls[remoteID])
}

// rule is the provider's rule of the pull request with its members sorted; nil for none.
func (s *tdSource) rule(remoteID string) *tdRule {
	s.mu.Lock()
	defer s.mu.Unlock()
	found, ok := s.rules[remoteID]
	if !ok {
		return nil
	}
	members := slices.Clone(found.Members)
	slices.Sort(members)
	return &tdRule{Required: found.Required, Members: members, Overridden: found.Overridden}
}

func (s *tdSource) counts() (publish, merge, labels, comments, requests, reruns int) {
	s.mu.Lock()
	defer s.mu.Unlock()
	return s.publishCount, s.mergeCount, s.labelCount, s.commentCount, s.requestCount, len(s.reruns)
}

func (s *tdSource) merges() int {
	_, merges, _, _, _, _ := s.counts()
	return merges
}

func (s *tdSource) head(string) string { return s.branchSHA }

// approve approves the current head as one provider identity, as a reviewer would.
func (s *tdSource) approve(remoteID, identity string) {
	s.mu.Lock()
	defer s.mu.Unlock()
	sha := s.pulls[remoteID].HeadSHA
	reviews := slices.DeleteFunc(slices.Clone(s.reviews[remoteID]), func(r sourceport.PullReview) bool { return r.Identity == identity })
	s.reviews[remoteID] = append(reviews, sourceport.PullReview{Identity: identity, State: sourceport.Approved, SHA: &sha})
}

// pushHuman adds a human commit on top of a pull request, as a person pushing to the branch would.
func (s *tdSource) pushHuman(remoteID string, identity, email *string) string {
	s.mu.Lock()
	defer s.mu.Unlock()
	const path = "docs/guide.md"
	current := s.pulls[remoteID]
	head := tdSHA("human-" + current.HeadSHA + path)
	s.parents[head] = []string{current.HeadSHA}
	var files [][2]string
	found := false
	if snapshot := s.snapshots[current.HeadSHA]; snapshot != nil {
		for _, file := range snapshot.Files {
			content := ""
			if file.Content != nil {
				content = *file.Content
			}
			if file.Path == path {
				content += "Human edit.\n"
				found = true
			}
			files = append(files, [2]string{file.Path, content})
		}
	}
	if !found {
		files = append(files, [2]string{path, "Human edit.\n"})
	}
	s.snapshots[head] = tdSnapshot(files, head)
	s.commitAuthors[head] = tdAuthor{Identity: identity, Email: email}
	if _, ok := s.refs[current.Branch]; ok {
		s.refs[current.Branch] = head
	}
	current.HeadSHA = head
	for i := range current.Checks {
		current.Checks[i].HeadSHA = head
	}
	return head
}

// ciRunning keeps the required CI of the pull request running.
func (s *tdSource) ciRunning(remoteID string) {
	s.edit(remoteID, func(pull *cstore.RemotePull) {
		for i := range pull.Checks {
			pull.Checks[i].Status = "pending"
		}
	})
}

func (s *tdSource) Probe(_ context.Context, connection sourceport.Target, _ sourceport.Credential) (*sourceport.ProbeResult, error) {
	answer, err := s.through("probe", nil, func() (any, error) {
		s.mu.Lock()
		defer s.mu.Unlock()
		repository := strings.ToLower(connection.Repository)
		return &sourceport.ProbeResult{RepositoryID: string(connection.Provider) + ":fixture:" + repository,
			Repository: repository, BranchSHA: s.head(repository), CloneURL: "https://example.test/repository.git",
			Capabilities: tdCapabilities(s.canMerge), EnforcedChecks: []string{"test"}}, nil
	})
	return answerAs[*sourceport.ProbeResult](answer, err)
}

func tdCapabilities(canMerge bool) cstore.Capabilities {
	var capabilities cstore.Capabilities
	raw := `{"read":true,"publish":true,"checks":true,"review":true,"merge":false,"mergeStrategy":null,"reasons":[]}`
	if canMerge {
		raw = `{"read":true,"publish":true,"checks":true,"review":true,"merge":true,"mergeStrategy":"protected-head","reasons":[]}`
	}
	if err := json.Unmarshal([]byte(raw), &capabilities); err != nil {
		panic(err)
	}
	return capabilities
}

func (s *tdSource) VerifyReviewer(_ context.Context, _ cstore.SourceConnection, _ sourceport.Credential, identity string) (*sourceport.ReviewerCheck, error) {
	answer, err := s.through("verifyReviewer", []any{identity}, func() (any, error) {
		name := strings.TrimSpace(identity)
		yes := true
		return &sourceport.ReviewerCheck{Identity: "user:" + strings.ToLower(name), DisplayName: name, Person: &yes,
			Access: &yes, Reasons: []string{}}, nil
	})
	return answerAs[*sourceport.ReviewerCheck](answer, err)
}

func (s *tdSource) Snapshot(_ context.Context, _ cstore.SourceConnection, _ sourceport.Credential, sha string) (*rt.RuntimeSnapshot, error) {
	answer, err := s.through("snapshot", []any{sha}, func() (any, error) {
		s.mu.Lock()
		defer s.mu.Unlock()
		if snapshot := s.snapshots[sha]; snapshot != nil {
			return tdClone(snapshot), nil
		}
		return tdSnapshot(tdBaseFiles, sha), nil
	})
	return answerAs[*rt.RuntimeSnapshot](answer, err)
}

func (s *tdSource) Pull(_ context.Context, _ sourceport.Target, _ sourceport.Credential, remoteID string) (*cstore.RemotePull, error) {
	answer, err := s.through("pull", []any{remoteID}, func() (any, error) {
		s.mu.Lock()
		defer s.mu.Unlock()
		value := s.pulls[remoteID]
		if value == nil {
			return nil, domain.NewError(domain.NotFound)
		}
		return tdClone(value), nil
	})
	return answerAs[*cstore.RemotePull](answer, err)
}

func (s *tdSource) FindPull(_ context.Context, _ sourceport.Target, _ sourceport.Credential, branch string) (*cstore.RemotePull, error) {
	answer, err := s.through("findPull", []any{branch}, func() (any, error) {
		s.mu.Lock()
		defer s.mu.Unlock()
		for _, id := range s.order {
			if s.pulls[id].Branch == branch {
				return tdClone(s.pulls[id]), nil
			}
		}
		return nil, nil
	})
	return answerAs[*cstore.RemotePull](answer, err)
}

func (s *tdSource) BranchPulls(_ context.Context, _ cstore.SourceConnection, _ sourceport.Credential, branch string) ([]sourceport.BranchPull, error) {
	answer, err := s.through("branchPulls", []any{branch}, func() (any, error) {
		s.mu.Lock()
		defer s.mu.Unlock()
		out := []sourceport.BranchPull{}
		for _, id := range s.order {
			if s.pulls[id].Branch == branch {
				out = append(out, sourceport.BranchPull{RemoteID: id, Milo: true})
			}
		}
		return out, nil
	})
	return answerAs[[]sourceport.BranchPull](answer, err)
}

func (s *tdSource) ReadBranch(_ context.Context, _ cstore.SourceConnection, _ sourceport.Credential, branch string) (*string, error) {
	answer, err := s.through("readBranch", []any{branch}, func() (any, error) {
		s.mu.Lock()
		defer s.mu.Unlock()
		if ref, ok := s.refs[branch]; ok {
			return &ref, nil
		}
		for _, id := range s.order {
			if s.pulls[id].Branch == branch {
				head := s.pulls[id].HeadSHA
				return &head, nil
			}
		}
		return nil, nil
	})
	return answerAs[*string](answer, err)
}

func (s *tdSource) ContainsCommit(_ context.Context, _ cstore.SourceConnection, _ sourceport.Credential, version, commit string) (*bool, error) {
	answer, err := s.through("containsCommit", []any{version, commit}, func() (any, error) {
		s.mu.Lock()
		defer s.mu.Unlock()
		seen := map[string]bool{}
		unknown := false
		for pending := []string{version}; len(pending) > 0; {
			current := pending[len(pending)-1]
			pending = pending[:len(pending)-1]
			if current == commit {
				yes := true
				return &yes, nil
			}
			if seen[current] {
				continue
			}
			seen[current] = true
			if parents, ok := s.parents[current]; ok {
				pending = append(pending, parents...)
			} else {
				unknown = true
			}
		}
		if unknown {
			return nil, nil
		}
		no := false
		return &no, nil
	})
	return answerAs[*bool](answer, err)
}

func (s *tdSource) CIFailures(_ context.Context, _ cstore.SourceConnection, _ sourceport.Credential, _ *cstore.RemotePull, names []string) ([]sourceport.CIFailure, error) {
	answer, err := s.through("ciFailures", []any{names}, func() (any, error) {
		s.mu.Lock()
		defer s.mu.Unlock()
		out := []sourceport.CIFailure{}
		for _, name := range names {
			if text := s.ciFailureText[name]; text != "" {
				out = append(out, sourceport.CIFailure{Name: name, Text: text})
			}
		}
		return out, nil
	})
	return answerAs[[]sourceport.CIFailure](answer, err)
}

func (s *tdSource) RerunChecks(ctx context.Context, _ cstore.SourceConnection, _ sourceport.Credential, pull *cstore.RemotePull, names []string,
	authorize sourceport.Authorize) ([]string, error) {
	answer, err := s.through("rerunChecks", []any{pull, names}, func() (any, error) {
		if err := authorize(ctx); err != nil {
			return nil, err
		}
		s.mu.Lock()
		defer s.mu.Unlock()
		s.reruns = append(s.reruns, tdRerun{HeadSHA: pull.HeadSHA, Names: slices.Clone(names)})
		return slices.Clone(names), nil
	})
	return answerAs[[]string](answer, err)
}

func (s *tdSource) Publish(ctx context.Context, connection cstore.SourceConnection, _ sourceport.Credential, input sourceport.PublishInput,
	authorize sourceport.Authorize) (*cstore.RemotePull, error) {
	answer, err := s.through("publish", []any{input}, func() (any, error) {
		s.mu.Lock()
		if input.BaseSHA != s.head(connection.Repository) {
			s.mu.Unlock()
			return nil, domain.NewError(domain.Conflict)
		}
		var previous *cstore.RemotePull
		if input.ExpectedPull == nil {
			for _, id := range s.order {
				if s.pulls[id].Branch == input.Branch {
					previous = s.pulls[id]
					break
				}
			}
		} else {
			previous = s.pulls[*input.ExpectedPull]
			if previous == nil || previous.Branch != input.Branch {
				s.mu.Unlock()
				return nil, domain.NewError(domain.Conflict)
			}
		}
		var previousHead *string
		if previous != nil {
			previousHead = &previous.HeadSHA
		}
		if (previous != nil && previous.State != "open") ||
			(previousHead == nil) != (input.ExpectedHead == nil) ||
			(previousHead != nil && *previousHead != *input.ExpectedHead) {
			s.mu.Unlock()
			return nil, domain.NewError(domain.Conflict)
		}
		s.mu.Unlock()
		if err := authorize(ctx); err != nil {
			return nil, err
		}
		return nil, errors.New("the tick-duty fixture source publishes nothing")
	})
	return answerAs[*cstore.RemotePull](answer, err)
}

func (s *tdSource) SetTierLabel(ctx context.Context, _ cstore.SourceConnection, _ sourceport.Credential, pull *cstore.RemotePull, tier *reviewtier.Tier,
	authorize sourceport.Authorize) error {
	_, err := s.through("setTierLabel", []any{pull, tier}, func() (any, error) {
		s.mu.Lock()
		current := s.pulls[pull.RemoteID]
		if current.HeadSHA != pull.HeadSHA {
			s.mu.Unlock()
			return nil, domain.NewError(domain.Conflict)
		}
		s.mu.Unlock()
		if err := authorize(ctx); err != nil {
			return nil, err
		}
		s.mu.Lock()
		defer s.mu.Unlock()
		s.labelCount++
		labels := slices.DeleteFunc(slices.Clone(current.Labels), func(label string) bool { return strings.HasPrefix(label, "milo:review-") })
		if tier != nil {
			labels = append(labels, "milo:review-"+string(*tier))
		}
		current.Labels = labels
		return nil, nil
	})
	return err
}

func (s *tdSource) UpsertTierComment(ctx context.Context, _ cstore.SourceConnection, _ sourceport.Credential, pull *cstore.RemotePull, commentID *string, body string,
	authorize sourceport.Authorize) (string, error) {
	answer, err := s.through("upsertTierComment", []any{pull, commentID, body}, func() (any, error) {
		if !strings.Contains(body, "<!-- milo-review-tier -->") {
			return nil, domain.NewError(domain.InvalidInput)
		}
		if err := authorize(ctx); err != nil {
			return nil, err
		}
		s.mu.Lock()
		defer s.mu.Unlock()
		s.commentCount++
		id := "comment-" + pull.RemoteID
		if commentID != nil {
			id = *commentID
		}
		s.comments[pull.RemoteID] = sourceport.TierComment{ID: id, Body: body}
		return id, nil
	})
	return answerAs[string](answer, err)
}

func (s *tdSource) TierComment(_ context.Context, _ cstore.SourceConnection, _ sourceport.Credential, pull *cstore.RemotePull) (*sourceport.TierComment, error) {
	answer, err := s.through("tierComment", []any{pull}, func() (any, error) {
		s.mu.Lock()
		defer s.mu.Unlock()
		comment, ok := s.comments[pull.RemoteID]
		if !ok {
			return nil, nil
		}
		return &comment, nil
	})
	return answerAs[*sourceport.TierComment](answer, err)
}

func (s *tdSource) ReviewState(_ context.Context, connection cstore.SourceConnection, _ sourceport.Credential, pull *cstore.RemotePull, miloHeads []string) (*sourceport.PullReviewState, error) {
	answer, err := s.through("reviewState", []any{pull, miloHeads}, func() (any, error) {
		s.mu.Lock()
		defer s.mu.Unlock()
		current := s.pulls[pull.RemoteID]
		state := &sourceport.PullReviewState{HeadSHA: current.HeadSHA, Complete: true,
			Reviews: slices.Clone(s.reviews[pull.RemoteID]), Commits: []sourceport.PullCommit{},
			Requested: slices.Clone(s.requested[pull.RemoteID])}
		if state.Reviews == nil {
			state.Reviews = []sourceport.PullReview{}
		}
		if state.Requested == nil {
			state.Requested = []string{}
		}
		for sha := current.HeadSHA; sha != "" && !slices.Contains(miloHeads, sha) && sha != tdBase; {
			author := s.commitAuthors[sha]
			commit := sourceport.PullCommit{SHA: sha, AuthorIdentity: author.Identity, AuthorEmail: author.Email}
			parents, known := s.parents[sha]
			if known {
				commit.Parents = slices.Clone(parents)
				if commit.Parents == nil {
					commit.Parents = []string{}
				}
			}
			state.Commits = append(state.Commits, commit)
			sha = ""
			if len(parents) > 0 {
				sha = parents[0]
			}
		}
		if connection.Provider == "codecommit" {
			if rule, ok := s.rules[pull.RemoteID]; ok {
				state.Rule = &sourceport.ApprovalRule{Required: rule.Required, Members: slices.Clone(rule.Members), Overridden: rule.Overridden}
			}
		}
		return state, nil
	})
	return answerAs[*sourceport.PullReviewState](answer, err)
}

func (s *tdSource) RequestReview(ctx context.Context, connection cstore.SourceConnection, _ sourceport.Credential, pull *cstore.RemotePull, request sourceport.ReviewRequest,
	authorize sourceport.Authorize) error {
	_, err := s.through("requestReview", []any{pull, request}, func() (any, error) {
		if err := authorize(ctx); err != nil {
			return nil, err
		}
		s.mu.Lock()
		defer s.mu.Unlock()
		s.requestCount++
		asked := make([]string, len(request.Reviewers))
		for i, reviewer := range request.Reviewers {
			asked[i] = reviewer.Identity
		}
		if connection.Provider == "codecommit" {
			s.requested[pull.RemoteID] = asked
			if request.Required == 0 {
				delete(s.rules, pull.RemoteID)
			} else {
				s.rules[pull.RemoteID] = tdRule{Required: request.Required, Members: slices.Clone(asked)}
			}
		} else {
			merged := slices.Clone(s.requested[pull.RemoteID])
			for _, identity := range asked {
				if !slices.Contains(merged, identity) {
					merged = append(merged, identity)
				}
			}
			s.requested[pull.RemoteID] = merged
		}
		return nil, nil
	})
	return err
}

func (s *tdSource) WithdrawReview(ctx context.Context, connection cstore.SourceConnection, _ sourceport.Credential, pull *cstore.RemotePull, identities []string,
	authorize sourceport.Authorize) error {
	_, err := s.through("withdrawReview", []any{pull, identities}, func() (any, error) {
		s.mu.Lock()
		if s.pulls[pull.RemoteID].HeadSHA != pull.HeadSHA {
			s.mu.Unlock()
			return nil, domain.NewError(domain.Conflict)
		}
		s.mu.Unlock()
		if err := authorize(ctx); err != nil {
			return nil, err
		}
		s.mu.Lock()
		defer s.mu.Unlock()
		s.requestCount++
		remaining := slices.DeleteFunc(slices.Clone(s.requested[pull.RemoteID]), func(id string) bool { return slices.Contains(identities, id) })
		if len(remaining) > 0 {
			s.requested[pull.RemoteID] = remaining
		} else {
			delete(s.requested, pull.RemoteID)
		}
		if connection.Provider == "codecommit" {
			delete(s.rules, pull.RemoteID)
		}
		return nil, nil
	})
	return err
}

func (s *tdSource) Merge(ctx context.Context, connection cstore.SourceConnection, _ sourceport.Credential, pull *cstore.RemotePull, requiredCI []string,
	authorize sourceport.Authorize) error {
	_, err := s.through("merge", []any{pull, requiredCI}, func() (any, error) {
		if err := authorize(ctx); err != nil {
			return nil, err
		}
		s.mu.Lock()
		defer s.mu.Unlock()
		current := s.pulls[pull.RemoteID]
		if !s.canMerge || current.HeadSHA != pull.HeadSHA || current.BaseSHA != pull.BaseSHA ||
			!tdTrue(current.ProtectionSatisfied) || !tdTrue(current.ApprovalsSatisfied) || tdTrue(current.Conflict) ||
			s.head(connection.Repository) != pull.BaseSHA {
			return nil, domain.NewError(domain.Conflict)
		}
		s.mergeCount++
		current.State = "merged"
		return nil, nil
	})
	return err
}

func tdTrue(value *bool) bool { return value != nil && *value }

var _ sourceport.Closer = (*tdSource)(nil)

// ClosePull closes the open pull request without merging it and deletes its branch while it points at the pull
// request's head, each write authorized right before it is made; a merged one is refused with conflict.
func (s *tdSource) ClosePull(ctx context.Context, _ cstore.SourceConnection, _ sourceport.Credential, pull *cstore.RemotePull,
	authorize sourceport.Authorize) (bool, error) {
	answer, err := s.through("closePull", []any{pull}, func() (any, error) {
		s.mu.Lock()
		current := s.pulls[pull.RemoteID]
		var state cstore.RemotePullState
		if current != nil {
			state = current.State
		}
		s.mu.Unlock()
		switch {
		case current == nil:
			return nil, domain.NewError(domain.NotFound)
		case state == cstore.RemotePullStateMerged:
			return nil, domain.NewError(domain.Conflict)
		case state == cstore.Open:
			if err := authorize(ctx); err != nil {
				return nil, err
			}
			s.mu.Lock()
			current.State = cstore.RemotePullStateClosed
			s.mu.Unlock()
		}
		s.mu.Lock()
		gone := s.deleted[current.Branch]
		s.mu.Unlock()
		if gone {
			return true, nil
		}
		if err := authorize(ctx); err != nil {
			return nil, err
		}
		s.mu.Lock()
		defer s.mu.Unlock()
		if s.deleted == nil {
			s.deleted = map[string]bool{}
		}
		s.deleted[current.Branch] = true
		return true, nil
	})
	return answerAs[bool](answer, err)
}

func (s *tdSource) CancelMerge(ctx context.Context, _ cstore.SourceConnection, _ sourceport.Credential, pull *cstore.RemotePull,
	authorize sourceport.Authorize) error {
	_, err := s.through("cancelMerge", []any{pull}, func() (any, error) {
		if err := authorize(ctx); err != nil {
			return nil, err
		}
		s.mu.Lock()
		defer s.mu.Unlock()
		s.pulls[pull.RemoteID].MergeQueued = false
		return nil, nil
	})
	return err
}

// tdRunner is the world's runner with the TypeScript FixtureRunner's reviews and checks: every perspective low with
// the guide's first line as evidence, claiming the rubric's first fast lane, and every check passing.
type tdRunner struct {
	*fakeRunner
	mu       sync.Mutex
	reviews  int
	checks   int
	assessed map[string]bool
}

var _ runtimeplatform.Runner = (*tdRunner)(nil)

func newTDRunner() *tdRunner {
	return &tdRunner{fakeRunner: newFakeRunner(), assessed: map[string]bool{}}
}

func (r *tdRunner) Assess(ctx context.Context, input *jsjson.Object, lifecycle *runtimeplatform.Lifecycle) (*rt.RuntimeReviewResult, error) {
	if lifecycle != nil && (lifecycle.Detach != nil || lifecycle.Attach != "") {
		if lifecycle.Attach != "" {
			r.mu.Lock()
			known := r.assessed[lifecycle.Attach]
			r.mu.Unlock()
			if !known {
				return nil, &runtimeplatform.InfrastructureFailure{Code: domain.NotReady}
			}
		} else {
			if ctx.Err() != nil {
				return nil, domain.NewError(domain.Cancelled)
			}
			if lifecycle.Waiting != nil {
				if err := lifecycle.Waiting(ctx); err != nil {
					return nil, err
				}
			}
			if lifecycle.Detach != nil && lifecycle.Detach.Err() != nil {
				return nil, runtimeplatform.ErrWorkDetached
			}
			id, err := platform.RandomUUID()
			if err != nil {
				return nil, err
			}
			if lifecycle.Started != nil {
				if _, err := lifecycle.Started(ctx, id); err != nil {
					return nil, err
				}
			}
			r.mu.Lock()
			r.assessed[id] = true
			r.mu.Unlock()
		}
	}
	r.mu.Lock()
	r.reviews++
	r.mu.Unlock()
	return tdReview(input)
}

// tdReview is the fixture runner's controlled review of the input.
func tdReview(input *jsjson.Object) (*rt.RuntimeReviewResult, error) {
	files, _ := member(input, "snapshot", "files").([]any)
	if len(files) == 0 {
		return nil, errors.New("a review input without files")
	}
	file := files[0]
	for _, entry := range files {
		if textAt(entry, "path") == "docs/guide.md" {
			file = entry
			break
		}
	}
	quote := strings.Split(jsjson.Trim(textAt(file, "content")), "\n")[0]
	evidence := []any{jsjson.Obj("path", textAt(file, "path"), "digest", textAt(file, "digest"), "quote", quote)}
	var perspectives []any
	for _, perspective := range []string{"business", "complexity", "novelty", "verification"} {
		perspectives = append(perspectives, jsjson.Obj("perspective", perspective, "tier", "low",
			"reasons", []any{"Controlled fixture review."}, "evidence", evidence))
	}
	var fastLane any
	if lanes, _ := member(input, "rubric", "fastLanes").([]any); len(lanes) > 0 {
		fastLane = jsjson.Obj("name", textAt(lanes[0], "name"), "purposeMatches", true, "changeTypeMatches", true,
			"reason", "Fixture lane.")
	}
	review := jsjson.Obj("perspectives", perspectives, "similar", []any{}, "fixedCategories", []any{},
		"newStructure", false, "newIntegration", false, "newDependency", false,
		"weakening", jsjson.Obj("weakens", false, "reasons", []any{"Controlled fixture review found no weakening."}, "evidence", evidence),
		"defects", []any{}, "importance", "low", "importanceEvidence", evidence, "effects", []any{"documentation"},
		"fastLane", fastLane, "uncertainties", []any{})
	result := jsjson.Obj("review", review, "model", "fixture-only", "toolVersion", "fixture",
		"usage", jsjson.Obj("inputTokens", float64(1), "outputTokens", float64(1)))
	var out rt.RuntimeReviewResult
	if err := json.Unmarshal(jsjson.MustStringify(result), &out); err != nil {
		return nil, err
	}
	return &out, nil
}

func (r *tdRunner) Check(_ context.Context, input *jsjson.Object, _ *runtimeplatform.Lifecycle) (*rt.RuntimeCheckResult, error) {
	r.mu.Lock()
	r.checks++
	r.mu.Unlock()
	checks, _ := member(input, "checks").([]any)
	out := &rt.RuntimeCheckResult{Checks: []rt.RuntimeCheckResultCheck{}}
	for _, check := range checks {
		var command []string
		for _, part := range member(check, "command").([]any) {
			command = append(command, part.(string))
		}
		zero := int64(0)
		out.Checks = append(out.Checks, rt.RuntimeCheckResultCheck{Name: textAt(check, "name"), Command: command,
			Status: "passed", ExitCode: &zero, DurationMS: 1, Summary: "Passed controlled fixture."})
	}
	return out, nil
}

// tdObservingRunner is a tdRunner that reads a run's executions again, as a TypeScript test's runner.observe.
type tdObservingRunner struct {
	*tdRunner
	observe func(runID string) (runtimeplatform.Observation, error)
}

func (r *tdObservingRunner) Observe(_ context.Context, runID string, _ runtimeplatform.CollectedRounds) (runtimeplatform.Observation, error) {
	return r.observe(runID)
}

// tdWorld is a world seeded with the state a recorded TypeScript case began its first dispatcher pass with, over
// the fixture source and runner.
type tdWorld struct {
	*world
	source  *tdSource
	runner  *tdRunner
	rec     *recordedTestCase
	first   *recordedCall
	actor   *cstore.User
	project string
	pullID  string
	remote  string
	// head is the head the pull request was delivered with, as the case's f.pull keeps it.
	head string
}

type tdOptions struct {
	// Call and N name the recorded call whose starting state is seeded; the first dispatchPass when empty.
	Call string
	N    int
	// Runner replaces the fixture runner, such as a tdObservingRunner over it.
	Runner func(runner *tdRunner) runtimeplatform.Runner
}

// tdNew is the world of the recorded case whose name holds name.
func tdNew(t *testing.T, name string, options tdOptions) *tdWorld {
	t.Helper()
	rec := recordedTest(t, name)
	if options.Call == "" {
		options.Call = "dispatchPass"
	}
	first := rec.call(t, options.Call, options.N)
	source, runner := newTDSource(), newTDRunner()
	var used runtimeplatform.Runner = runner
	if options.Runner != nil {
		used = options.Runner(runner)
	}
	w := newWorld(t, worldOptions{Now: first.Now, Configure: func(d *platform.Dependencies) {
		d.Source = source
		d.Runner = used
	}})
	t.Cleanup(runner.release)
	seedState(t, w.store, recordedFixture(t), first)
	tw := &tdWorld{world: w, source: source, runner: runner, rec: rec, first: first}
	tw.actor = w.user("admin")
	projects := w.list("projects")
	if len(projects) != 1 {
		t.Fatalf("%d projects seeded, want one", len(projects))
	}
	tw.project = textAt(projects[0], "id")
	if pulls := w.list("pulls"); len(pulls) > 0 {
		// The case's pull request is its first delivered one: the fixture provider numbers pull requests in the order
		// they were opened.
		sort.SliceStable(pulls, func(i, j int) bool {
			a, _ := strconv.Atoi(textAt(pulls[i], "remote", "remoteId"))
			b, _ := strconv.Atoi(textAt(pulls[j], "remote", "remoteId"))
			return a < b
		})
		tw.pullID = textAt(pulls[0], "id")
		tw.remote = textAt(pulls[0], "remote", "remoteId")
	}
	tw.seedProvider(t)
	if tw.remote != "" {
		tw.head = tw.recordedHead(t)
	}
	return tw
}

// tdReviewState is a recorded reviewState answer.
type tdReviewState struct {
	HeadSHA string `json:"headSha"`
	Reviews []struct {
		Identity string  `json:"identity"`
		State    string  `json:"state"`
		SHA      *string `json:"sha"`
		Bot      bool    `json:"bot"`
	} `json:"reviews"`
	Commits []struct {
		SHA            string   `json:"sha"`
		AuthorIdentity *string  `json:"authorIdentity"`
		AuthorEmail    *string  `json:"authorEmail"`
		Parents        []string `json:"parents"`
	} `json:"commits"`
	Requested []string `json:"requested"`
	Rule      *struct {
		Required   int      `json:"required"`
		Members    []string `json:"members"`
		Overridden bool     `json:"overridden"`
	} `json:"rule"`
}

// seedProvider sets the fixture provider to what the TypeScript provider answered in the seeded call: each pull
// request as its first read answered, its reviews, requests, commits and rule as the first review state read before
// any write of the call answered, its tier comment, the target head, and the snapshots the case read. A pull request
// the call did not read is taken as its record shows it.
func (tw *tdWorld) seedProvider(t *testing.T) {
	t.Helper()
	s := tw.source
	written := map[string]bool{}
	ruled := map[string]bool{}
	for _, port := range tw.first.Ports {
		if port.Port != "source" || port.Failure != nil || port.Pending {
			continue
		}
		var args []json.RawMessage
		_ = json.Unmarshal(port.Args, &args)
		remoteOf := func() string {
			if len(args) < 3 {
				return ""
			}
			var id string
			if json.Unmarshal(args[2], &id) == nil {
				return id
			}
			var pull struct {
				RemoteID string `json:"remoteId"`
			}
			_ = json.Unmarshal(args[2], &pull)
			return pull.RemoteID
		}
		switch port.Operation {
		case "probe":
			var probe struct {
				BranchSHA string `json:"branchSha"`
			}
			if json.Unmarshal(port.Answer, &probe) == nil && probe.BranchSHA != "" {
				s.branchSHA = probe.BranchSHA
			}
		case "pull":
			var pull cstore.RemotePull
			if err := json.Unmarshal(port.Answer, &pull); err != nil {
				t.Fatal(err)
			}
			if _, ok := s.pulls[pull.RemoteID]; !ok {
				s.setPull(&pull)
			}
		case "requestReview", "withdrawReview":
			written[remoteOf()] = true
		case "reviewState":
			remote := remoteOf()
			var state tdReviewState
			if err := json.Unmarshal(port.Answer, &state); err != nil {
				t.Fatal(err)
			}
			for _, commit := range state.Commits {
				if _, ok := s.commitAuthors[commit.SHA]; !ok {
					s.commitAuthors[commit.SHA] = tdAuthor{Identity: commit.AuthorIdentity, Email: commit.AuthorEmail}
				}
				if _, ok := s.parents[commit.SHA]; !ok && commit.Parents != nil {
					s.parents[commit.SHA] = commit.Parents
				}
			}
			if ruled[remote] || written[remote] {
				continue
			}
			ruled[remote] = true
			for _, review := range state.Reviews {
				s.reviews[remote] = append(s.reviews[remote], sourceport.PullReview{Identity: review.Identity,
					State: sourceport.ReviewState(review.State), SHA: review.SHA, Bot: review.Bot})
			}
			if len(state.Requested) > 0 {
				s.requested[remote] = state.Requested
			}
			if state.Rule != nil {
				s.rules[remote] = tdRule{Required: state.Rule.Required, Members: state.Rule.Members, Overridden: state.Rule.Overridden}
			}
		case "tierComment":
			var comment *struct {
				ID   string `json:"id"`
				Body string `json:"body"`
			}
			if json.Unmarshal(port.Answer, &comment) == nil && comment != nil {
				if _, ok := s.comments[remoteOf()]; !ok {
					s.comments[remoteOf()] = sourceport.TierComment{ID: comment.ID, Body: comment.Body}
				}
			}
		case "upsertTierComment":
			if remote := remoteOf(); remote != "" {
				if _, ok := s.comments[remote]; !ok {
					written["comment:"+remote] = true
				}
			}
		}
	}
	// A comment the call wrote before it read one is the call's own: the provider had the record's.
	for key := range written {
		if remote, ok := strings.CutPrefix(key, "comment:"); ok {
			delete(s.comments, remote)
		}
	}
	for _, record := range tw.list("pulls") {
		remote := textAt(record, "remote", "remoteId")
		if _, ok := s.pulls[remote]; !ok {
			var pull cstore.RemotePull
			if err := json.Unmarshal(jsjson.MustStringify(member(record, "remote")), &pull); err != nil {
				t.Fatal(err)
			}
			s.setPull(&pull)
		}
		// A pull request whose review state the call did not read before writing has the rule Milo recorded it
		// gave the provider.
		if !ruled[remote] {
			if required, _ := member(record, "providerReview", "required").(float64); required > 0 {
				var identities []string
				for _, identity := range member(record, "providerReview", "identities").([]any) {
					identities = append(identities, identity.(string))
				}
				project := tw.record("projects", textAt(record, "projectId"))
				if textAt(project, "connection", "provider") == "codecommit" {
					s.rules[remote] = tdRule{Required: int(required), Members: identities}
				}
				s.requested[remote] = slices.Clone(identities)
			}
		}
		if _, ok := s.comments[remote]; !ok {
			if id := textAt(record, "tierComment", "id"); id != "" {
				s.comments[remote] = sourceport.TierComment{ID: id, Body: "<!-- milo-review-tier -->"}
			}
		}
		// Milo's own heads were published on the target the record names.
		for _, head := range []string{textAt(record, "remote", "headSha"), textAt(record, "publishedHeadSha")} {
			if _, ok := s.parents[head]; head != "" && !ok {
				if _, human := s.commitAuthors[head]; !human {
					s.parents[head] = []string{textAt(record, "remote", "baseSha")}
				}
			}
		}
	}
	for _, call := range tw.rec.Calls {
		for _, port := range call.Ports {
			if port.Port == "source" && port.Operation == "snapshot" && port.Failure == nil {
				var snapshot rt.RuntimeSnapshot
				if json.Unmarshal(port.Answer, &snapshot) == nil && snapshot.SHA != "" {
					if _, ok := s.snapshots[snapshot.SHA]; !ok {
						s.snapshots[snapshot.SHA] = &snapshot
					}
				}
			}
		}
	}
}

// recordedHead is the head the case's pull request was delivered with: Milo's published head.
func (tw *tdWorld) recordedHead(t *testing.T) string {
	t.Helper()
	record := tw.pullRecord()
	if head := textAt(record, "publishedHeadSha"); head != "" {
		return head
	}
	return textAt(record, "remote", "headSha")
}

// pullRecord is the stored record of the case's pull request.
func (tw *tdWorld) pullRecord() *jsjson.Object {
	tw.t.Helper()
	return tw.record("pulls", tw.pullID)
}

// rule is the provider's rule of the case's pull request.
func (tw *tdWorld) rule() *tdRule { return tw.source.rule(tw.remote) }

// tdPassesOf are scheduled dispatcher passes a minute apart from the clock's instant, as EventBridge Scheduler starts
// them, one at a time, each answering dispatched; each scheduled() of a TypeScript case has its own leases and
// conductors.
type tdPassesOf struct {
	tw         *tdWorld
	leases     *fakeLeases
	conductors *fakeConductors
	next       int64
	before     func(at int64)
}

func (tw *tdWorld) scheduled() *tdPassesOf {
	return &tdPassesOf{tw: tw, leases: newFakeLeases(tw.clock, 0), conductors: newFakeConductors(), next: tw.clock.Now()}
}

// run runs count passes.
func (p *tdPassesOf) run(count int) {
	p.tw.t.Helper()
	for range count {
		at := max(p.next, p.tw.clock.Now())
		p.tw.clock.Set(at)
		if p.before != nil {
			p.before(at)
		}
		app := Application{Store: p.leases, Services: p.tw.services}
		answer, err := DispatchPass(context.Background(), app, p.conductors, PassOptions{Now: p.tw.clock.Now,
			TelemetryWait: Wait(0), ScheduledAt: MS(at), Sleep: p.tw.sleep})
		if err != nil || answer.Status != Dispatched {
			p.tw.t.Fatalf("a scheduled pass answered %v, %v; want dispatched", answer, err)
		}
		p.next = at + tdMinute
	}
}

// sleep is a scheduled pass's wait on the test clock, as the TypeScript case's sleep moves its clock: the work a
// tick started beside itself (definition reads, ticket write-back, control jobs) lands within the TypeScript event
// loop's turn before the clock moves, so a wait that this work ends (wake) ends without moving the clock once that
// work has settled, as it does at once in the TypeScript case. Any other wait moves the clock by what it waits.
func (tw *tdWorld) sleep(_ context.Context, ms float64, wake <-chan struct{}) {
	if wake != nil {
		deadline := time.Now().Add(5 * time.Second)
		quietSince := time.Time{}
		for time.Now().Before(deadline) {
			select {
			case <-wake:
				return
			default:
			}
			if tw.services.Loop.Quiet() {
				if quietSince.IsZero() {
					quietSince = time.Now()
				} else if time.Since(quietSince) > 50*time.Millisecond {
					break
				}
			} else {
				quietSince = time.Time{}
			}
			time.Sleep(2 * time.Millisecond)
		}
	}
	tw.clock.Add(int64(ms))
}

// tick runs the runs service's queued work to its end, as f.runs.tick() and f.runs.idle() do.
func (tw *tdWorld) tick() {
	tw.t.Helper()
	ctx := context.Background()
	if err := tw.services.Runs.Tick(ctx); err != nil {
		tw.t.Fatal(err)
	}
	if err := tw.services.Runs.Idle(ctx); err != nil {
		tw.t.Fatal(err)
	}
}

// tdHolds watches the provider's rule writes from now on: the instant each pull request's rule first needed two
// approvals, and how many writes were made (watchHolds).
type tdHolds struct {
	mu    sync.Mutex
	held  map[string]int64
	calls int
}

func (tw *tdWorld) watchHolds() *tdHolds {
	holds := &tdHolds{held: map[string]int64{}}
	tw.source.wrap("requestReview", func(_ []any, next func() (any, error)) (any, error) {
		holds.mu.Lock()
		holds.calls++
		holds.mu.Unlock()
		answer, err := next()
		if err != nil {
			return answer, err
		}
		tw.source.mu.Lock()
		rules := map[string]tdRule{}
		for remote, rule := range tw.source.rules {
			rules[remote] = rule
		}
		tw.source.mu.Unlock()
		holds.mu.Lock()
		defer holds.mu.Unlock()
		for remote, rule := range rules {
			if _, ok := holds.held[remote]; !ok && rule.Required == 2 {
				holds.held[remote] = tw.clock.Now()
			}
		}
		return answer, err
	})
	return holds
}

// at is when the pull request's rule first needed two approvals; the test fails when it never did.
func (h *tdHolds) at(t *testing.T, remote string) int64 {
	t.Helper()
	h.mu.Lock()
	defer h.mu.Unlock()
	at, ok := h.held[remote]
	if !ok {
		t.Fatalf("the rule of %s never needed two approvals", remote)
	}
	return at
}

func (h *tdHolds) count() int {
	h.mu.Lock()
	defer h.mu.Unlock()
	return h.calls
}

// tdWantRule fails unless the rule is want (nil for none).
func tdWantRule(t *testing.T, got *tdRule, want *tdRule) {
	t.Helper()
	if (got == nil) != (want == nil) || (got != nil && (got.Required != want.Required || got.Overridden != want.Overridden ||
		!slices.Equal(got.Members, want.Members))) {
		t.Fatalf("rule %+v, want %+v", got, want)
	}
}

// tdRequired fails unless a rule needing required approvals is there (toMatchObject({ required })).
func tdRequired(t *testing.T, got *tdRule, required int) {
	t.Helper()
	if got == nil || got.Required != required {
		t.Fatalf("rule %+v, want one needing %d approvals", got, required)
	}
}

// tdRequiredOrZero is rule()?.required ?? 0.
func tdRequiredOrZero(rule *tdRule) int {
	if rule == nil {
		return 0
	}
	return rule.Required
}

var tdPool = []string{"user:alice", "user:bob"}

// tdMatch fails unless value has every member want (JSON) has, as toMatchObject compares: objects by the members
// expected, arrays element by element at the same length, everything else equal.
func tdMatch(t *testing.T, what string, value any, want string) {
	t.Helper()
	expected, err := jsjson.Parse(want)
	if err != nil {
		t.Fatal(err)
	}
	if !tdMatches(value, expected) {
		t.Fatalf("%s is %s, want it to match %s", what, asJSON(value), want)
	}
}

func tdMatches(value, expected any) bool {
	switch want := expected.(type) {
	case *jsjson.Object:
		object, ok := value.(*jsjson.Object)
		if !ok {
			return false
		}
		for _, key := range want.Keys() {
			wanted, _ := want.Get(key)
			got, has := object.Get(key)
			if !has && wanted != nil {
				return false
			}
			if !tdMatches(got, wanted) {
				return false
			}
		}
		return true
	case []any:
		array, ok := value.([]any)
		if !ok || len(array) != len(want) {
			return false
		}
		for i := range want {
			if !tdMatches(array[i], want[i]) {
				return false
			}
		}
		return true
	default:
		return asJSON(value) == asJSON(expected)
	}
}

// tdNull is whether the member is absent or null (`?? null` toBeNull).
func tdNull(value any) bool { return value == nil }

// addUser adds a user as the fixture's addUser does.
func (tw *tdWorld) addUser(id string) *cstore.User {
	tw.t.Helper()
	now := float64(tw.clock.Now())
	tw.put("users", jsjson.Obj("id", id, "projectId", "installation", "revision", float64(0), "createdAt", now,
		"updatedAt", now, "name", id, "operator", false, "enabled", true))
	return tw.user(id)
}

// member sets the user's role in the case's project as actor (nil removes the member).
func (tw *tdWorld) member(actor *cstore.User, userID string, role cstore.RoleEnum) {
	tw.t.Helper()
	var chosen *cstore.RoleEnum
	if role != "" {
		chosen = &role
	}
	if err := tw.services.Projects.Member(context.Background(), actor, tw.project, userID, chosen, nil); err != nil {
		tw.t.Fatalf("member %s %q: %v", userID, role, err)
	}
}

// reviewer links the member to a provider identity, or removes the link with an empty identity.
func (tw *tdWorld) reviewer(userID, identity string, emails ...string) {
	tw.t.Helper()
	input := projectshandler.ReviewerInput{CommitEmails: emails}
	if identity != "" {
		input.Identity = &identity
	}
	if input.CommitEmails == nil {
		input.CommitEmails = []string{}
	}
	if _, err := tw.services.Projects.Reviewer(context.Background(), tw.actor, tw.project, userID, input); err != nil {
		tw.t.Fatalf("reviewer %s: %v", userID, err)
	}
}

// policyOf is the active policy of the case's project: the one the recorded state holds active.
func (tw *tdWorld) activePolicy() *jsjson.Object {
	tw.t.Helper()
	for _, policy := range tw.list("policies") {
		if textAt(policy, "status") == "active" {
			return policy
		}
	}
	tw.t.Fatal("no active policy")
	return nil
}

// pausePolicy pauses the policy as the administrator does.
func (tw *tdWorld) pausePolicy(id string) {
	tw.t.Helper()
	policy := tw.record("policies", id)
	revision, _ := policy.Number("revision")
	if _, err := tw.services.Automation.Pause(context.Background(), tw.actor, tw.project, id, revision); err != nil {
		tw.t.Fatal(err)
	}
}

// cancelRequest cancels the case's request in the store, as the case's atomic write does.
func (tw *tdWorld) cancelRequest() {
	tw.t.Helper()
	requests := tw.list("requests")
	if len(requests) != 1 {
		tw.t.Fatalf("%d requests, want one", len(requests))
	}
	tw.edit("requests", textAt(requests[0], "id"), func(record *jsjson.Object) { record.Set("state", "cancelled") })
}

// raise raises the pull request's tier floor as actor.
func (tw *tdWorld) raise(actor *cstore.User, tier string) *jsjson.Object {
	tw.t.Helper()
	pull, err := tw.services.Automation.Raise(context.Background(), actor, tw.project, tw.pullID, jsjson.Obj("tier", tier))
	if err != nil {
		tw.t.Fatalf("raise to %s: %v", tier, err)
	}
	return pull.Object
}

// runsOf are the stored runs of the case's project.
func (tw *tdWorld) runsOf() []*jsjson.Object {
	tw.t.Helper()
	var out []*jsjson.Object
	for _, run := range tw.list("runs") {
		if textAt(run, "projectId") == tw.project {
			out = append(out, run)
		}
	}
	return out
}

// pullTasks are the runs of a task of the case's pull request at head.
func (tw *tdWorld) pullTasks(head string) []*jsjson.Object {
	var out []*jsjson.Object
	for _, run := range tw.runsOf() {
		if textAt(run, "pullTask", "pullId") == tw.pullID && textAt(run, "pullTask", "headSha") == head {
			out = append(out, run)
		}
	}
	return out
}

// judged is whether the pull request's judgment stands judged.
func (tw *tdWorld) judged() bool {
	return textAt(tw.pullRecord(), "tierJudgment", "status") == "judged"
}

// isCurrent is the automation's IsCurrent of the stored pull request.
func (tw *tdWorld) isCurrent() bool {
	tw.t.Helper()
	pull := tw.pullValue()
	current, err := tw.services.Automation.IsCurrent(context.Background(), pull)
	if err != nil {
		tw.t.Fatal(err)
	}
	return current
}

func (tw *tdWorld) pullValue() *controlhandler.Pull {
	tw.t.Helper()
	record := tw.pullRecord()
	return &controlhandler.Pull{Value: decodedAs[cstore.PullsClass](tw.t, "pulls", record), Object: record}
}

// tdReasons is the pull request's merge reasons joined by new lines.
func tdReasons(record *jsjson.Object) string {
	reasons, _ := member(record, "mergeReasons").([]any)
	var lines []string
	for _, reason := range reasons {
		lines = append(lines, reason.(string))
	}
	return strings.Join(lines, "\n")
}

// tdRecords are the store's records of the kind by id, as JSON texts.
func (tw *tdWorld) storeText(kind store.Kind, id string) string { return asJSON(tw.record(kind, id)) }

// ops are the operations called since the mark, each with its first argument when it is a remote id.
func (s *tdSource) ops(since int) string {
	s.mu.Lock()
	defer s.mu.Unlock()
	var out []string
	for _, call := range s.calls[since:] {
		label := call.Operation
		if len(call.Args) > 0 {
			switch arg := call.Args[0].(type) {
			case string:
				label += "(" + arg[:min(len(arg), 8)] + ")"
			case *cstore.RemotePull:
				label += "(" + arg.RemoteID + ")"
			}
		}
		out = append(out, label)
	}
	return strings.Join(out, " ")
}
