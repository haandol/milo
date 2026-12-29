package control

import (
	"context"
	"crypto/sha256"
	"encoding/hex"
	"encoding/json"
	"fmt"
	"reflect"
	"slices"
	"strings"
	"sync"
	"testing"
	"time"

	controlhandler "github.com/haandol/milo/server/internal/api/features/control/handler"
	"github.com/haandol/milo/server/internal/api/platform"
	"github.com/haandol/milo/server/internal/api/platform/ports"
	runtimeplatform "github.com/haandol/milo/server/internal/api/platform/runtime"
	"github.com/haandol/milo/server/internal/api/services"
	sourceport "github.com/haandol/milo/server/internal/connectors/source"
	rt "github.com/haandol/milo/server/internal/contract/runtime"
	cstore "github.com/haandol/milo/server/internal/contract/store"
	"github.com/haandol/milo/server/internal/domain"
	"github.com/haandol/milo/server/internal/jsjson"
	"github.com/haandol/milo/server/internal/store"
)

// The ported cases of tests/control-steps.test.ts. Each case starts from the store state the TypeScript test
// built before its first control-plane call, as the recorded fixture keeps it (see recorded_test.go), with the
// world's clock at that call's instant, and re-enacts the rest of the TypeScript test against the Go port.

// csSHA is the TypeScript fixture's sha: the first 40 hex digits of the text's SHA-256.
func csSHA(text string) string { return csDigest(text)[:40] }

// csDigest is the TypeScript fixture's digest: the hex SHA-256 of the text.
func csDigest(text string) string {
	sum := sha256.Sum256([]byte(text))
	return hex.EncodeToString(sum[:])
}

// csBase is the fixture source's default-branch head (BASE of tests/support/fixtures.ts).
var csBase = csSHA("base")

// csFile is one file of a fixture snapshot.
type csFile struct{ Path, Content string }

// csBaseFiles are the fixture's base files (baseFiles of tests/support/fixtures.ts), in their order, as a recorded
// snapshot of BASE answered them.
func csBaseFiles(t *testing.T) []csFile {
	t.Helper()
	f := recordedFixture(t)
	for _, c := range f.Tests {
		for _, call := range c.Calls {
			for _, port := range call.Ports {
				if port.Port != "source" || port.Operation != "snapshot" || port.Failure != nil {
					continue
				}
				var answer struct {
					SHA   string `json:"sha"`
					Files []struct {
						Path    string `json:"path"`
						Content string `json:"content"`
					} `json:"files"`
				}
				if json.Unmarshal(port.Answer, &answer) != nil || answer.SHA != csBase {
					continue
				}
				files := make([]csFile, len(answer.Files))
				for i, file := range answer.Files {
					files[i] = csFile{file.Path, file.Content}
				}
				return files
			}
		}
	}
	t.Fatal("no recorded snapshot of the fixture's base")
	return nil
}

// csDecode decodes a JSON value into out through its JSON text.
func csDecode(t testing.TB, value any, out any) {
	t.Helper()
	raw, err := json.Marshal(value)
	if err != nil {
		t.Fatal(err)
	}
	if err := json.Unmarshal(raw, out); err != nil {
		t.Fatalf("decoding %s: %v", raw, err)
	}
}

// csSnapshot is the fixture's snapshot of the files at the sha (snapshot of tests/support/fixtures.ts).
func csSnapshot(t testing.TB, files []csFile, sha string) *rt.RuntimeSnapshot {
	entries := make([]map[string]any, len(files))
	for i, file := range files {
		entries[i] = map[string]any{"path": file.Path, "content": file.Content, "digest": csDigest(file.Content),
			"encoding": "utf8", "kind": "text", "reason": nil}
	}
	var snapshot rt.RuntimeSnapshot
	csDecode(t, map[string]any{"sha": sha, "complete": true, "files": entries}, &snapshot)
	return &snapshot
}

// csRemote is the fixture's remote pull request (remote of tests/support/fixtures.ts), with the members of
// overrides replaced.
func csRemote(t testing.TB, id string, overrides map[string]any) *cstore.RemotePull {
	head := csSHA("head-" + id)
	value := map[string]any{
		"remoteId": id, "url": "https://example.test/repository/pull/" + id, "branch": "example-" + id,
		"baseBranch": "main", "headSha": head, "baseSha": csBase, "state": "open", "draft": false,
		"title": "Fix spelling",
		"files": []any{map[string]any{"path": "docs/guide.md", "previousPath": nil, "additions": 1, "deletions": 1,
			"patch": "-eror\n+error", "kind": "text"}},
		"complete": true, "labels": []any{},
		"checks": []any{map[string]any{"name": "test", "headSha": head, "baseSha": csBase, "status": "passed",
			"trusted": true, "enforced": true}},
		"approvalsSatisfied": true, "protectionSatisfied": true, "conflict": false, "mergeQueued": false,
	}
	for key, member := range overrides {
		value[key] = member
	}
	var pull cstore.RemotePull
	csDecode(t, value, &pull)
	return &pull
}

// csClone is a deep copy of a value through its JSON text.
func csClone[T any](t testing.TB, value *T) *T {
	t.Helper()
	var out T
	csDecode(t, value, &out)
	return &out
}

// csSource is the TypeScript FixtureSource (tests/support/fixtures.ts) as these cases use it: a repository whose
// default branch is at branchSHA with the base files, the pull requests it holds, and a publication that writes a
// pull request on the branch after the write's authorization; an operation it does not model fails as the world's
// fake source fails it.
type csSource struct {
	*fakeSource
	t    testing.TB
	base []csFile

	mu           sync.Mutex
	branchSHA    string
	pulls        map[string]*cstore.RemotePull
	order        []string
	snapshots    map[string]*rt.RuntimeSnapshot
	parents      map[string][]string
	publishCount int
	// reads counts the snapshots read; unavailable makes a snapshot read fail as a provider that did not answer.
	reads       int
	unavailable bool
	// publish replaces the publication when set.
	publish func(ctx context.Context, connection cstore.SourceConnection, input sourceport.PublishInput,
		authorize sourceport.Authorize) (*cstore.RemotePull, error)
}

var _ sourceport.Port = (*csSource)(nil)

func newCSSource(t *testing.T) *csSource {
	return &csSource{fakeSource: newFakeSource(), t: t, base: csBaseFiles(t), branchSHA: csBase,
		pulls: map[string]*cstore.RemotePull{}, snapshots: map[string]*rt.RuntimeSnapshot{},
		parents: map[string][]string{csBase: {}}}
}

// setPull sets the pull request the provider holds under its id.
func (s *csSource) setPull(pull *cstore.RemotePull) {
	s.mu.Lock()
	defer s.mu.Unlock()
	if _, ok := s.pulls[pull.RemoteID]; !ok {
		s.order = append(s.order, pull.RemoteID)
	}
	s.pulls[pull.RemoteID] = pull
}

