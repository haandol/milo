package automation

import (
	"compress/gzip"
	"context"
	"encoding/json"
	"io"
	"os"
	"slices"
	"strings"
	"sync"
	"testing"

	"github.com/haandol/milo/server/internal/api/apitest"
	deliveryhandler "github.com/haandol/milo/server/internal/api/features/delivery/handler"
	"github.com/haandol/milo/server/internal/api/features/delivery/handler/landing"
	"github.com/haandol/milo/server/internal/api/features/delivery/records"
	projectshandler "github.com/haandol/milo/server/internal/api/features/projects/handler"
	requestshandler "github.com/haandol/milo/server/internal/api/features/requests/handler"
	reviewdomain "github.com/haandol/milo/server/internal/api/features/review/domain"
	reviewhandler "github.com/haandol/milo/server/internal/api/features/review/handler"
	runshandler "github.com/haandol/milo/server/internal/api/features/runs/handler"
	ticketshandler "github.com/haandol/milo/server/internal/api/features/tickets/handler"
	"github.com/haandol/milo/server/internal/api/platform"
	sourceport "github.com/haandol/milo/server/internal/connectors/source"
	rt "github.com/haandol/milo/server/internal/contract/runtime"
	cstore "github.com/haandol/milo/server/internal/contract/store"
	"github.com/haandol/milo/server/internal/domain"
	"github.com/haandol/milo/server/internal/domain/reviewtier"
	"github.com/haandol/milo/server/internal/jsjson"
	"github.com/haandol/milo/server/internal/store"
)

// boundarySeeds are recorded TypeScript calls whose races or injected changes no recording holds, each with the
// records it started and ended with and the project secrets (testdata/boundary-seeds.json.gz).
var boundarySeeds = sync.OnceValue(func() *jsjson.Object {
	file, err := os.Open("testdata/boundary-seeds.json.gz")
	if err != nil {
		panic(err)
	}
	defer file.Close()
	reader, err := gzip.NewReader(file)
	if err != nil {
		panic(err)
	}
	raw, err := io.ReadAll(reader)
	if err != nil {
		panic(err)
	}
	value, err := jsjson.ParseBytes(raw)
	if err != nil {
		panic(err)
	}
	return value.(*jsjson.Object)
})

// interceptStore is the canonical store with a test's change made between two of a service's steps: once armed
// (by an audit entry of the action, or by the test), before the next store call made outside any transaction,
// so the change commits on its own, as another writer's would.
type interceptStore struct {
	*store.Store
	mu      sync.Mutex
	armedBy string
	armed   bool
	change  func(ctx context.Context)
}

type withinTransaction struct{}

func (s *interceptStore) fire(ctx context.Context) context.Context {
	if ctx.Value(withinTransaction{}) != nil {
		return ctx
	}
	s.mu.Lock()
	change := s.change
	if !s.armed || change == nil {
		s.mu.Unlock()
		return ctx
	}
	s.armed, s.change = false, nil
	s.mu.Unlock()
	change(context.Background())
	return ctx
}

func (s *interceptStore) Atomic(ctx context.Context, operation func(ctx context.Context) error) error {
	s.fire(ctx)
	return s.Store.Atomic(context.WithValue(ctx, withinTransaction{}, true), operation)
}

func (s *interceptStore) Get(ctx context.Context, kind store.Kind, id string) (json.RawMessage, error) {
	return s.Store.Get(s.fire(ctx), kind, id)
}

func (s *interceptStore) Require(ctx context.Context, kind store.Kind, id string) (json.RawMessage, error) {
	return s.Store.Require(s.fire(ctx), kind, id)
}

func (s *interceptStore) List(ctx context.Context, kind store.Kind, projectID *string) ([]json.RawMessage, error) {
	return s.Store.List(s.fire(ctx), kind, projectID)
}

