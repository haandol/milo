package main

import (
	"context"
	"encoding/json"
	"slices"
	"strconv"
	"strings"
	"sync"

	sourceport "github.com/haandol/milo/server/internal/connectors/source"
	rt "github.com/haandol/milo/server/internal/contract/runtime"
	cstore "github.com/haandol/milo/server/internal/contract/store"
	"github.com/haandol/milo/server/internal/domain"
	"github.com/haandol/milo/server/internal/domain/reviewtier"
)

// capabilityOverride is what a test makes the provider answer for one repository's capabilities until it
// confirms them again; a capability it does not name keeps the provider's answer.
type capabilityOverride struct {
	Checks *cstore.Nullable[bool]
	Review *cstore.Nullable[bool]
	Merge  *cstore.Nullable[bool]
}

// source is a deterministic provider substitute: every repository's default branch is at base unless a test
// moves it, publications and merges change only the fixture's state, and it never reaches a provider. It does
// not establish real provider acceptance.
type source struct {
	mu sync.Mutex
	// branches are repositories' own default-branch heads; others are at base.
	branches  map[string]string
	pulls     map[string]*cstore.RemotePull
	snapshots map[string]*rt.RuntimeSnapshot
	// parents are versions' parents; a version missing here has history the provider cannot answer.
	parents map[string][]string
	// refs are branch heads that differ from their pull request's head.
	refs          map[string]string
	commitAuthors map[string][2]*string
	reviews       map[string][]sourceport.PullReview
	requested     map[string][]string
	comments      map[string]sourceport.TierComment
	publishCount  int
	// losePublishResponse loses the answer of a publication that took place.
	losePublishResponse bool
	// unfindable are branches whose pull request the provider cannot find.
	unfindable map[string]bool
	// lateCommits are commits whose snapshot the provider cannot read yet.
	lateCommits map[string]bool
	overrides   map[string]capabilityOverride
	// files are the files every repository holds at its base.
	files map[string]string
	// mergeCount counts merges; lastPublish is the last publication's input.
	mergeCount  int
	lastPublish *sourceport.PublishInput
	// cannotMerge answers every repository without the conditional merge, which then refuses.
	cannotMerge bool
}

func newSource() *source {
	return &source{
		branches: map[string]string{}, pulls: map[string]*cstore.RemotePull{},
		snapshots: map[string]*rt.RuntimeSnapshot{base: snapshot(baseFiles(), base)},
		parents:   map[string][]string{base: {}}, refs: map[string]string{}, commitAuthors: map[string][2]*string{},
		reviews: map[string][]sourceport.PullReview{}, requested: map[string][]string{},
		comments: map[string]sourceport.TierComment{}, unfindable: map[string]bool{}, lateCommits: map[string]bool{},
		overrides: map[string]capabilityOverride{}, files: baseFiles(),
	}
}

// baseFiles are the files every repository holds at its base.
func (s *source) baseFiles() map[string]string { return with(s.files, nil) }

// setBaseFiles replaces files of the base, which every repository then holds there.
func (s *source) setBaseFiles(files map[string]string) {
	s.mu.Lock()
	defer s.mu.Unlock()
	s.files = with(s.files, files)
	s.snapshots[base] = snapshot(s.files, base)
}

var _ sourceport.Port = (*source)(nil)

func refused(code domain.Code) error { return domain.NewError(code) }

func (s *source) head(repository string) string {
	if head, ok := s.branches[strings.ToLower(repository)]; ok {
		return head
	}
	return base
}