func (s *csSource) published() int {
	s.mu.Lock()
	defer s.mu.Unlock()
	return s.publishCount
}

func (s *csSource) pullCount() int {
	s.mu.Lock()
	defer s.mu.Unlock()
	return len(s.pulls)
}

func (s *csSource) Probe(_ context.Context, connection sourceport.Target, _ sourceport.Credential) (*sourceport.ProbeResult, error) {
	s.mu.Lock()
	head := s.branchSHA
	s.mu.Unlock()
	var capabilities cstore.Capabilities
	csDecode(s.t, map[string]any{"read": true, "publish": true, "checks": true, "review": true, "merge": true,
		"mergeStrategy": "protected-head", "reasons": []any{}}, &capabilities)
	repository := strings.ToLower(connection.Repository)
	return &sourceport.ProbeResult{RepositoryID: string(connection.Provider) + ":fixture:" + repository,
		Repository: repository, BranchSHA: head, CloneURL: "https://example.test/repository.git",
		Capabilities: capabilities, EnforcedChecks: []string{"test"}}, nil
}

func (s *csSource) Snapshot(_ context.Context, _ cstore.SourceConnection, _ sourceport.Credential, sha string) (*rt.RuntimeSnapshot, error) {
	s.mu.Lock()
	snapshot, unavailable := s.snapshots[sha], s.unavailable
	s.reads++
	s.mu.Unlock()
	if unavailable {
		return nil, domain.NewError(domain.ProviderUnavailable)
	}
	if snapshot == nil {
		return csSnapshot(s.t, s.base, sha), nil
	}
	return csClone(s.t, snapshot), nil
}

func (s *csSource) Pull(_ context.Context, _ sourceport.Target, _ sourceport.Credential, remoteID string) (*cstore.RemotePull, error) {
	s.mu.Lock()
	pull := s.pulls[remoteID]
	s.mu.Unlock()
	if pull == nil {
		return nil, domain.NewError(domain.NotFound)
	}
	return csClone(s.t, pull), nil
}

// onBranch is the first pull request of the branch; nil for none. The caller holds mu.
func (s *csSource) onBranch(branch string) *cstore.RemotePull {
	for _, id := range s.order {
		if s.pulls[id].Branch == branch {
			return s.pulls[id]
		}
	}
	return nil
}

func (s *csSource) FindPull(_ context.Context, _ sourceport.Target, _ sourceport.Credential, branch string) (*cstore.RemotePull, error) {
	s.mu.Lock()
	pull := s.onBranch(branch)
	s.mu.Unlock()
	if pull == nil {
		return nil, nil
	}
	return csClone(s.t, pull), nil
}

func (s *csSource) BranchPulls(_ context.Context, _ cstore.SourceConnection, _ sourceport.Credential, branch string) ([]sourceport.BranchPull, error) {
	s.mu.Lock()
	defer s.mu.Unlock()
	out := []sourceport.BranchPull{}
	for _, id := range s.order {
		if s.pulls[id].Branch == branch {
			out = append(out, sourceport.BranchPull{RemoteID: id, Milo: true})
		}
	}
	return out, nil
}

func (s *csSource) ReadBranch(_ context.Context, _ cstore.SourceConnection, _ sourceport.Credential, branch string) (*string, error) {
	s.mu.Lock()
	defer s.mu.Unlock()
	if pull := s.onBranch(branch); pull != nil {
		head := pull.HeadSHA
		return &head, nil
	}
	return nil, nil
}

func (s *csSource) ContainsCommit(_ context.Context, _ cstore.SourceConnection, _ sourceport.Credential, version, commit string) (*bool, error) {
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
}

func (s *csSource) Publish(ctx context.Context, connection cstore.SourceConnection, _ sourceport.Credential, input sourceport.PublishInput,
	authorize sourceport.Authorize) (*cstore.RemotePull, error) {
	s.mu.Lock()
	replaced := s.publish
	s.mu.Unlock()
	if replaced != nil {
		return replaced(ctx, connection, input, authorize)
	}
	return s.write(ctx, input, authorize)
}

// write is the FixtureSource's publication: every precondition is read before the authorization and the write.
func (s *csSource) write(ctx context.Context, input sourceport.PublishInput, authorize sourceport.Authorize) (*cstore.RemotePull, error) {
	s.mu.Lock()
	head := s.branchSHA
	var previous *cstore.RemotePull
	if input.ExpectedPull == nil {
		previous = s.onBranch(input.Branch)
	} else {
		previous = s.pulls[*input.ExpectedPull]
	}
	s.mu.Unlock()
	if input.BaseSHA != head {
		return nil, domain.NewError(domain.Conflict)
	}
	if input.ExpectedPull != nil && (previous == nil || previous.Branch != input.Branch) {
		return nil, domain.NewError(domain.Conflict)
	}
	if previous != nil && string(previous.State) != "open" {
		return nil, domain.NewError(domain.Conflict)
	}
	var previousHead *string
	if previous != nil {
		previousHead = &previous.HeadSHA
	}
	if (previousHead == nil) != (input.ExpectedHead == nil) || (previousHead != nil && *previousHead != *input.ExpectedHead) {
		return nil, domain.NewError(domain.Conflict)
	}
	if err := authorize(ctx); err != nil {
		return nil, err
	}
	s.mu.Lock()
	defer s.mu.Unlock()
	s.publishCount++
	id := fmt.Sprint(len(s.pulls) + 1)
	labels := []any{}
	if previous != nil {
		id = previous.RemoteID
		for _, label := range previous.Labels {
			labels = append(labels, label)
		}
	}
	changes, _ := json.Marshal(input.Changes)
	written := csSHA(string(changes) + fmt.Sprint(s.publishCount))
	if previous != nil {
		s.parents[written] = []string{previous.HeadSHA, input.BaseSHA}
	} else {
		s.parents[written] = []string{input.BaseSHA}
	}
	files := slices.Clone(s.base)
	files2 := []any{}
	for _, change := range input.Changes {
		at := slices.IndexFunc(files, func(file csFile) bool { return file.Path == change.Path })
		switch {
		case change.Content == nil && at >= 0:
			files = slices.Delete(files, at, at+1)
		case change.Content != nil && at >= 0:
			files[at].Content = *change.Content
		case change.Content != nil:
			files = append(files, csFile{change.Path, *change.Content})
		}
		additions := 1
		if change.Content == nil {
			additions = 0
		}
		files2 = append(files2, map[string]any{"path": change.Path, "previousPath": nil, "additions": additions,
			"deletions": 1, "patch": "-old\n+new", "kind": "text"})
	}
	s.snapshots[written] = csSnapshot(s.t, files, written)
	result := csRemote(s.t, id, map[string]any{"branch": input.Branch, "headSha": written, "title": input.Title,
		"draft": input.Draft, "labels": labels, "files": files2,
		"checks": []any{map[string]any{"name": "test", "headSha": written, "baseSha": head, "status": "passed",
			"trusted": true, "enforced": true}}})
	if _, ok := s.pulls[id]; !ok {
		s.order = append(s.order, id)
	}
	s.pulls[id] = result
	return csClone(s.t, result), nil
}