func (s *interceptStore) Audit(ctx context.Context, projectID, actorID, action, targetID string, at int64) error {
	err := s.Store.Audit(ctx, projectID, actorID, action, targetID, at)
	s.mu.Lock()
	if err == nil && s.armedBy != "" && action == s.armedBy {
		s.armed, s.armedBy = true, ""
	}
	s.mu.Unlock()
	return err
}

// after makes change once the next audit entry of action is written, before the service's next store call.
func (s *interceptStore) after(action string, change func(ctx context.Context)) {
	s.mu.Lock()
	s.armedBy, s.change = action, change
	s.mu.Unlock()
}

// scriptedSource is a provider whose pull requests are the ones the test sets and whose repository answers the
// recorded probe; every other call fails as an unavailable provider and is counted, so a test sees whether a
// service wrote anything.
type scriptedSource struct {
	mu     sync.Mutex
	pulls  map[string]*cstore.RemotePull
	probe  *sourceport.ProbeResult
	writes []string
	reads  []string
}

var _ sourceport.Port = (*scriptedSource)(nil)

func (s *scriptedSource) other(operation string, write bool) error {
	s.mu.Lock()
	defer s.mu.Unlock()
	if write {
		s.writes = append(s.writes, operation)
	} else {
		s.reads = append(s.reads, operation)
	}
	return domain.NewError(domain.ProviderUnavailable)
}

func (s *scriptedSource) wrote() []string {
	s.mu.Lock()
	defer s.mu.Unlock()
	return slices.Clone(s.writes)
}

func (s *scriptedSource) Probe(context.Context, sourceport.Target, sourceport.Credential) (*sourceport.ProbeResult, error) {
	if s.probe == nil {
		return nil, s.other("probe", false)
	}
	answer := *s.probe
	return &answer, nil
}

func (s *scriptedSource) Pull(_ context.Context, _ sourceport.Target, _ sourceport.Credential, remoteID string) (*cstore.RemotePull, error) {
	s.mu.Lock()
	defer s.mu.Unlock()
	remote, ok := s.pulls[remoteID]
	if !ok {
		return nil, domain.NewError(domain.NotFound)
	}
	var answer cstore.RemotePull
	raw, _ := json.Marshal(remote)
	_ = json.Unmarshal(raw, &answer)
	return &answer, nil
}

func (s *scriptedSource) Snapshot(context.Context, cstore.SourceConnection, sourceport.Credential, string) (*rt.RuntimeSnapshot, error) {
	return nil, s.other("snapshot", false)
}

func (s *scriptedSource) FindPull(context.Context, sourceport.Target, sourceport.Credential, string) (*cstore.RemotePull, error) {
	return nil, s.other("findPull", false)
}

func (s *scriptedSource) BranchPulls(context.Context, cstore.SourceConnection, sourceport.Credential, string) ([]sourceport.BranchPull, error) {
	return nil, s.other("branchPulls", false)
}

func (s *scriptedSource) ReadBranch(context.Context, cstore.SourceConnection, sourceport.Credential, string) (*string, error) {
	return nil, s.other("readBranch", false)
}

func (s *scriptedSource) ContainsCommit(context.Context, cstore.SourceConnection, sourceport.Credential, string, string) (*bool, error) {
	return nil, s.other("containsCommit", false)
}

func (s *scriptedSource) VerifyReviewer(context.Context, cstore.SourceConnection, sourceport.Credential, string) (*sourceport.ReviewerCheck, error) {
	return nil, s.other("verifyReviewer", false)
}

func (s *scriptedSource) Publish(context.Context, cstore.SourceConnection, sourceport.Credential, sourceport.PublishInput, sourceport.Authorize) (*cstore.RemotePull, error) {
	return nil, s.other("publish", true)
}

func (s *scriptedSource) RerunChecks(context.Context, cstore.SourceConnection, sourceport.Credential, *cstore.RemotePull, []string, sourceport.Authorize) ([]string, error) {
	return nil, s.other("rerunChecks", true)
}