// Probe answers the repository at its head with every capability, except that a repository named
// team/degraded-* can only be read and a test's override replaces what it names.
func (s *source) Probe(_ context.Context, connection sourceport.Target, _ sourceport.Credential) (*sourceport.ProbeResult, error) {
	s.mu.Lock()
	defer s.mu.Unlock()
	strategy := cstore.ProtectedHead
	capabilities := cstore.Capabilities{Read: yes(), Publish: yes(), Checks: yes(), Review: cstore.Of(true), Merge: yes(),
		MergeStrategy: &strategy, Reasons: []string{}}
	if s.cannotMerge {
		capabilities.Merge, capabilities.MergeStrategy = boolean(false), nil
	}
	if strings.HasPrefix(connection.Repository, "team/degraded-") {
		capabilities = cstore.Capabilities{Read: yes(), Publish: nil, Checks: boolean(false), Merge: boolean(false),
			MergeStrategy: nil, Reasons: []string{"검사 조회 권한과 대상 브랜치 보호 설정을 확인해 주세요."}}
	}
	if override, ok := s.overrides[connection.Repository]; ok {
		pointer := func(value *cstore.Nullable[bool]) *bool {
			if flag, present := value.Get(); present {
				return &flag
			}
			return nil
		}
		if override.Checks != nil {
			capabilities.Checks = pointer(override.Checks)
		}
		if override.Merge != nil {
			capabilities.Merge = pointer(override.Merge)
		}
		if override.Review != nil {
			capabilities.Review = *override.Review
		}
	}
	repository := strings.ToLower(connection.Repository)
	return &sourceport.ProbeResult{
		RepositoryID: string(connection.Provider) + ":fixture:" + repository, Repository: repository,
		BranchSHA: s.head(connection.Repository), CloneURL: "https://example.test/repository.git",
		Capabilities: capabilities, EnforcedChecks: []string{"test"},
	}, nil
}

// VerifyReviewer answers every entered name as one person with repository access.
func (s *source) VerifyReviewer(_ context.Context, _ cstore.SourceConnection, _ sourceport.Credential, identity string) (*sourceport.ReviewerCheck, error) {
	name := strings.TrimSpace(identity)
	return &sourceport.ReviewerCheck{Identity: "user:" + strings.ToLower(name), DisplayName: name, Person: yes(), Access: yes(),
		Reasons: []string{}}, nil
}

func (s *source) Snapshot(_ context.Context, _ cstore.SourceConnection, _ sourceport.Credential, commit string) (*rt.RuntimeSnapshot, error) {
	s.mu.Lock()
	defer s.mu.Unlock()
	if s.lateCommits[commit] {
		return nil, refused(domain.ProviderUnavailable)
	}
	if value, ok := s.snapshots[commit]; ok {
		return clone(value), nil
	}
	return snapshot(s.files, commit), nil
}

func (s *source) Pull(_ context.Context, _ sourceport.Target, _ sourceport.Credential, id string) (*cstore.RemotePull, error) {
	s.mu.Lock()
	defer s.mu.Unlock()
	value, ok := s.pulls[id]
	if !ok {
		return nil, refused(domain.NotFound)
	}
	return clone(value), nil
}

// ordered are the pull requests in the order they were made.
func (s *source) ordered() []*cstore.RemotePull {
	ids := make([]string, 0, len(s.pulls))
	for id := range s.pulls {
		ids = append(ids, id)
	}
	slices.SortFunc(ids, func(a, b string) int {
		x, errX := strconv.Atoi(a)
		y, errY := strconv.Atoi(b)
		if errX == nil && errY == nil {
			return x - y
		}
		return strings.Compare(a, b)
	})
	pulls := make([]*cstore.RemotePull, len(ids))
	for i, id := range ids {
		pulls[i] = s.pulls[id]
	}
	return pulls
}

func (s *source) FindPull(_ context.Context, _ sourceport.Target, _ sourceport.Credential, branch string) (*cstore.RemotePull, error) {
	s.mu.Lock()
	defer s.mu.Unlock()
	if s.unfindable[branch] {
		return nil, refused(domain.ProviderUnavailable)
	}
	for _, pull := range s.ordered() {
		if pull.Branch == branch {
			return clone(pull), nil
		}
	}
	return nil, nil
}

// BranchPulls lists the branch's pull requests; every one was opened by the connection's own identity.
func (s *source) BranchPulls(_ context.Context, _ cstore.SourceConnection, _ sourceport.Credential, branch string) ([]sourceport.BranchPull, error) {
	s.mu.Lock()
	defer s.mu.Unlock()
	listed := []sourceport.BranchPull{}
	for _, pull := range s.ordered() {
		if pull.Branch == branch {
			listed = append(listed, sourceport.BranchPull{RemoteID: pull.RemoteID, Milo: true})
		}
	}
	return listed, nil
}