// csRunner is the world's fake runner that also keeps, as the TypeScript FixtureRunner's started does, the builds
// steps started (not a change run's plan and evaluation phases), and runs reviews stepwise as that runner does:
// a review a step started keeps running past the step while reviewGate is closed, and a later step follows it.
type csRunner struct {
	*fakeRunner

	mu sync.Mutex
	// builds are the executions of builds and other work but plans and evaluations, in the order they started.
	builds []string
	// reviewGate holds the reviews while it is set.
	reviewGate chan struct{}
	// reviews are the review executions started, in order; reviewAttached those a later step followed.
	reviews          []string
	reviewAttached   []string
	reviewExecutions map[string]*jsjson.Object
}

func (r *csRunner) Perform(ctx context.Context, input any, lifecycle *runtimeplatform.Lifecycle) (*runtimeplatform.WorkResult, error) {
	if lifecycle != nil && lifecycle.Attach == "" && lifecycle.Started != nil {
		phase := phaseOf(input)
		copied := *lifecycle
		started := copied.Started
		copied.Started = func(ctx context.Context, workID string) (float64, error) {
			remaining, err := started(ctx, workID)
			if err == nil && phase != "plan" && phase != "evaluate" {
				r.mu.Lock()
				r.builds = append(r.builds, workID)
				r.mu.Unlock()
			}
			return remaining, err
		}
		lifecycle = &copied
	}
	return r.fakeRunner.Perform(ctx, input, lifecycle)
}

func (r *csRunner) buildsSoFar() []string {
	r.mu.Lock()
	defer r.mu.Unlock()
	return slices.Clone(r.builds)
}

// holdReviews closes the review gate; releaseReviews opens it.
func (r *csRunner) holdReviews() {
	r.mu.Lock()
	defer r.mu.Unlock()
	r.reviewGate = make(chan struct{})
}

func (r *csRunner) releaseReviews() {
	r.mu.Lock()
	defer r.mu.Unlock()
	if r.reviewGate != nil {
		close(r.reviewGate)
		r.reviewGate = nil
	}
}

func (r *csRunner) reviewsSoFar() (started, attached []string) {
	r.mu.Lock()
	defer r.mu.Unlock()
	return slices.Clone(r.reviews), slices.Clone(r.reviewAttached)
}

func (r *csRunner) Assess(ctx context.Context, input *jsjson.Object, lifecycle *runtimeplatform.Lifecycle) (*rt.RuntimeReviewResult, error) {
	if lifecycle == nil || (lifecycle.Detach == nil && lifecycle.Attach == "") {
		return csReview(input)
	}
	id := lifecycle.Attach
	if id != "" {
		r.mu.Lock()
		original, known := r.reviewExecutions[id]
		if known {
			r.reviewAttached = append(r.reviewAttached, id)
		}
		r.mu.Unlock()
		if !known {
			return nil, &runtimeplatform.InfrastructureFailure{Code: domain.NotReady}
		}
		input = original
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
		workID, err := platform.RandomUUID()
		if err != nil {
			return nil, err
		}
		id = workID
		if lifecycle.Started != nil {
			if _, err := lifecycle.Started(ctx, id); err != nil {
				return nil, err
			}
		}
		r.mu.Lock()
		if r.reviewExecutions == nil {
			r.reviewExecutions = map[string]*jsjson.Object{}
		}
		r.reviewExecutions[id] = input.Clone()
		r.reviews = append(r.reviews, id)
		r.mu.Unlock()
	}
	forget := func() {
		r.mu.Lock()
		delete(r.reviewExecutions, id)
		r.mu.Unlock()
	}
	if ctx.Err() != nil {
		forget()
		return nil, domain.NewError(domain.Cancelled)
	}
	r.mu.Lock()
	gate := r.reviewGate
	r.mu.Unlock()
	if gate != nil {
		var detach <-chan struct{}
		if lifecycle.Detach != nil {
			detach = lifecycle.Detach.Done()
		}
		select {
		case <-gate:
		case <-detach:
			return nil, runtimeplatform.ErrWorkDetached
		case <-ctx.Done():
			forget()
			return nil, domain.NewError(domain.Cancelled)
		}
	}
	return csReview(input)
}

// csReview is the FixtureRunner's controlled review: every perspective low with cited guide evidence, claiming
// the rubric's first fast lane.
func csReview(input *jsjson.Object) (*rt.RuntimeReviewResult, error) {
	files, _ := member(input, "snapshot", "files").([]any)
	var file any
	for _, entry := range files {
		if textAt(entry, "path") == "docs/guide.md" {
			file = entry
			break
		}
	}
	if file == nil && len(files) > 0 {
		file = files[0]
	}
	quote := strings.Split(strings.TrimSpace(textAt(file, "content")), "\n")[0]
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
		"weakening", jsjson.Obj("weakens", false, "reasons", []any{"Controlled fixture review found no weakening."},
			"evidence", evidence),
		"defects", []any{}, "importance", "low", "importanceEvidence", evidence, "effects", []any{"documentation"},
		"fastLane", fastLane, "uncertainties", []any{})
	result := jsjson.Obj("review", review, "model", "fixture-only", "toolVersion", "fixture",
		"usage", jsjson.Obj("inputTokens", 1, "outputTokens", 1))
	var out rt.RuntimeReviewResult
	if err := rt.Decode("runtimeReviewResult", jsjson.MustStringify(result), &out); err != nil {
		return nil, err
	}
	return &out, nil
}