func (s *scriptedSource) CIFailures(context.Context, cstore.SourceConnection, sourceport.Credential, *cstore.RemotePull, []string) ([]sourceport.CIFailure, error) {
	return nil, s.other("ciFailures", false)
}

func (s *scriptedSource) SetTierLabel(context.Context, cstore.SourceConnection, sourceport.Credential, *cstore.RemotePull, *reviewtier.Tier, sourceport.Authorize) error {
	return s.other("setTierLabel", true)
}

func (s *scriptedSource) UpsertTierComment(context.Context, cstore.SourceConnection, sourceport.Credential, *cstore.RemotePull, *string, string, sourceport.Authorize) (string, error) {
	return "", s.other("upsertTierComment", true)
}

func (s *scriptedSource) ReviewState(context.Context, cstore.SourceConnection, sourceport.Credential, *cstore.RemotePull, []string) (*sourceport.PullReviewState, error) {
	return nil, s.other("reviewState", false)
}

func (s *scriptedSource) RequestReview(context.Context, cstore.SourceConnection, sourceport.Credential, *cstore.RemotePull, sourceport.ReviewRequest, sourceport.Authorize) error {
	return s.other("requestReview", true)
}

func (s *scriptedSource) WithdrawReview(context.Context, cstore.SourceConnection, sourceport.Credential, *cstore.RemotePull, []string, sourceport.Authorize) error {
	return s.other("withdrawReview", true)
}

func (s *scriptedSource) TierComment(context.Context, cstore.SourceConnection, sourceport.Credential, *cstore.RemotePull) (*sourceport.TierComment, error) {
	return nil, s.other("tierComment", false)
}

func (s *scriptedSource) Merge(context.Context, cstore.SourceConnection, sourceport.Credential, *cstore.RemotePull, []string, sourceport.Authorize) error {
	return s.other("merge", true)
}

func (s *scriptedSource) CancelMerge(context.Context, cstore.SourceConnection, sourceport.Credential, *cstore.RemotePull, sourceport.Authorize) error {
	return s.other("cancelMerge", true)
}

// refreshing is the delivery service with a test's change made right after a refresh, once.
type refreshing struct {
	Deliveries
	mu     sync.Mutex
	change func(ctx context.Context)
}

func (r *refreshing) Refresh(ctx context.Context, actor *cstore.User, projectID, id string) (*Pull, error) {
	pull, err := r.Deliveries.Refresh(ctx, actor, projectID, id)
	r.mu.Lock()
	change := r.change
	r.change = nil
	r.mu.Unlock()
	if err == nil && change != nil {
		change(ctx)
	}
	return pull, err
}

// boundaryWorld is tier processing over the records a recorded call started from (or ended with), the scripted
// provider and the Go services wired as in production.
type boundaryWorld struct {
	t        *testing.T
	seed     *jsjson.Object
	store    *interceptStore
	source   *scriptedSource
	delivery *refreshing
	a        *Automation
	now      int64
}