func (s *source) ReadBranch(_ context.Context, _ cstore.SourceConnection, _ sourceport.Credential, branch string) (*string, error) {
	s.mu.Lock()
	defer s.mu.Unlock()
	if head, ok := s.refs[branch]; ok {
		return text(head), nil
	}
	for _, pull := range s.ordered() {
		if pull.Branch == branch {
			return text(pull.HeadSHA), nil
		}
	}
	return nil, nil
}

func (s *source) ContainsCommit(_ context.Context, _ cstore.SourceConnection, _ sourceport.Credential, version, commit string) (*bool, error) {
	s.mu.Lock()
	defer s.mu.Unlock()
	seen := map[string]bool{}
	unknown := false
	for pending := []string{version}; len(pending) > 0; {
		current := pending[len(pending)-1]
		pending = pending[:len(pending)-1]
		if current == commit {
			return yes(), nil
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
	return boolean(false), nil
}

func (s *source) CIFailures(context.Context, cstore.SourceConnection, sourceport.Credential, *cstore.RemotePull, []string) ([]sourceport.CIFailure, error) {
	return []sourceport.CIFailure{}, nil
}

func (s *source) RerunChecks(ctx context.Context, _ cstore.SourceConnection, _ sourceport.Credential, _ *cstore.RemotePull, names []string,
	authorize sourceport.Authorize) ([]string, error) {
	if err := authorize(ctx); err != nil {
		return nil, err
	}
	return slices.Clone(names), nil
}

// Publish reads every remote precondition before authorization and the first write, as the real connectors do,
// then pushes the changes on the base as a new head and opens or updates the branch's pull request.
func (s *source) Publish(ctx context.Context, connection cstore.SourceConnection, _ sourceport.Credential, input sourceport.PublishInput,
	authorize sourceport.Authorize) (*cstore.RemotePull, error) {
	s.mu.Lock()
	if input.BaseSHA != s.head(connection.Repository) {
		s.mu.Unlock()
		return nil, refused(domain.Conflict)
	}
	var previous *cstore.RemotePull
	if input.ExpectedPull == nil {
		for _, pull := range s.ordered() {
			if pull.Branch == input.Branch {
				previous = pull
				break
			}
		}
	} else {
		previous = s.pulls[*input.ExpectedPull]
		if previous == nil || previous.Branch != input.Branch {
			s.mu.Unlock()
			return nil, refused(domain.Conflict)
		}
	}
	if previous != nil && previous.State != cstore.Open {
		s.mu.Unlock()
		return nil, refused(domain.Conflict)
	}
	var previousHead *string
	if previous != nil {
		previousHead = &previous.HeadSHA
	}
	if (previousHead == nil) != (input.ExpectedHead == nil) || (previousHead != nil && *previousHead != *input.ExpectedHead) {
		s.mu.Unlock()
		return nil, refused(domain.Conflict)
	}
	s.mu.Unlock()
	if err := authorize(ctx); err != nil {
		return nil, err
	}
	s.mu.Lock()
	defer s.mu.Unlock()
	s.publishCount++
	s.lastPublish = clone(&input)
	id := strconv.Itoa(len(s.pulls) + 1)
	if previous != nil {
		id = previous.RemoteID
	}
	changes, _ := json.Marshal(input.Changes)
	head := sha(string(changes) + strconv.Itoa(s.publishCount))
	if previous != nil {
		s.parents[head] = []string{previous.HeadSHA, input.BaseSHA}
	} else {
		s.parents[head] = []string{input.BaseSHA}
	}
	files := s.baseFiles()
	for _, change := range input.Changes {
		if change.Content == nil {
			delete(files, change.Path)
		} else {
			files[change.Path] = *change.Content
		}
	}
	s.snapshots[head] = snapshot(files, head)
	delete(s.refs, input.Branch)
	result := remote(id)
	result.Branch, result.HeadSHA, result.Title, result.Draft = input.Branch, head, input.Title, input.Draft
	if previous != nil {
		result.Labels = slices.Clone(previous.Labels)
	}
	result.Files = []cstore.DiffFile{}
	for _, change := range input.Changes {
		additions := 1.0
		if change.Content == nil {
			additions = 0
		}
		result.Files = append(result.Files, cstore.DiffFile{Path: change.Path, Additions: additions, Deletions: 1,
			Patch: text("-old\n+new"), Kind: cstore.FileKind("text")})
	}
	result.Checks = []cstore.CiCheck{{Name: "test", HeadSHA: head, BaseSHA: text(s.head(connection.Repository)),
		Status: cstore.CiCheckStatusPassed, Trusted: true, Enforced: true}}
	s.pulls[id] = result
	if s.losePublishResponse {
		return nil, refused(domain.OutcomeUnknown)
	}
	return clone(result), nil
}

func (s *source) SetTierLabel(ctx context.Context, _ cstore.SourceConnection, _ sourceport.Credential, pull *cstore.RemotePull, tier *reviewtier.Tier,
	authorize sourceport.Authorize) error {
	s.mu.Lock()
	current := s.pulls[pull.RemoteID]
	if current == nil || current.HeadSHA != pull.HeadSHA {
		s.mu.Unlock()
		return refused(domain.Conflict)
	}
	s.mu.Unlock()
	if err := authorize(ctx); err != nil {
		return err
	}
	s.mu.Lock()
	defer s.mu.Unlock()
	labels := []string{}
	for _, label := range current.Labels {
		if !reviewtier.IsTierLabel(label) {
			labels = append(labels, label)
		}
	}
	if tier != nil {
		labels = append(labels, reviewtier.TierLabelName(*tier))
	}
	current.Labels = labels
	return nil
}

func (s *source) UpsertTierComment(ctx context.Context, _ cstore.SourceConnection, _ sourceport.Credential, pull *cstore.RemotePull, commentID *string,
	body string, authorize sourceport.Authorize) (string, error) {
	if !strings.Contains(body, reviewtier.TierCommentMarker) {
		return "", refused(domain.InvalidInput)
	}
	if err := authorize(ctx); err != nil {
		return "", err
	}
	s.mu.Lock()
	defer s.mu.Unlock()
	id := "comment-" + pull.RemoteID
	if commentID != nil {
		id = *commentID
	}
	s.comments[pull.RemoteID] = sourceport.TierComment{ID: id, Body: body}
	return id, nil
}

func (s *source) TierComment(_ context.Context, _ cstore.SourceConnection, _ sourceport.Credential, pull *cstore.RemotePull) (*sourceport.TierComment, error) {
	s.mu.Lock()
	defer s.mu.Unlock()
	if comment, ok := s.comments[pull.RemoteID]; ok {
		return &comment, nil
	}
	return nil, nil
}

func (s *source) ReviewState(_ context.Context, _ cstore.SourceConnection, _ sourceport.Credential, pull *cstore.RemotePull,
	miloHeads []string) (*sourceport.PullReviewState, error) {
	s.mu.Lock()
	defer s.mu.Unlock()
	current := s.pulls[pull.RemoteID]
	if current == nil {
		return nil, refused(domain.NotFound)
	}
	commits := []sourceport.PullCommit{}
	for commit := current.HeadSHA; commit != "" && !slices.Contains(miloHeads, commit) && commit != base; {
		author := s.commitAuthors[commit]
		parents, known := s.parents[commit]
		entry := sourceport.PullCommit{SHA: commit, AuthorIdentity: author[0], AuthorEmail: author[1]}
		if known {
			entry.Parents = slices.Clone(parents)
		}
		commits = append(commits, entry)
		commit = ""
		if len(parents) > 0 {
			commit = parents[0]
		}
	}
	return &sourceport.PullReviewState{HeadSHA: current.HeadSHA, Reviews: slices.Clone(s.reviews[pull.RemoteID]), Commits: commits,
		Requested: slices.Clone(s.requested[pull.RemoteID]), Complete: true}, nil
}

func (s *source) RequestReview(ctx context.Context, _ cstore.SourceConnection, _ sourceport.Credential, pull *cstore.RemotePull,
	request sourceport.ReviewRequest, authorize sourceport.Authorize) error {
	if err := authorize(ctx); err != nil {
		return err
	}
	s.mu.Lock()
	defer s.mu.Unlock()
	asked := slices.Clone(s.requested[pull.RemoteID])
	for _, reviewer := range request.Reviewers {
		if !slices.Contains(asked, reviewer.Identity) {
			asked = append(asked, reviewer.Identity)
		}
	}
	s.requested[pull.RemoteID] = asked
	return nil
}

func (s *source) WithdrawReview(ctx context.Context, _ cstore.SourceConnection, _ sourceport.Credential, pull *cstore.RemotePull,
	identities []string, authorize sourceport.Authorize) error {
	s.mu.Lock()
	if current := s.pulls[pull.RemoteID]; current == nil || current.HeadSHA != pull.HeadSHA {
		s.mu.Unlock()
		return refused(domain.Conflict)
	}
	s.mu.Unlock()
	if err := authorize(ctx); err != nil {
		return err
	}
	s.mu.Lock()
	defer s.mu.Unlock()
	remaining := []string{}
	for _, id := range s.requested[pull.RemoteID] {
		if !slices.Contains(identities, id) {
			remaining = append(remaining, id)
		}
	}
	if len(remaining) > 0 {
		s.requested[pull.RemoteID] = remaining
	} else {
		delete(s.requested, pull.RemoteID)
	}
	return nil
}

// pushHuman adds a person's commit on top of a pull request, as a person pushing to its branch would.
func (s *source) pushHuman(remoteID string, identity, email *string) string {
	s.mu.Lock()
	defer s.mu.Unlock()
	current := s.pulls[remoteID]
	path := "docs/guide.md"
	head := sha("human-" + current.HeadSHA + path)
	s.parents[head] = []string{current.HeadSHA}
	files := map[string]string{}
	if previous, ok := s.snapshots[current.HeadSHA]; ok {
		files = filesOf(previous)
	}
	files[path] += "Human edit.\n"
	s.snapshots[head] = snapshot(files, head)
	s.commitAuthors[head] = [2]*string{identity, email}
	if _, ok := s.refs[current.Branch]; ok {
		s.refs[current.Branch] = head
	}
	current.HeadSHA = head
	for i := range current.Checks {
		current.Checks[i].HeadSHA = head
	}
	return head
}

func (s *source) Merge(ctx context.Context, connection cstore.SourceConnection, _ sourceport.Credential, pull *cstore.RemotePull, _ []string,
	authorize sourceport.Authorize) error {
	if err := authorize(ctx); err != nil {
		return err
	}
	s.mu.Lock()
	defer s.mu.Unlock()
	current := s.pulls[pull.RemoteID]
	satisfied := func(value *bool) bool { return value != nil && *value }
	if s.cannotMerge || current == nil || current.HeadSHA != pull.HeadSHA || current.BaseSHA != pull.BaseSHA || !satisfied(current.ProtectionSatisfied) ||
		!satisfied(current.ApprovalsSatisfied) || satisfied(current.Conflict) || s.head(connection.Repository) != pull.BaseSHA {
		return refused(domain.Conflict)
	}
	s.mergeCount++
	current.State = cstore.RemotePullStateMerged
	return nil
}

func (s *source) CancelMerge(ctx context.Context, _ cstore.SourceConnection, _ sourceport.Credential, pull *cstore.RemotePull,
	authorize sourceport.Authorize) error {
	if err := authorize(ctx); err != nil {
		return err
	}
	s.mu.Lock()
	defer s.mu.Unlock()
	if current := s.pulls[pull.RemoteID]; current != nil {
		current.MergeQueued = false
	}
	return nil
}

// update changes a pull request the fixture holds under its lock.
func (s *source) update(remoteID string, change func(pull *cstore.RemotePull)) {
	s.mu.Lock()
	defer s.mu.Unlock()
	if pull := s.pulls[remoteID]; pull != nil {
		change(pull)
	}
}