// csRecordedWork answers each work call with what the TypeScript runner answered the case for the call's phase
// (plan, build or evaluate) — the FixtureRunner's results, which depend only on the records both started from —
// with the execution the Go fake started.
func csRecordedWork(t *testing.T, c *recordedTestCase, r *fakeRunner) func(ctx context.Context, input any, workID string) (*runtimeplatform.WorkResult, error) {
	t.Helper()
	answers := map[string]json.RawMessage{}
	for _, call := range c.Calls {
		for _, port := range call.Ports {
			if port.Port != "runner" || port.Operation != "perform" || port.Failure != nil || string(port.Answer) == "null" {
				continue
			}
			var args []json.RawMessage
			var input struct {
				Phase string `json:"phase"`
			}
			if json.Unmarshal(port.Args, &args) != nil || len(args) == 0 || json.Unmarshal(args[0], &input) != nil {
				continue
			}
			if _, ok := answers[input.Phase]; !ok {
				answers[input.Phase] = port.Answer
			}
		}
	}
	return func(_ context.Context, input any, workID string) (*runtimeplatform.WorkResult, error) {
		phase := phaseOf(input)
		if phase == "" {
			r.mu.Lock()
			phase = phaseOf(r.executions[workID])
			r.mu.Unlock()
		}
		raw, ok := answers[phase]
		if !ok {
			return nil, &runtimeplatform.InfrastructureFailure{Code: domain.ToolUnavailable}
		}
		object := parsedObject(t, raw)
		object.Delete("workId")
		var result rt.RuntimeWorkResult
		if err := rt.Decode("runtimeWorkResult", jsjson.MustStringify(object), &result); err != nil {
			return nil, err
		}
		return &runtimeplatform.WorkResult{RuntimeWorkResult: result, WorkID: workID}, nil
	}
}

// csCase is a world seeded with the recorded state a TypeScript case's first control-plane call began with.
type csCase struct {
	*world
	recorded *recordedTestCase
	first    *recordedCall
	cs       *csRunner
	src      *csSource
	// actor is the fixture's operator; projectID the case's project.
	actor     *cstore.User
	projectID string
	// queued is the queued change run of queuedChange(); "" when there is none.
	queued string
}

// csSeeded seeds a world with the records, secrets and clock the n-th recorded call named call of the TypeScript
// case named name began with, its source the fixture source and its runner answering as the TypeScript runner did.
func csSeeded(t *testing.T, name, call string, n int, options worldOptions) *csCase {
	t.Helper()
	recorded := recordedTest(t, name)
	first := recorded.call(t, call, n)
	src := newCSSource(t)
	var runner *csRunner
	configure := options.Configure
	options.Configure = func(d *platform.Dependencies) {
		runner = &csRunner{fakeRunner: d.Runner.(*fakeRunner)}
		d.Runner = runner
		d.Source = src
		if configure != nil {
			configure(d)
		}
	}
	options.Now = first.Now
	w := newWorld(t, options)
	seedState(t, w.store, recordedFixture(t), first)
	w.runner.respond = csRecordedWork(t, recorded, w.runner)
	c := &csCase{world: w, recorded: recorded, first: first, cs: runner, src: src}
	for _, user := range w.list("users") {
		if operator, _ := member(user, "operator").(bool); operator {
			c.actor = w.user(textAt(user, "id"))
		}
	}
	if projects := w.list("projects"); len(projects) == 1 {
		c.projectID = textAt(projects[0], "id")
	}
	for _, run := range w.list("runs") {
		if textAt(run, "kind") == "change" && textAt(run, "status") == "queued" {
			c.queued = textAt(run, "id")
		}
	}
	if c.actor == nil || c.projectID == "" {
		t.Fatalf("%s: the seeded state has no operator or no single project", name)
	}
	return c
}

// queuedChange is the TypeScript queuedChange(): a world of a project with a queued change run.
func csQueuedChange(t *testing.T, name, call string, n int) *csCase {
	t.Helper()
	c := csSeeded(t, name, call, n, worldOptions{})
	if c.queued == "" {
		t.Fatalf("%s: the seeded state has no queued change run", name)
	}
	return c
}

// conductor is the conductor the stored run names; "" for none.
func (c *csCase) conductor(runID string) string {
	return textAt(c.record("runs", runID), "conductor", "id")
}

// step runs a conductor step of the event on the world's conductors.
func (c *csCase) step(event map[string]any, sliceMS int64) (StepAnswer, error) {
	c.t.Helper()
	return c.stepOn(c.services, event, sliceMS)
}

// stepOn runs a conductor step of the event in process.
func (c *csCase) stepOn(process *services.Services, event map[string]any, sliceMS int64) (StepAnswer, error) {
	c.t.Helper()
	raw, err := json.Marshal(event)
	if err != nil {
		c.t.Fatal(err)
	}
	return ConductorStep(context.Background(), process, raw, c.conductors, sliceMS, 0)
}

// heldStep runs a conductor step of the event in process that leaves the held build running.
func (c *csCase) heldStep(process *services.Services, event map[string]any) (StepAnswer, error) {
	c.t.Helper()
	defer c.runner.glance()()
	return c.stepOn(process, event, csHeldSliceMS)
}

// snapshotReads is how many snapshots the source read; setUnavailable makes its reads fail or answer again.
func (s *csSource) snapshotReads() int {
	s.mu.Lock()
	defer s.mu.Unlock()
	return s.reads
}

func (s *csSource) setUnavailable(unavailable bool) {
	s.mu.Lock()
	defer s.mu.Unlock()
	s.unavailable = unavailable
}

func (c *csCase) startedConductors() []string {
	var out []string
	for _, start := range c.conductors.started() {
		out = append(out, start.Conductor)
	}
	return out
}

// csGuard is the guard the pass set on its lease store; nil for none.
func csGuard(l *fakeLeases) store.Guard {
	l.mu.Lock()
	defer l.mu.Unlock()
	return l.guard
}

// csTrackerPolls is how many polls the tracker answered.
func csTrackerPolls(f *fakeTracker) int {
	f.mu.Lock()
	defer f.mu.Unlock()
	return f.polls
}

// csRealSleep is a pass's Sleep in real time that moves the world's clock by what it waited, as the TypeScript
// tests' passes without a clock of their own run on Date.now.
func csRealSleep(clock *testClock) Sleep {
	return func(ctx context.Context, ms float64, wake <-chan struct{}) {
		began := time.Now()
		realSleep(ctx, ms, wake)
		clock.Add(time.Since(began).Milliseconds())
	}
}

// csVirtualSleep is a pass's Sleep on the world's clock in which the work beside the ticks takes no time of the
// clock, as in the TypeScript tests, whose sleep only moves their clock while the work beside a pass, in-memory
// promises there, lands at once: it waits, in real time and for csLandingMS at most, for what the pass wakes on
// (the work beside it settling, a tracker read landing), and returns at the same instant once that came; when
// nothing came, it moves the clock by what it waited.
func csVirtualSleep(clock *testClock) Sleep {
	return func(ctx context.Context, ms float64, wake <-chan struct{}) {
		if wake != nil {
			timer := time.NewTimer(csLandingMS * time.Millisecond)
			defer timer.Stop()
			select {
			case <-wake:
				return
			case <-ctx.Done():
				return
			case <-timer.C:
			}
		}
		clock.Add(int64(ms))
	}
}

// csLandingMS is how long, in real time, a virtual sleep lets the work beside a pass land.
const csLandingMS = 3_000