// newBoundaryWorld seeds the records of the named seed's state ("before" or "after"), with the project secrets.
// Each pull request's provider answer is its stored remote.
func newBoundaryWorld(t *testing.T, name, state string) *boundaryWorld {
	t.Helper()
	seed := rpAt(boundarySeeds(), "seeds", name).(*jsjson.Object)
	db := apitest.NewDatabase(t)
	set := map[string][]string{}
	records := rpAt(seed, state).(*jsjson.Object)
	for _, kind := range records.Keys() {
		for _, record := range rpList(records, kind) {
			set[kind] = append(set[kind], rpJSON(record))
		}
	}
	rpSeed(t, db, set)
	s := db.Store()
	secrets := rpAt(boundarySeeds(), "secrets").(*jsjson.Object)
	source := &scriptedSource{pulls: map[string]*cstore.RemotePull{}}
	for _, record := range rpList(records, "projects") {
		id := rpText(record, "connection", "credentialId")
		secret, ok := rpAt(secrets, id).(*jsjson.Object)
		if !ok || rpText(secret, "projectId") != rpText(record, "id") {
			continue
		}
		var credential store.Credential
		if err := json.Unmarshal(jsjson.MustStringify(rpAt(secret, "credential")), &credential); err != nil {
			t.Fatal(err)
		}
		if err := s.Atomic(t.Context(), func(ctx context.Context) error {
			return s.SaveSecret(ctx, rpText(secret, "projectId"), id, credential)
		}); err != nil {
			t.Fatal(err)
		}
	}
	for _, record := range rpList(records, "pulls") {
		remote := rpDecoded[cstore.RemotePull](t, rpAt(record, "remote"))
		source.pulls[remote.RemoteID] = &remote
	}
	for _, entry := range rpList(seed, "source") {
		if rpText(entry, "operation") == "probe" && rpAt(entry, "failure") == nil {
			probe := rpDecoded[sourceport.ProbeResult](t, rpAt(entry, "answer"))
			source.probe = &probe
		}
	}
	w := &boundaryWorld{t: t, seed: seed, store: &interceptStore{Store: s}, source: source}
	now, _ := seed.Number("now")
	w.now = int64(now)
	c, err := platform.NewContext(platform.Dependencies{Store: w.store, Source: source, DecisionBasis: requestshandler.RelevantDecisionBasis,
		Now: func() int64 { return w.now }})
	if err != nil {
		t.Fatal(err)
	}
	tickets := ticketshandler.Waits{Ctx: c}
	delivery := deliveryhandler.NewDelivery(c, projectshandler.NewApprovals(c, requestshandler.DecisionScope{Ctx: c}), tickets)
	runs := runshandler.NewRuns(c, projectshandler.NewApprovals(c, requestshandler.DecisionScope{Ctx: c}), reviewhandler.AcceptReview)
	w.delivery = &refreshing{Deliveries: DeliveryOf(delivery)}
	w.a = New(c, w.delivery, runs, landing.NewLanding(c, delivery, runs, tickets), tickets)
	delivery.ReleaseTierLabel = w.a.ReleaseTierLabel
	return w
}

func (w *boundaryWorld) user(id string) *cstore.User {
	w.t.Helper()
	user, err := deliveryrecords.RequireValue[cstore.User](w.t.Context(), w.a.ctx, "users", id)
	if err != nil {
		w.t.Fatal(err)
	}
	return user
}

func (w *boundaryWorld) pull(id string) *Pull {
	w.t.Helper()
	pull, err := deliveryrecords.Require[cstore.PullsClass](context.Background(), w.a.ctx, "pulls", id)
	if err != nil {
		w.t.Fatal(err)
	}
	return pull
}

func (w *boundaryWorld) audits(projectID string) []store.AuditEntry {
	w.t.Helper()
	entries, err := w.store.Store.History(context.Background(), projectID, 0, store.PageSize)
	if err != nil {
		w.t.Fatal(err)
	}
	return entries
}

// put stores a changed record of kind as another writer would, outside the service's transactions.
func (w *boundaryWorld) put(ctx context.Context, kind store.Kind, id string, change func(record *jsjson.Object)) {
	w.t.Helper()
	err := w.store.Store.Atomic(ctx, func(ctx context.Context) error {
		raw, err := w.store.Store.Require(ctx, kind, id)
		if err != nil {
			return err
		}
		value, _ := jsjson.ParseBytes(raw)
		record := value.(*jsjson.Object).Clone()
		revision, _ := record.Number("revision")
		change(record)
		_, err = w.store.Store.Put(ctx, kind, jsjson.MustStringify(record), int64(revision))
		return err
	})
	if err != nil {
		w.t.Error(err)
	}
}

func floorOf(pull *Pull) (cstore.TierFloor, bool) { return pull.Value.TierFloor.Get() }