// The slices of the conductor steps, in real time: bounds a step only uses up when it does not end as it should. A
// step whose build is held ends once that build runs (fakeRunner.glance), where the TypeScript cases give it 50 ms,
// and takes csHeldSliceMS; a step that runs the change to its end takes csFinishSliceMS.
const (
	csHeldSliceMS   = 10_000
	csFinishSliceMS = 60_000
)

// csObserveAll stands in for the factory definitions' ObserveAll a pass starts beside itself.
type csObserveAll struct {
	controlhandler.FactoryDefinitions
	observe func(ctx context.Context, until float64) error
}

func (o csObserveAll) ObserveAll(ctx context.Context, until float64) error {
	return o.observe(ctx, until)
}

// csCountedPasses counts the control loop's passes by the pattern review each one asks for once.
type csCountedPasses struct {
	controlhandler.PatternPeriods
	mu     sync.Mutex
	passes int
}

func (p *csCountedPasses) Due(ctx context.Context) error {
	p.mu.Lock()
	p.passes++
	p.mu.Unlock()
	return p.PatternPeriods.Due(ctx)
}

func (p *csCountedPasses) count() int {
	p.mu.Lock()
	defer p.mu.Unlock()
	return p.passes
}

// tests/control-steps.test.ts > the dispatcher pass > claims queued work for a new conductor under the controller
// lease it holds only for the pass
func TestAPassClaimsQueuedWorkForANewConductorUnderTheLeaseItHoldsForThePassOnly(t *testing.T) {
	t.Parallel()
	c := csQueuedChange(t, "control-steps.test.ts > the dispatcher pass > claims queued work for a new conductor", "dispatchPass", 0)
	answer, err := c.pass(PassOptions{BudgetMS: MS(0), HandoffBy: MS(0)})
	if err != nil || answer != (Answer{Status: Dispatched}) {
		t.Fatalf("answered %v, %v", answer, err)
	}
	run := c.record("runs", c.queued)
	if textAt(run, "status") != "running" || member(run, "conductor", "confirmed") != true {
		t.Fatalf("run %s", asJSON(run))
	}
	if want := []conductorStart{{RunID: c.queued, Conductor: textAt(run, "conductor", "id")}}; !reflect.DeepEqual(c.conductors.started(), want) {
		t.Fatalf("started %v, want %v", c.conductors.started(), want)
	}
	// Nothing of the pass stays: the lease and its guard are gone once it ended.
	if c.leases.controller() != nil || c.leases.hasGuard() {
		t.Fatal("the pass left its lease or its guard")
	}
}

// tests/control-steps.test.ts > the dispatcher pass > stands by while another pass holds the lease longer than it
// waits for it
func TestAPassStandsByWhileAnotherHoldsTheLeaseLongerThanItWaits(t *testing.T) {
	t.Parallel()
	c := csQueuedChange(t, "control-steps.test.ts > the dispatcher pass > stands by while another pass holds the lease", "dispatchPass", 0)
	if _, err := c.leases.AcquireLease(context.Background(), ControllerLease, "another pass", c.clock.Now(), 60_000); err != nil {
		t.Fatal(err)
	}
	answer, err := c.pass(PassOptions{BudgetMS: MS(0), LeaseWaitMS: MS(0)})
	if err != nil || answer != (Answer{Status: Standby}) {
		t.Fatalf("answered %v, %v", answer, err)
	}
	if status := textAt(c.record("runs", c.queued), "status"); status != "queued" {
		t.Fatalf("run %s", status)
	}
	if started := c.conductors.started(); len(started) != 0 {
		t.Fatalf("started %v", started)
	}
}

// tests/control-steps.test.ts > the dispatcher pass > ends executions that no running work follows any more and
// keeps the ones a step follows
func TestAPassEndsExecutionsNoWorkFollowsAndKeepsTheOnesAStepFollows(t *testing.T) {
	t.Parallel()
	c := csQueuedChange(t, "control-steps.test.ts > the dispatcher pass > ends executions that no running work follows", "dispatchPass", 0)
	c.runner.hold()
	defer c.runner.release()
	if _, err := c.pass(PassOptions{BudgetMS: MS(0), HandoffBy: MS(0)}); err != nil {
		t.Fatal(err)
	}
	conductor := c.conductor(c.queued)
	defer c.runner.glance()()
	outcome, err := c.services.Runs.Advance(context.Background(), c.queued, conductor, csHeldSliceMS)
	if err != nil || outcome != (ports.StepOutcome{Next: ports.Continue}) {
		t.Fatalf("advance answered %+v, %v", outcome, err)
	}
	if _, err := c.pass(PassOptions{BudgetMS: MS(0), HandoffBy: MS(0)}); err != nil {
		t.Fatal(err)
	}
	builds := c.cs.buildsSoFar()
	sweeps := c.runner.sweepsSoFar()
	if len(builds) == 0 || len(sweeps) == 0 {
		t.Fatalf("builds %v, sweeps %v", builds, sweeps)
	}
	if last, want := sweeps[len(sweeps)-1], (sweepCall{Followed: []string{builds[0]}, OlderThanMS: 5 * 60_000}); !reflect.DeepEqual(last, want) {
		t.Fatalf("last sweep %+v, want %+v", last, want)
	}
}

// tests/control-steps.test.ts > polling shorter than the schedule > polls a connection again within one pass at its
// own interval, and once at a longer one. No polling interval is shorter than the schedule's minute any more (the
// profile contract's 60-second floor), so the case is re-expressed for it: a pass polls a connection once and ends
// without waiting for another poll, which the pass a polling interval later makes, and a longer interval is left to
// the pass it comes due before. (The TypeScript case counts the intake service's polls; the Go intake is concrete,
// so this counts the tracker's polls, one for each intake poll, as the recorded case shows.)
func TestAPassPollsAConnectionOnceAndTheNextPassesAtItsInterval(t *testing.T) {
	t.Parallel()
	c := csSeeded(t, "control-steps.test.ts > polling shorter than the schedule > polls a connection again", "dispatchPass", 0, worldOptions{})
	// The default interval is 60 seconds: the project ticks, and its connection is polled, at the start of the pass,
	// which then ends; the pass a minute later polls it again.
	started := c.clock.Now()
	if _, err := c.pass(PassOptions{BudgetMS: MS(0), Sleep: csVirtualSleep(c.clock)}); err != nil {
		t.Fatal(err)
	}
	if polls := csTrackerPolls(c.tracker); polls != 1 {
		t.Fatalf("%d polls, want 1", polls)
	}
	if elapsed := c.clock.Now() - started; elapsed != 0 {
		t.Fatalf("the pass took %d ms, want none", elapsed)
	}
	c.clock.Add(60_000)
	if _, err := c.pass(PassOptions{BudgetMS: MS(0), Sleep: csVirtualSleep(c.clock)}); err != nil {
		t.Fatal(err)
	}
	if polls := csTrackerPolls(c.tracker); polls != 2 {
		t.Fatalf("%d polls a minute later, want 2", polls)
	}
	// A longer interval is left to the scheduled pass it comes due before.
	tip := csSHA("slow-polling")
	files := append(slices.Clone(c.src.base), csFile{"MILO.md", "---\npolling:\n  interval_ms: 120000\n---\n"})
	c.src.mu.Lock()
	c.src.snapshots[tip] = csSnapshot(t, files, tip)
	c.src.branchSHA = tip
	c.src.mu.Unlock()
	if _, err := c.services.FactoryDefinitions.Observe(context.Background(), c.actor, c.projectID, nil); err != nil {
		t.Fatal(err)
	}
	before := csTrackerPolls(c.tracker)
	c.clock.Add(120_000)
	at := c.clock.Now()
	if _, err := c.pass(PassOptions{BudgetMS: MS(0), Sleep: csVirtualSleep(c.clock)}); err != nil {
		t.Fatal(err)
	}
	if polls := csTrackerPolls(c.tracker) - before; polls != 1 {
		t.Fatalf("%d polls, want 1", polls)
	}
	if c.clock.Now() != at {
		t.Fatalf("the pass moved the clock by %d ms", c.clock.Now()-at)
	}
	for _, step := range []struct {
		after int64
		want  int
	}{{60_000, 1}, {120_000, 2}} {
		c.clock.Set(at + step.after)
		if _, err := c.pass(PassOptions{BudgetMS: MS(0), Sleep: csVirtualSleep(c.clock)}); err != nil {
			t.Fatal(err)
		}
		if polls := csTrackerPolls(c.tracker) - before; polls != step.want {
			t.Fatalf("%d polls %d ms after the 120-second interval's first, want %d", polls, step.after, step.want)
		}
	}
}

// tests/control-steps.test.ts > polling shorter than the schedule > ends the pass when a connection cannot be
// polled at all and records the failure with the connection. (The TypeScript case counts the control loop's passes
// by wrapping it; the Go loop is concrete, so this counts them by the pattern review each pass asks for once.)
func TestAPassEndsWhenAConnectionCannotBePolledAndRecordsTheFailure(t *testing.T) {
	t.Parallel()
	c := csSeeded(t, "control-steps.test.ts > polling shorter than the schedule > ends the pass when a connection cannot be polled", "dispatchPass", 0, worldOptions{})
	connections := c.list("eventConnections")
	if len(connections) != 1 {
		t.Fatalf("%d connections", len(connections))
	}
	connection := textAt(connections[0], "id")
	// The administrator who owns the connection was disabled (recorded); the connection itself stays enabled.
	if owner := c.user(textAt(connections[0], "ownerId")); owner.Enabled || member(connections[0], "enabled") != true {
		t.Fatal("the seeded owner is enabled or the connection is disabled")
	}
	counted := &csCountedPasses{}
	c.rewireLoop(func(loop *controlhandler.LoopServices) {
		counted.PatternPeriods = loop.PatternPeriods
		loop.PatternPeriods = counted
	})
	started := c.clock.Now()
	answer, err := c.pass(PassOptions{BudgetMS: MS(0), Sleep: csVirtualSleep(c.clock)})
	if err != nil || answer != (Answer{Status: Dispatched}) {
		t.Fatalf("answered %v, %v", answer, err)
	}
	// The pass ended with its last tick, before the next scheduled pass; the provider was never asked for the
	// owner it cannot use.
	if elapsed := c.clock.Now() - started; elapsed > 55_000 {
		t.Fatalf("the pass took %d ms", elapsed)
	}
	if passes := counted.count(); passes > 3 || passes == 0 {
		t.Fatalf("%d loop passes, want 1 to 3", passes)
	}
	if polls := csTrackerPolls(c.tracker); polls != 0 {
		t.Fatalf("the tracker was polled %d times", polls)
	}
	failed := c.record("eventConnections", connection)
	if lastError, _ := member(failed, "lastError").(string); lastError == "" {
		t.Fatalf("no failure recorded: %s", asJSON(failed))
	}
	if member(failed, "lastPolledAt") == nil || member(failed, "cursor") != nil {
		t.Fatalf("connection %s", asJSON(failed))
	}
}

// tests/control-steps.test.ts > a conductor step > answers the state machine with the same identity, the step
// count and where to go next
func TestAConductorStepAnswersTheIdentityTheStepCountAndWhereToGoNext(t *testing.T) {
	t.Parallel()
	c := csQueuedChange(t, "control-steps.test.ts > a conductor step > answers the state machine", "dispatchPass", 0)
	c.runner.hold()
	if _, err := c.pass(PassOptions{BudgetMS: MS(0), HandoffBy: MS(0)}); err != nil {
		t.Fatal(err)
	}
	conductor := c.conductor(c.queued)
	answer, err := c.heldStep(c.services, map[string]any{"runId": c.queued, "conductor": conductor, "loop": 0})
	if want := (StepAnswer{RunID: c.queued, Conductor: conductor, Loop: 1, Next: ports.Continue}); err != nil || answer != want {
		t.Fatalf("answered %+v, %v; want %+v", answer, err, want)
	}
	c.runner.release()
	answer, err = c.step(map[string]any{"runId": c.queued, "conductor": conductor, "loop": 1}, csFinishSliceMS)
	if want := (StepAnswer{RunID: c.queued, Conductor: conductor, Loop: 2, Next: ports.End}); err != nil || answer != want {
		t.Fatalf("answered %+v, %v; want %+v", answer, err, want)
	}
	// The state machine's input names a run and a conductor and nothing else.
	if _, err := c.step(map[string]any{"runId": c.queued, "conductor": conductor, "loop": 0, "actorId": "admin"}, StepSliceMS); err == nil {
		t.Fatal("a step event with an actor was accepted")
	}
}

// tests/control-steps.test.ts > a conductor step > hands a long-running run to a new conductor that continues the
// same work
func TestAConductorStepHandsALongRunningRunToANewConductor(t *testing.T) {
	t.Parallel()
	c := csQueuedChange(t, "control-steps.test.ts > a conductor step > hands a long-running run", "dispatchPass", 0)
	c.runner.hold()
	if _, err := c.pass(PassOptions{BudgetMS: MS(0), HandoffBy: MS(0)}); err != nil {
		t.Fatal(err)
	}
	first := c.conductor(c.queued)
	answer, err := c.heldStep(c.services, map[string]any{"runId": c.queued, "conductor": first, "loop": HandoverSteps - 1})
	if err != nil || answer.Next != ports.End {
		t.Fatalf("answered %+v, %v", answer, err)
	}
	next := c.conductor(c.queued)
	if next == first || next == "" {
		t.Fatalf("the run's conductor is %q after the handover from %q", next, first)
	}
	if started := c.startedConductors(); !reflect.DeepEqual(started, []string{first, next}) {
		t.Fatalf("started %v", started)
	}
	c.runner.release()
	answer, err = c.step(map[string]any{"runId": c.queued, "conductor": next}, csFinishSliceMS)
	if err != nil || answer.Next != ports.End {
		t.Fatalf("the new conductor's step answered %+v, %v", answer, err)
	}
	builds := c.cs.buildsSoFar()
	var attempts []string
	list, _ := member(c.record("runs", c.queued), "attempts").([]any)
	for _, attempt := range list {
		attempts = append(attempts, textAt(attempt, "workId"))
	}
	if len(builds) != 1 || !reflect.DeepEqual(attempts, builds) {
		t.Fatalf("attempts %v, builds started %v", attempts, builds)
	}
}