func judgmentOf(pull *Pull) (cstore.PullTierJudgment, bool) { return pull.Value.TierJudgment.Get() }

// The higher of two racing raises stays the floor: the one that commits second either raises the floor further
// or is refused, never lowering it, and the judgment follows the floor
// (automation.test.ts > keeps the higher floor when two raises race).
func TestTwoRacingRaisesKeepTheHigherFloor(t *testing.T) {
	for round := range 6 {
		t.Run(string(rune('a'+round)), func(t *testing.T) {
			w := newBoundaryWorld(t, "raceJudged", "after")
			pullID := rpText(rpAt(w.seed, "args"), "run", "pullTask", "pullId")
			projectID := w.pull(pullID).Value.ProjectID
			if judgment, ok := judgmentOf(w.pull(pullID)); !ok || judgment.Tier != cstore.PullTierLabelLow {
				t.Fatalf("the seed's pull request is not judged low")
			}
			admin, err := w.a.ctx.Administrator(t.Context(), projectID)
			if err != nil || admin == nil {
				t.Fatal("no administrator", err)
			}
			tiers := []string{"high", "medium"}
			if round%2 == 1 {
				tiers = []string{"medium", "high"}
			}
			errs := make([]error, 2)
			var wg sync.WaitGroup
			for i, tier := range tiers {
				wg.Go(func() {
					_, errs[i] = w.a.Raise(context.Background(), admin, projectID, pullID, jsjson.Obj("tier", tier))
				})
			}
			wg.Wait()
			if errs[0] != nil && errs[1] != nil {
				t.Fatalf("both raises failed: %v, %v", errs[0], errs[1])
			}
			for _, err := range errs {
				if code := codeOf(err); err != nil && code != domain.InvalidInput && code != domain.Conflict {
					t.Errorf("a raise failed with %v", err)
				}
			}
			stored := w.pull(pullID)
			floor, ok := floorOf(stored)
			judgment, judged := judgmentOf(stored)
			if !ok || floor.Tier != cstore.PullTierLabelHigh || !judged || judgment.Tier != cstore.PullTierLabelHigh {
				t.Errorf("floor %+v judgment %+v, want both high", floor, judgment.Tier)
			}
		})
	}
}

// Two validated revisions activated at once leave exactly one active rubric, and the revision no longer active
// is kept as a revision, not overwritten (review-rubric-validation.test.ts > leaves exactly one active rubric
// when two validated revisions activate at once).
func TestTwoActivationsLeaveOneActiveRubric(t *testing.T) {
	for round := range 4 {
		t.Run(string(rune('a'+round)), func(t *testing.T) {
			w := newBoundaryWorld(t, "activation", "before")
			args := rpAt(w.seed, "args")
			projectID, first := rpText(args, "projectId"), rpText(args, "id")
			revision, _ := args.(*jsjson.Object).Number("revision")
			const second = "00000000-0000-4000-8000-0000000000b2"
			raw, err := w.store.Store.Require(t.Context(), "policies", first)
			if err != nil {
				t.Fatal(err)
			}
			value, _ := jsjson.ParseBytes(raw)
			clone := value.(*jsjson.Object).Clone().Set("id", second).Set("name", "Other")
			if err := w.store.Store.Atomic(t.Context(), func(ctx context.Context) error {
				_, err := w.store.Store.Put(ctx, "policies", jsjson.MustStringify(clone.Set("revision", 0.0)), 0)
				return err
			}); err != nil {
				t.Fatal(err)
			}
			stored, _ := w.store.Store.Require(t.Context(), "policies", second)
			copied, _ := jsjson.ParseBytes(stored)
			secondRevision, _ := copied.(*jsjson.Object).Number("revision")
			admin := w.user(rpText(args, "actor"))
			errs := make([]error, 2)
			var wg sync.WaitGroup
			for i, target := range [][2]any{{first, revision}, {second, secondRevision}} {
				wg.Go(func() {
					_, errs[i] = w.a.Activate(context.Background(), admin, projectID, target[0].(string), target[1].(float64))
				})
			}
			wg.Wait()
			for _, err := range errs {
				if err != nil && codeOf(err) != domain.Conflict {
					t.Errorf("an activation failed with %v", err)
				}
			}
			policies, err := listValues[cstore.Policy](t.Context(), w.a.ctx, "policies", projectID)
			if err != nil {
				t.Fatal(err)
			}
			active, kept := 0, 0
			for _, policy := range policies {
				if policy.Status == cstore.PolicyStatusActive {
					active++
				}
				if policy.ID == first || policy.ID == second {
					kept++
				}
			}
			if active != 1 || kept != 2 {
				t.Errorf("%d active rubrics, %d of the two revisions kept; want 1 and 2", active, kept)
			}
		})
	}
}