// csCancelling is the runs service whose next Advance cancels the run right as the step's slice ends, after its
// last look at the run.
type csCancelling struct {
	c    *csCase
	once sync.Once
}

func (r *csCancelling) Advance(ctx context.Context, id, conductor string, sliceMS int64) (ports.StepOutcome, error) {
	outcome, err := r.c.services.Runs.Advance(ctx, id, conductor, sliceMS)
	var cancelErr error
	r.once.Do(func() {
		revision, _ := r.c.record("runs", id).Number("revision")
		_, cancelErr = r.c.services.Runs.Cancel(ctx, r.c.actor, r.c.projectID, id, revision)
	})
	if cancelErr != nil {
		return outcome, cancelErr
	}
	return outcome, err
}

func (r *csCancelling) Handover(ctx context.Context, id, conductor string, conductors ports.ConductorPort) (bool, error) {
	return r.c.services.Runs.Handover(ctx, id, conductor, conductors)
}

// tests/control-steps.test.ts > a conductor step > keeps a long-running run whose cancellation came as its step
// ended with that conductor, whose next step stops it
func TestAConductorStepKeepsARunCancelledAsItsStepEndedForItsNextStepToStop(t *testing.T) {
	t.Parallel()
	c := csQueuedChange(t, "control-steps.test.ts > a conductor step > keeps a long-running run whose cancellation", "dispatchPass", 0)
	c.runner.hold()
	if _, err := c.pass(PassOptions{BudgetMS: MS(0), HandoffBy: MS(0)}); err != nil {
		t.Fatal(err)
	}
	first := c.conductor(c.queued)
	event, _ := json.Marshal(map[string]any{"runId": c.queued, "conductor": first, "loop": HandoverSteps - 1})
	restore := c.runner.glance()
	answer, err := conductorStep(context.Background(), &csCancelling{c: c}, c.services.FactoryTelemetry, event, c.conductors, csHeldSliceMS, 0)
	restore()
	// No new conductor, whose first step would come later: the same conductor's next step stops the work.
	if err != nil || answer.Next != ports.Continue {
		t.Fatalf("answered %+v, %v", answer, err)
	}
	if conductor := c.conductor(c.queued); conductor != first {
		t.Fatalf("the run's conductor is %q, want %q", conductor, first)
	}
	if started := c.startedConductors(); !reflect.DeepEqual(started, []string{first}) {
		t.Fatalf("started %v", started)
	}
	answer, err = c.step(map[string]any{"runId": c.queued, "conductor": first, "loop": HandoverSteps}, csFinishSliceMS)
	if err != nil || answer.Next != ports.End {
		t.Fatalf("the next step answered %+v, %v", answer, err)
	}
	run := c.record("runs", c.queued)
	if textAt(run, "status") != "cancelled" || member(run, "conductor") != nil {
		t.Fatalf("run %s", asJSON(run))
	}
	if started := c.startedConductors(); !reflect.DeepEqual(started, []string{first}) {
		t.Fatalf("started %v", started)
	}
	if builds := c.cs.buildsSoFar(); len(builds) != 1 {
		t.Fatalf("builds started %v", builds)
	}
	if published := c.src.published(); published != 0 {
		t.Fatalf("%d publications", published)
	}
}

// tests/control-steps.test.ts > a rubric validation across dispatcher passes > continues with the review it
// started and never reviews a judged case again
func TestARubricValidationContinuesTheReviewItStartedAcrossPasses(t *testing.T) {
	t.Parallel()
	c := csQueuedChange(t, "control-steps.test.ts > a rubric validation across dispatcher passes > continues with the review", "jobs.enqueue", 0)
	for _, id := range []string{"10", "11", "12"} {
		c.src.setPull(csRemote(t, id, nil))
	}
	// The examples marked for validation, as the TypeScript test passes them: case 11 (medium), then 12 (high).
	byRemote := map[string]string{}
	for _, example := range c.list("examples") {
		byRemote[textAt(example, "remote", "remoteId")] = textAt(example, "id")
	}
	ids := []string{byRemote["11"], byRemote["12"]}
	policies := c.list("policies")
	if len(policies) != 1 || ids[0] == "" || ids[1] == "" {
		t.Fatalf("%d policies, validation examples %v", len(policies), ids)
	}
	policy := textAt(policies[0], "id")
	revision, _ := policies[0].Number("revision")
	c.cs.holdReviews()
	defer c.cs.releaseReviews()
	ctx := context.Background()
	first := NewJobs(c.services)
	raw, err := first.Enqueue(ctx, c.actor, c.projectID, cstore.PolicyValidate, policy, &revision, ids)
	if err != nil {
		t.Fatal(err)
	}
	job := textAt(parsedObject(t, raw), "id")
	if err := first.Tick(ctx, TickOptions{}); err != nil {
		t.Fatal(err)
	}
	eventually(t, "the first review", func() bool { started, _ := c.cs.reviewsSoFar(); return len(started) == 1 })
	// The pass ends while the first case's review still runs: the job keeps running with its progress.
	first.Detach()
	started, _ := c.cs.reviewsSoFar()
	stored := c.record("controlJobs", job)
	if rows, _ := member(stored, "progress", "rows").([]any); textAt(stored, "state") != "running" || rows == nil || len(rows) != 0 ||
		textAt(stored, "progress", "workId") != started[0] {
		t.Fatalf("job %s, review %s", asJSON(stored), started[0])
	}
	// The next pass recovers the job, follows that same review and judges both cases once.
	c.cs.releaseReviews()
	next := NewJobs(c.services)
	if err := next.Recover(ctx); err != nil {
		t.Fatal(err)
	}
	if err := next.Tick(ctx, TickOptions{}); err != nil {
		t.Fatal(err)
	}
	if err := next.Idle(); err != nil {
		t.Fatal(err)
	}
	stored = c.record("controlJobs", job)
	if textAt(stored, "state") != "completed" || member(stored, "error") != nil {
		t.Fatalf("job %s", asJSON(stored))
	}
	started, attached := c.cs.reviewsSoFar()
	if !reflect.DeepEqual(attached, started[:1]) || len(started) != 2 {
		t.Fatalf("reviews started %v, followed %v", started, attached)
	}
	var expected []string
	validation, _ := member(c.record("policies", policy), "validation").([]any)
	for _, row := range validation {
		expected = append(expected, textAt(row, "expected"))
	}
	if !reflect.DeepEqual(expected, []string{"medium", "high"}) {
		t.Fatalf("validation expected %v", expected)
	}
}