// A withdrawal refuses, changing nothing of the raise, when another member's higher raise commits after the
// withdrawal was admitted and before its write; that raise stays the floor and was audited, the refused
// withdrawal left no record (review-tier-boundaries.test.ts > keeps a higher raise another member made while a
// withdrawal was admitted, refusing that withdrawal).
func TestWithdrawalRefusedWhenAHigherRaiseCameMeanwhile(t *testing.T) {
	w := newBoundaryWorld(t, "withdrawRaisedMeanwhile", "before")
	args := rpAt(w.seed, "args")
	projectID, pullID := rpText(args, "projectId"), rpText(args, "id")
	assignee := w.user(rpText(args, "actor"))
	admin, err := w.a.ctx.Administrator(t.Context(), projectID)
	if err != nil || admin == nil || admin.ID == assignee.ID {
		t.Fatal("no other administrator", err)
	}
	before := len(w.audits(projectID))
	interleaved := false
	w.delivery.change = func(ctx context.Context) {
		interleaved = true
		if _, err := w.a.Raise(ctx, admin, projectID, pullID, jsjson.Obj("tier", "high")); err != nil {
			t.Errorf("the administrator's raise: %v", err)
		}
	}
	_, err = w.a.Withdraw(t.Context(), assignee, projectID, pullID)
	if codeOf(err) != domain.Conflict || !interleaved {
		t.Fatalf("withdrawal %v (interleaved %v), want conflict", err, interleaved)
	}
	stored := w.pull(pullID)
	floor, ok := floorOf(stored)
	judgment, _ := judgmentOf(stored)
	if !ok || floor.Tier != cstore.PullTierLabelHigh || floor.ActorID != admin.ID || judgment.Tier != cstore.PullTierLabelHigh ||
		judgment.RequiredApprovals != 2 {
		t.Errorf("floor %+v judgment %s/%v, want the administrator's high raise", floor, judgment.Tier, judgment.RequiredApprovals)
	}
	var since []string
	for _, entry := range w.audits(projectID)[before:] {
		since = append(since, entry.Action)
	}
	if !slices.Contains(since, "pull.tier_raised") || slices.Contains(since, "pull.tier_withdrawn") {
		t.Errorf("audited since %v", since)
	}
}