// csHeldObserve holds the definition reads a pass starts beside itself until finish.
type csHeldObserve struct {
	called chan struct{}
	finish chan struct{}
	once   sync.Once
}

func newCSHeldObserve() *csHeldObserve {
	return &csHeldObserve{called: make(chan struct{}), finish: make(chan struct{})}
}

func (h *csHeldObserve) observe(ctx context.Context, _ float64) error {
	h.once.Do(func() { close(h.called) })
	<-h.finish
	return nil
}

// tests/control-steps.test.ts > work a pass starts beside itself > is awaited before the pass ends, since it would
// end with the invocation
func TestWorkAPassStartsBesideItselfIsAwaitedBeforeThePassEnds(t *testing.T) {
	t.Parallel()
	c := csQueuedChange(t, "control-steps.test.ts > work a pass starts beside itself > is awaited", "dispatchPass", 0)
	var mu sync.Mutex
	var order []string
	held := newCSHeldObserve()
	c.rewireLoop(func(loop *controlhandler.LoopServices) {
		loop.FactoryDefinitions = csObserveAll{FactoryDefinitions: loop.FactoryDefinitions, observe: func(ctx context.Context, until float64) error {
			err := held.observe(ctx, until)
			mu.Lock()
			order = append(order, "observed")
			mu.Unlock()
			return err
		}}
	})
	ended := make(chan error, 1)
	go func() {
		_, err := c.pass(PassOptions{BudgetMS: MS(5_000), HandoffBy: MS(0), Sleep: csRealSleep(c.clock)})
		mu.Lock()
		order = append(order, "ended")
		mu.Unlock()
		ended <- err
	}()
	select {
	case <-held.called:
	case <-time.After(5 * time.Second):
		t.Fatal("the pass read no definitions")
	}
	time.Sleep(50 * time.Millisecond)
	mu.Lock()
	early := slices.Clone(order)
	mu.Unlock()
	if len(early) != 0 {
		close(held.finish)
		t.Fatalf("order %v before the read finished", early)
	}
	close(held.finish)
	if err := <-ended; err != nil {
		t.Fatal(err)
	}
	mu.Lock()
	defer mu.Unlock()
	if !reflect.DeepEqual(order, []string{"observed", "ended"}) {
		t.Fatalf("order %v", order)
	}
}

// tests/control-steps.test.ts > the leases a pass writes under > let the controller lease go once the tick’s own
// steps end, admitting the work beside it under the background lease only
func TestATickLetsTheControllerLeaseGoAndItsWorkBesideWritesUnderTheBackgroundLease(t *testing.T) {
	t.Parallel()
	c := csQueuedChange(t, "control-steps.test.ts > the leases a pass writes under > let the controller lease go", "dispatchPass", 0)
	held := newCSHeldObserve()
	c.rewireLoop(func(loop *controlhandler.LoopServices) {
		loop.FactoryDefinitions = csObserveAll{FactoryDefinitions: loop.FactoryDefinitions, observe: held.observe}
	})
	ended := make(chan error, 1)
	go func() {
		_, err := c.pass(PassOptions{BudgetMS: MS(5_000), HandoffBy: MS(0), Sleep: csRealSleep(c.clock)})
		ended <- err
	}()
	finished := false
	finish := func() {
		if !finished {
			finished = true
			close(held.finish)
		}
	}
	defer finish()
	select {
	case <-held.called:
	case <-time.After(5 * time.Second):
		t.Fatal("the pass read no definitions")
	}
	// The tick ended and let the controller lease go while the definition read it started still runs.
	eventually(t, "the controller lease's release", func() bool { return c.leases.controller() == nil })
	background := c.leases.other(BackgroundLease)
	if background == nil {
		t.Fatal("no background lease is held")
	}
	if status := textAt(c.record("runs", c.queued), "status"); status != "running" {
		t.Fatalf("run %s", status)
	}
	// A write of that work is admitted under the background lease the pass holds.
	guard := csGuard(c.leases)
	if guard == nil {
		t.Fatal("no guard is set")
	}
	if err := guard(context.Background()); err != nil {
		t.Fatalf("the guard refused: %v", err)
	}
	// Once another process holds that lease, the pass's work writes nothing.
	if err := c.leases.ReleaseLease(context.Background(), *background); err != nil {
		t.Fatal(err)
	}
	if lease, err := c.leases.AcquireLease(context.Background(), BackgroundLease, "another process", c.clock.Now(), 60_000); err != nil || lease == nil {
		t.Fatalf("another process took %v, %v", lease, err)
	}
	if err := guard(context.Background()); err == nil {
		t.Fatal("the guard admitted a write under a lease another process holds")
	}
	finish()
	if err := <-ended; err != nil {
		t.Fatal(err)
	}
	if c.leases.hasGuard() {
		t.Fatal("the pass left its guard")
	}
}

// tests/control-steps.test.ts > the leases a pass writes under > leaves a tick no background work to start while
// another process’s runs beside its ticks
func TestATickStartsNoBackgroundWorkWhileAnotherProcesssRuns(t *testing.T) {
	t.Parallel()
	c := csQueuedChange(t, "control-steps.test.ts > the leases a pass writes under > leaves a tick no background work", "dispatchPass", 0)
	if _, err := c.leases.AcquireLease(context.Background(), BackgroundLease, "another process", c.clock.Now(), 60_000); err != nil {
		t.Fatal(err)
	}
	var mu sync.Mutex
	observed := 0
	c.rewireLoop(func(loop *controlhandler.LoopServices) {
		definitions := loop.FactoryDefinitions
		loop.FactoryDefinitions = csObserveAll{FactoryDefinitions: definitions, observe: func(ctx context.Context, until float64) error {
			mu.Lock()
			observed++
			mu.Unlock()
			return definitions.ObserveAll(ctx, until)
		}}
	})
	answer, err := c.pass(PassOptions{BudgetMS: MS(0), HandoffBy: MS(0)})
	if err != nil || answer != (Answer{Status: Dispatched}) {
		t.Fatalf("answered %v, %v", answer, err)
	}
	// The tick itself ran: it claimed the queued work.
	if status := textAt(c.record("runs", c.queued), "status"); status != "running" {
		t.Fatalf("run %s", status)
	}
	mu.Lock()
	defer mu.Unlock()
	if observed != 0 {
		t.Fatalf("%d definition reads", observed)
	}
}