// A withdrawal refuses, keeping the raise, its judgment and the audit log as they were, when the pull request
// closed after the withdrawal was admitted and before its write (review-tier-boundaries.test.ts > refuses a
// withdrawal whose pull request closed after it was admitted, keeping the raise).
func TestWithdrawalRefusedWhenThePullClosedMeanwhile(t *testing.T) {
	w := newBoundaryWorld(t, "withdrawClosedMeanwhile", "before")
	args := rpAt(w.seed, "args")
	projectID, pullID := rpText(args, "projectId"), rpText(args, "id")
	assignee := w.user(rpText(args, "actor"))
	w.delivery.change = func(ctx context.Context) {
		w.put(ctx, "pulls", pullID, func(record *jsjson.Object) {
			remote, _ := record.Object("remote")
			record.Set("remote", remote.Clone().Set("state", "closed"))
		})
	}
	before := w.audits(projectID)
	if _, err := w.a.Withdraw(t.Context(), assignee, projectID, pullID); codeOf(err) != domain.Conflict {
		t.Fatalf("withdrawal %v, want conflict", err)
	}
	stored := w.pull(pullID)
	floor, ok := floorOf(stored)
	judgment, _ := judgmentOf(stored)
	if !ok || floor.Tier != cstore.PullTierLabelHigh || floor.ActorID != assignee.ID || judgment.Tier != cstore.PullTierLabelHigh ||
		judgment.RequiredApprovals != 2 {
		t.Errorf("floor %+v judgment %s/%v, want the assignee's high raise", floor, judgment.Tier, judgment.RequiredApprovals)
	}
	if after := w.audits(projectID); len(after) != len(before) {
		t.Errorf("audit entries %d, want %d", len(after), len(before))
	}
}

// A recorded raise is answered as recorded even when its raiser is made a viewer right after it: the answer
// holds the raise as the floor, the raise is audited once as the raiser's, and while nobody may process the pull
// request (the requester is disabled too) its record says so and nothing is written on the provider under
// anyone's authority (review-tier-boundaries.test.ts > answers success to a raise whose raiser is made a viewer
// right after it is recorded while the requester still may / nobody may process the pull request).
func TestRecordedRaiseIsAnsweredAfterTheRaiserLostTheRole(t *testing.T) {
	for _, name := range []string{"raiseRequesterProcesses", "raiseNobodyProcesses"} {
		t.Run(name, func(t *testing.T) {
			w := newBoundaryWorld(t, name, "before")
			args := rpAt(w.seed, "args")
			projectID, pullID := rpText(args, "projectId"), rpText(args, "id")
			raiser := w.user(rpText(args, "actor"))
			nobody := name == "raiseNobodyProcesses"
			run, err := deliveryrecords.RequireValue[cstore.RunsClass](t.Context(), w.a.ctx, "runs", w.pull(pullID).Value.RunID)
			if err != nil {
				t.Fatal(err)
			}
			var remoteWrites []string
			w.store.after("pull.tier_raised", func(ctx context.Context) {
				w.put(ctx, "memberships", platform.MembershipID(projectID, raiser.ID), func(record *jsjson.Object) {
					record.Set("role", "viewer")
				})
				if nobody {
					w.put(ctx, "users", run.ActorID, func(record *jsjson.Object) { record.Set("enabled", false) })
				}
				remoteWrites = w.source.wrote()
			})
			before := len(w.audits(projectID))
			raised, err := w.a.Raise(t.Context(), raiser, projectID, pullID, jsjson.Obj("tier", "high"))
			if err != nil {
				t.Fatalf("raise: %v", err)
			}
			if floor, ok := floorOf(raised); !ok || floor.Tier != cstore.PullTierLabelHigh || floor.ActorID != raiser.ID {
				t.Errorf("answered floor %+v", floor)
			}
			raises := 0
			for _, entry := range w.audits(projectID)[before:] {
				if entry.Action == "pull.tier_raised" {
					raises++
					if entry.ActorID != raiser.ID {
						t.Errorf("the raise is audited as %s's", entry.ActorID)
					}
				}
			}
			if raises != 1 {
				t.Errorf("%d raises audited, want 1", raises)
			}
			if nobody {
				if !strings.Contains(strings.Join(raised.Value.MergeReasons, " "), reviewdomain.NoReconciler) {
					t.Errorf("merge reasons %q do not say nobody may process it", raised.Value.MergeReasons)
				}
				if got := w.source.wrote(); !slices.Equal(got, remoteWrites) {
					t.Errorf("provider writes after the role change: %v", got[len(remoteWrites):])
				}
			}
		})
	}
}
