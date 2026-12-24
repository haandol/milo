package automation

import (
	"context"
	"errors"
	"slices"
	"strings"
	"sync"
	"testing"

	"github.com/haandol/milo/server/internal/api/features/delivery/records"
	projectshandler "github.com/haandol/milo/server/internal/api/features/projects/handler"
	reviewdomain "github.com/haandol/milo/server/internal/api/features/review/domain"
	"github.com/haandol/milo/server/internal/api/platform"
	sourceport "github.com/haandol/milo/server/internal/connectors/source"
	cstore "github.com/haandol/milo/server/internal/contract/store"
	"github.com/haandol/milo/server/internal/domain"
	"github.com/haandol/milo/server/internal/jsjson"
	"github.com/haandol/milo/server/internal/store"
)

// The concurrency cases of the TypeScript tests whose calls the recorder cannot keep (a second call or a
// provider change lands while a recorded call runs): each starts from the records a recorded call of that test,
// or of a nearby one, began or ended with, and injects the concurrent change at the recorded port answer it
// happened during, or answers the provider calls that change leads to with a scripted provider.

// rpCaseOf is the recorded case of the call whose test name holds test and that keep accepts; the test fails
// without one.
func rpCaseOf(t *testing.T, test, call string, keep func(item *jsjson.Object) bool) *jsjson.Object {
	t.Helper()
	for _, value := range rpList(rpFixture(), "cases") {
		item := value.(*jsjson.Object)
		if strings.Contains(rpText(item, "test"), test) && rpText(item, "call") == call && (keep == nil || keep(item)) {
			return item
		}
	}
	t.Fatalf("no recorded %s call of %q", call, test)
	return nil
}

// rpAfter is the world of the records a recorded call ended with, with no recorded port answer: the next call
// of its test starts there, and a scripted provider answers it.
func rpAfter(t *testing.T, item *jsjson.Object) *replayWorld {
	t.Helper()
	next := jsjson.Obj("before", rpAt(item, "after"), "now", rpAt(item, "now"), "source", []any{}, "runner", []any{},
		"capabilities", rpAt(item, "capabilities"))
	return newReplayWorld(t, next)
}

// object is the stored record of kind with the id as its JSON object.
func (w *replayWorld) object(kind, id string) *jsjson.Object {
	raw, err := w.store.Get(context.Background(), store.Kind(kind), id)
	if err != nil || raw == nil {
		w.t.Fatalf("%s %s: %v", kind, id, err)
	}
	value, _ := jsjson.ParseBytes(raw)
	return value.(*jsjson.Object)
}

// objects are the project's stored records of kind.
func (w *replayWorld) objects(kind, projectID string) []*jsjson.Object {
	raws, err := w.store.List(context.Background(), store.Kind(kind), &projectID)
	if err != nil {
		w.t.Fatal(err)
	}
	out := []*jsjson.Object{}
	for _, raw := range raws {
		value, _ := jsjson.ParseBytes(raw)
		out = append(out, value.(*jsjson.Object))
	}
	return out
}

// change writes the record of kind with the id as edit leaves it, as the next revision; a new record (edit of
// nil) is written at revision 0.
func (w *replayWorld) change(_ context.Context, kind, id string, edit func(object *jsjson.Object) *jsjson.Object) {
	// A writer of its own, whatever call it runs beside.
	err := w.store.Atomic(context.Background(), func(ctx context.Context) error {
		raw, err := w.store.Get(ctx, store.Kind(kind), id)
		if err != nil {
			return err
		}
		var current *jsjson.Object
		expected := 0.0
		if raw != nil {
			value, _ := jsjson.ParseBytes(raw)
			current = value.(*jsjson.Object).Clone()
			expected = rpNumber(rpAt(current, "revision"))
		}
		_, err = w.store.Put(ctx, store.Kind(kind), jsjson.MustStringify(edit(current)), int64(expected))
		return err
	})
	if err != nil {
		w.t.Errorf("writing %s %s: %v", kind, id, err)
	}
}

// at runs change once, before the recorded answer of the first port call that matches.
func (w *replayWorld) at(matches func(operation string, entry *jsjson.Object) bool, change func(ctx context.Context)) {
	var once sync.Once
	w.beforeAnswer = func(ctx context.Context, operation string, entry *jsjson.Object) {
		if matches(operation, entry) {
			once.Do(func() { change(ctx) })
		}
	}
}

// reviewOf matches the review of the case whose pull request is remoteID.
func reviewOf(remoteID string) func(operation string, entry *jsjson.Object) bool {
	return func(operation string, entry *jsjson.Object) bool {
		return operation == "assess" && rpText(entry, "input", "pull", "remoteId") == remoteID
	}
}

func rpTexts(value any) []string { return deliveryrecords.Texts(value) }

// The reasons and problems the TypeScript tests read.
const (
	rejudge        = "등급 기준 개정이 바뀌어 다시 리뷰해야 합니다."
	barredRevision = "과소 등급이 기록된 개정은 활성화하지 않습니다. 새 개정으로 다시 검증하세요."
)

// underTierCase is the recorded validation of a drafted revision with the low (#13), high (#12) and same-diff
// medium (#14) cases that records #14's under-tier; withActive picks the one whose project also has an active
// revision of the same content judging the live pull request low.
func underTierCase(t *testing.T, withActive bool) *jsjson.Object {
	test := "stays in every later validation, of a new revision or of another draft"
	if withActive {
		test = "pauses the active revision when a revision with its content records the under-tier"
	}
	return rpCaseOf(t, test, "validate", func(item *jsjson.Object) bool {
		return rpAt(item, "result", "underTier") == true && len(rpList(item, "args", "exampleIds")) == 3
	})
}

// rpValidate makes the recorded validation call again on the world, with step (nil for none) and as actor.
func (w *replayWorld) rpValidate(item *jsjson.Object, actor *cstore.User, step *ValidationStep) (*Policy, error) {
	args := rpAt(item, "args")
	if actor == nil {
		actor = w.actor(rpAt(args, "actor"))
	}
	return w.automation.Validate(w.t.Context(), actor, rpText(args, "projectId"), rpText(args, "id"),
		rpNumber(rpAt(args, "revision")), rpTexts(rpAt(args, "exampleIds")), step)
}

// barred checks what a recorded under-tier leaves of the revision: it answered the stored revision with the
// under-tier of the same-diff case, a validation of it is refused (conflict) and it shows the barred problem.
func (w *replayWorld) barred(item *jsjson.Object, answer *Policy, same string) *jsjson.Object {
	t := w.t
	args := rpAt(item, "args")
	stored := w.object("policies", rpText(args, "id"))
	if answer == nil || rpJSON(answer.Object) != rpJSON(stored) {
		t.Errorf("the validation answered %v, the store holds %s", answer, rpJSON(stored))
	}
	if rpAt(stored, "underTier") != true || !slices.Equal(rpTexts(rpAt(stored, "underCases")), []string{same}) {
		t.Errorf("the revision keeps no under-tier of %s: %s", same, rpJSON(stored))
	}
	ids := rpTexts(rpAt(args, "exampleIds"))
	_, err := w.automation.Validate(t.Context(), w.actor(rpAt(args, "actor")), rpText(args, "projectId"), rpText(stored, "id"),
		rpNumber(rpAt(stored, "revision")), ids, nil)
	if codeOf(err) != domain.Conflict {
		t.Errorf("validating the barred revision again answered %v, want conflict", err)
	}
	record, err := w.automation.underTierRecord(t.Context(), rpText(args, "projectId"))
	if err != nil {
		t.Fatal(err)
	}
	if problems := reviewdomain.ActivationProblems(jsjson.MustStringify(stored), record); !slices.Contains(problems, barredRevision) {
		t.Errorf("activation problems %q lack %q", problems, barredRevision)
	}
	return stored
}

// review-rubric-under-tier.test.ts > an under-tier judged in a validation that does not finish > is recorded when
// another validation of the same revision finished meanwhile: the slow validation's review of #14 answers after a
// quick validation without #14 recorded its result on the revision; the under-tier is still recorded, the quick
// validation's result is kept, and the revision is barred.
func TestUnderTierIsRecordedWhenAnotherValidationFinishedMeanwhile(t *testing.T) {
	item := underTierCase(t, false)
	w := newReplayWorld(t, item)
	args := rpAt(item, "args")
	ids := rpTexts(rpAt(args, "exampleIds"))
	low, high, same := ids[0], ids[1], ids[2]
	quick := []any{
		jsjson.Obj("exampleId", low, "expected", "low", "judged", "low", "outcome", "match", "reasons", []any{}),
		jsjson.Obj("exampleId", high, "expected", "high", "judged", "high", "outcome", "match", "reasons", []any{}),
	}
	w.at(reviewOf("14"), func(ctx context.Context) {
		w.change(ctx, "policies", rpText(args, "id"), func(policy *jsjson.Object) *jsjson.Object {
			return policy.Set("validation", quick).Set("underTier", false).Set("underCases", []any{}).
				Set("unknownCases", nil).Set("validatedRulesDigest", platform.Hash(rpAt(policy, "rubric"))).
				Set("updatedAt", w.ctx.Now())
		})
	})
	answer, err := w.rpValidate(item, nil, nil)
	if err != nil {
		t.Fatalf("the slow validation failed: %v", err)
	}
	stored := w.barred(item, answer, same)
	if rpJSON(rpAt(stored, "validation")) != rpJSON(quick) {
		t.Errorf("the quick validation's result was replaced: %s", rpJSON(rpAt(stored, "validation")))
	}
}

// activatedMeanwhile injects, while the review of #14 runs, the quick validation's activation of the revision
// that the slow validation judges: it becomes the active revision in place of the earlier one, and the live pull
// request is judged low on it.
func activatedMeanwhile(w *replayWorld, item *jsjson.Object) {
	args := rpAt(item, "args")
	id, projectID := rpText(args, "id"), rpText(args, "projectId")
	actor := rpText(args, "actor")
	w.at(reviewOf("14"), func(ctx context.Context) {
		for _, policy := range w.objects("policies", projectID) {
			if rpText(policy, "status") == "active" {
				w.change(ctx, "policies", rpText(policy, "id"), func(other *jsjson.Object) *jsjson.Object {
					return other.Set("status", "paused").Set("updatedAt", w.ctx.Now())
				})
			}
		}
		w.change(ctx, "policies", id, func(policy *jsjson.Object) *jsjson.Object {
			return policy.Set("status", "active").Set("activatedBy", actor).Set("updatedAt", w.ctx.Now())
		})
		revision := rpNumber(rpAt(w.object("policies", id), "revision"))
		for _, pull := range w.objects("pulls", projectID) {
			if !jsjson.Truthy(rpAt(pull, "tierJudgment")) {
				continue
			}
			w.change(ctx, "pulls", rpText(pull, "id"), func(next *jsjson.Object) *jsjson.Object {
				judgment, _ := next.Object("tierJudgment")
				return next.Set("tierJudgment", judgment.Clone().Set("rubric", jsjson.Obj("id", id, "revision", revision))).
					Set("updatedAt", w.ctx.Now())
			})
		}
	})
}

// inForceNoMore checks what the write that recorded the under-tier did to the revision in force: it is paused
// together with the under-tier, no revision is active, every open judgment is cleared, and the pause is audited.
func (w *replayWorld) inForceNoMore(item *jsjson.Object, stored *jsjson.Object) {
	t := w.t
	projectID := rpText(item, "args", "projectId")
	if rpText(stored, "status") != "paused" {
		t.Errorf("the barred revision is %s, want paused", rpText(stored, "status"))
	}
	for _, policy := range w.objects("policies", projectID) {
		if rpText(policy, "status") == "active" {
			t.Errorf("revision %s is still active", rpText(policy, "id"))
		}
	}
	for _, pull := range w.objects("pulls", projectID) {
		if rpText(pull, "remote", "state") != "open" {
			continue
		}
		if !deliveryrecords.Nullish(rpAt(pull, "tierJudgment")) || rpText(pull, "mergeState") != "blocked" ||
			!slices.Equal(rpTexts(rpAt(pull, "mergeReasons")), []string{rejudge}) {
			t.Errorf("the open pull request keeps its judgment: %s", rpJSON(pull))
		}
	}
	history, err := w.store.History(t.Context(), projectID, 0, store.PageSize)
	if err != nil {
		t.Fatal(err)
	}
	if !slices.ContainsFunc(history, func(entry store.AuditEntry) bool {
		return entry.Action == "policy.under_tier_paused" && entry.TargetID == rpText(stored, "id")
	}) {
		t.Errorf("the pause is not audited: %v", history)
	}
}

// review-rubric-under-tier.test.ts > an under-tier recorded for the active revision or one with its content >
// pauses the revision an administrator activated while another validation of it was judging.
func TestUnderTierPausesTheRevisionActivatedWhileItsValidationJudged(t *testing.T) {
	item := underTierCase(t, true)
	w := newReplayWorld(t, item)
	activatedMeanwhile(w, item)
	answer, err := w.rpValidate(item, nil, nil)
	if err != nil {
		t.Fatalf("the slow validation failed: %v", err)
	}
	ids := rpTexts(rpAt(item, "args", "exampleIds"))
	stored := w.barred(item, answer, ids[2])
	w.inForceNoMore(item, stored)
}

// review-rubric-under-tier.test.ts > an under-tier recorded for the active revision or one with its content >
// pauses the revision activated meanwhile when a deferred validation of it records the under-tier: the
// validation runs as a control job's step, which records the cases judged before the under-tier on the job. That
// the job then completes is the control jobs' (not ported yet).
func TestUnderTierOfADeferredValidationPausesTheRevisionActivatedMeanwhile(t *testing.T) {
	item := underTierCase(t, true)
	w := newReplayWorld(t, item)
	args := rpAt(item, "args")
	projectID, id := rpText(args, "projectId"), rpText(args, "id")
	jobID := "4d39776a-0220-4e2c-a528-80470d7649cc"
	w.change(t.Context(), "controlJobs", jobID, func(*jsjson.Object) *jsjson.Object {
		return jsjson.Obj("id", jobID, "projectId", projectID, "revision", 0, "createdAt", w.ctx.Now(), "updatedAt", w.ctx.Now(),
			"action", "policy_validate", "targetId", id, "expectedRevision", rpNumber(rpAt(args, "revision")),
			"exampleIds", rpAt(args, "exampleIds"), "actorId", rpText(args, "actor"), "state", "running", "result", nil,
			"error", nil, "startedAt", w.ctx.Now(), "completedAt", nil)
	})
	activatedMeanwhile(w, item)
	step := w.rpStep(t, item, jsjson.Obj("progress", nil, "detach", true), id)
	answer, err := w.rpValidate(item, nil, step)
	if err != nil {
		t.Fatalf("the deferred validation failed: %v", err)
	}
	ids := rpTexts(rpAt(args, "exampleIds"))
	stored := w.barred(item, answer, ids[2])
	w.inForceNoMore(item, stored)
	job := w.object("controlJobs", jobID)
	if rows := rpList(job, "progress", "rows"); len(rows) != 2 || rpText(rows[0], "exampleId") != ids[0] || rpText(rows[1], "exampleId") != ids[1] {
		t.Errorf("the job's progress holds %s, want the two cases judged before the under-tier", rpJSON(rpAt(job, "progress")))
	}
}

// scriptedQueue is the provider of a live pull request Milo's conditional merge put in the provider's queue: a
// read answers the pull request as stored with whether it is still queued; a cancellation (refused first when
// refuse is set, before anything is sent) takes it out of the queue; a merge is counted and refused.
type scriptedQueue struct {
	mu      sync.Mutex
	w       *replayWorld
	pullID  string
	queued  bool
	refuse  int
	cancels int
	merges  int
}

func (q *scriptedQueue) remote() *jsjson.Object {
	remote, _ := q.w.object("pulls", q.pullID).Object("remote")
	q.mu.Lock()
	defer q.mu.Unlock()
	return remote.Clone().Set("mergeQueued", q.queued)
}

func (q *scriptedQueue) answer(ctx context.Context, operation string, _ []any, authorize sourceport.Authorize) (any, bool, error) {
	switch operation {
	case "pull":
		return q.remote(), true, nil
	case "cancelMerge":
		q.mu.Lock()
		refused := q.refuse > 0
		if refused {
			q.refuse--
		}
		q.mu.Unlock()
		if refused {
			return nil, true, domain.NewError(domain.ProviderDenied)
		}
		if err := authorize(ctx); err != nil {
			return nil, true, err
		}
		q.mu.Lock()
		q.queued, q.cancels = false, q.cancels+1
		q.mu.Unlock()
		return nil, true, nil
	case "merge":
		q.mu.Lock()
		q.merges++
		q.mu.Unlock()
		return nil, true, errors.New("no merge is expected")
	}
	return nil, false, nil
}

// queuedLow injects, with the activation (see activatedMeanwhile), the conditional merge Milo sent for the live
// pull request judged low on it, which the provider queued: its confirmed receipt and the queued remote state.
func queuedLow(w *replayWorld, item *jsjson.Object, refuse int) *scriptedQueue {
	args := rpAt(item, "args")
	projectID := rpText(args, "projectId")
	var pull *jsjson.Object
	for _, candidate := range w.objects("pulls", projectID) {
		if jsjson.Truthy(rpAt(candidate, "tierJudgment")) {
			pull = candidate
		}
	}
	if pull == nil {
		w.t.Fatal("no judged pull request")
	}
	pullID := rpText(pull, "id")
	queue := &scriptedQueue{w: w, pullID: pullID, queued: true, refuse: refuse}
	w.extra = queue.answer
	key := pullID + ":" + rpText(pull, "remote", "headSha") + ":" + platform.Hash("queued")
	receipt := projectshandler.ReceiptID(projectID, cstore.Merge, key)
	remote, _ := pull.Object("remote")
	ctx := w.t.Context()
	w.change(ctx, "operations", receipt, func(*jsjson.Object) *jsjson.Object {
		return jsjson.Obj("id", receipt, "projectId", projectID, "revision", 0, "createdAt", w.ctx.Now(), "updatedAt", w.ctx.Now(),
			"key", key, "kind", "merge", "actorId", rpText(args, "actor"), "targetId", pullID, "state", "confirmed",
			"fingerprint", platform.Hash("queued"), "result", rpJSON(remote.Clone().Set("mergeQueued", true)),
			"transmissionStarted", true, "settlement", nil, "intent", nil)
	})
	w.change(ctx, "pulls", pullID, func(next *jsjson.Object) *jsjson.Object {
		remote, _ := next.Object("remote")
		return next.Set("remote", remote.Clone().Set("mergeQueued", true)).Set("mergeState", "queued").
			Set("mergeReasons", []any{}).Set("mergeOperationKey", key)
	})
	activatedMeanwhile(w, item)
	return queue
}

// cancellations are the project's cancel_merge receipts.
func (w *replayWorld) cancellations(projectID string) []*jsjson.Object {
	var out []*jsjson.Object
	for _, operation := range w.objects("operations", projectID) {
		if rpText(operation, "kind") == "cancel_merge" {
			out = append(out, operation)
		}
	}
	return out
}

// review-rubric-under-tier.test.ts > an under-tier recorded for the active revision or one with its content >
// cancels the merge Milo queued on the low judgment of the revision it pauses (before any later pass, when an
// administrator or a contributor validates): the pause cancels Milo's queued merge under an administrator's
// authority before the validation answers, and nothing is merged.
func TestUnderTierCancelsTheMergeMiloQueuedOnTheRevisionItPauses(t *testing.T) {
	for _, who := range []string{"an administrator", "a contributor"} {
		t.Run(who, func(t *testing.T) {
			item := underTierCase(t, true)
			w := newReplayWorld(t, item)
			queue := queuedLow(w, item, 0)
			var validator *cstore.User
			if who == "a contributor" {
				validator = w.contributor(rpText(item, "args", "projectId"), "casey")
				// The recorded reviews were sent under the administrator who validated; this one under casey.
				for _, entry := range w.runner {
					// A copy: the fixture's entries are every test's.
					copied, _ := jsjson.Parse(rpJSON(entry.entry))
					entry.entry = copied.(*jsjson.Object)
					if scope, ok := rpAt(entry.entry, "input", "scope").(*jsjson.Object); ok {
						scope.Set("actorId", validator.ID)
					}
				}
			}
			answer, err := w.rpValidate(item, validator, nil)
			if err != nil {
				t.Fatalf("the slow validation failed: %v", err)
			}
			if rpText(answer.Object, "status") != "paused" || rpAt(answer.Object, "underTier") != true {
				t.Errorf("the validation answered %s", rpJSON(answer.Object))
			}
			projectID := rpText(item, "args", "projectId")
			cancellations := w.cancellations(projectID)
			if len(cancellations) != 1 || rpText(cancellations[0], "state") != "confirmed" {
				t.Errorf("cancellations %v, want one confirmed", cancellations)
			}
			if queue.queued || queue.cancels != 1 || queue.merges != 0 {
				t.Errorf("queued %v after %d cancellations and %d merges", queue.queued, queue.cancels, queue.merges)
			}
			pull := w.object("pulls", queue.pullID)
			if !deliveryrecords.Nullish(rpAt(pull, "tierJudgment")) || rpText(pull, "mergeState") != "blocked" || rpAt(pull, "remote", "mergeQueued") != false {
				t.Errorf("the pull request after the cancellation: %s", rpJSON(pull))
			}
		})
	}
}

// review-rubric-under-tier.test.ts > an under-tier recorded for the active revision or one with its content >
// keeps the pause and the under-tier when the provider refuses that cancellation, and cancels on the next pass:
// the refused cancellation sent nothing and leaves its receipt released; the next pass (the control loop's
// StopQueued, whose loop is not ported yet) cancels it.
func TestUnderTierKeepsThePauseWhenTheCancellationIsRefused(t *testing.T) {
	item := underTierCase(t, true)
	w := newReplayWorld(t, item)
	queue := queuedLow(w, item, 1)
	answer, err := w.rpValidate(item, nil, nil)
	if err != nil {
		t.Fatalf("the slow validation failed: %v", err)
	}
	args := rpAt(item, "args")
	projectID := rpText(args, "projectId")
	stored := w.object("policies", rpText(args, "id"))
	if rpText(answer.Object, "status") != "paused" || rpText(stored, "status") != "paused" || rpAt(stored, "underTier") != true {
		t.Errorf("the revision after the refused cancellation: %s", rpJSON(stored))
	}
	cancellations := w.cancellations(projectID)
	if len(cancellations) != 1 || rpAt(cancellations[0], "transmissionStarted") != false {
		t.Errorf("cancellations %v, want one never sent", cancellations)
	}
	if !queue.queued {
		t.Error("the refused cancellation took the pull request out of the queue")
	}
	if pull := w.object("pulls", queue.pullID); !deliveryrecords.Nullish(rpAt(pull, "tierJudgment")) {
		t.Errorf("the judgment stands: %s", rpJSON(pull))
	}
	if err := w.automation.StopQueued(t.Context(), w.actor(rpAt(args, "actor")), projectID, nil); err != nil {
		t.Fatalf("the next pass failed: %v", err)
	}
	confirmed := slices.ContainsFunc(w.cancellations(projectID), func(operation *jsjson.Object) bool {
		return rpText(operation, "state") == "confirmed"
	})
	if !confirmed || queue.queued || queue.merges != 0 {
		t.Errorf("the next pass left queued %v, confirmed %v, merges %d", queue.queued, confirmed, queue.merges)
	}
}

// contributor is a new enabled user with the name, a contributor of the project.
func (w *replayWorld) contributor(projectID, name string) *cstore.User {
	ctx := w.t.Context()
	w.change(ctx, "users", name, func(*jsjson.Object) *jsjson.Object {
		return jsjson.Obj("id", name, "projectId", "installation", "revision", 0, "createdAt", w.ctx.Now(), "updatedAt", w.ctx.Now(),
			"name", name, "operator", false, "enabled", true)
	})
	id := platform.MembershipID(projectID, name)
	w.change(ctx, "memberships", id, func(*jsjson.Object) *jsjson.Object {
		return jsjson.Obj("id", id, "projectId", projectID, "revision", 0, "createdAt", w.ctx.Now(), "updatedAt", w.ctx.Now(),
			"userId", name, "role", "contributor")
	})
	return w.actor(name)
}

// scriptedProvider answers reads after a recorded call of the same test: a pull request read as the stored
// remote edited by remote, and the probe the test's provider answered that call; any write fails and is counted.
type scriptedProvider struct {
	mu     sync.Mutex
	w      *replayWorld
	pullID string
	edit   func(remote *jsjson.Object) *jsjson.Object
	probe  any
	writes []string
}

func (p *scriptedProvider) answer(_ context.Context, operation string, _ []any, _ sourceport.Authorize) (any, bool, error) {
	switch operation {
	case "pull":
		remote, _ := p.w.object("pulls", p.pullID).Object("remote")
		return p.edit(remote.Clone()), true, nil
	case "probe":
		return p.probe, p.probe != nil, nil
	case "merge", "cancelMerge", "requestReview", "withdrawReview", "setTierLabel", "upsertTierComment":
		p.mu.Lock()
		p.writes = append(p.writes, operation)
		p.mu.Unlock()
		return nil, true, errors.New("no write is expected")
	}
	return nil, false, nil
}

// probeOf is the probe answer a recorded call received, nil for none.
func probeOf(item *jsjson.Object) any {
	for _, entry := range rpList(item, "source") {
		if rpText(entry, "operation") == "probe" {
			return rpAt(entry, "answer")
		}
	}
	return nil
}

// merge-conditions.test.ts > a merge of the head whose outcome is unclear > sends no merge of the head for other
// approvers while an earlier one stays unclear, and records the earlier one once a read shows it merged: after the
// held merge (a recorded call), the provider shows the earlier merge landed; the next merge settles it by that
// read, sends nothing, and records the merge as Milo's.
func TestTheEarlierUnclearMergeIsRecordedOnceAReadShowsItMerged(t *testing.T) {
	held := rpCaseOf(t, "sends no merge of the head for other approvers while an earlier one stays unclear", "merge",
		func(item *jsjson.Object) bool { return rpAt(item, "failure") == nil })
	w := rpAfter(t, held)
	args := rpAt(held, "args")
	projectID, pullID := rpText(args, "projectId"), rpText(args, "id")
	provider := &scriptedProvider{w: w, pullID: pullID, probe: probeOf(held), edit: func(remote *jsjson.Object) *jsjson.Object {
		return remote.Set("state", "merged").Set("mergeQueued", false)
	}}
	w.extra = provider.answer
	// The service wiring follows an observed merge with who merged it.
	w.delivery.OnMerged = func(ctx context.Context, pull *Pull, first bool) error {
		w.record("onMerged", jsjson.Obj("pull", pull.Value.ID, "first", first))
		return w.automation.RecordMerge(ctx, pull)
	}
	merged, err := w.automation.Merge(t.Context(), w.actor(rpAt(args, "actor")), projectID, pullID)
	if err != nil {
		t.Fatalf("the merge failed: %v", err)
	}
	if rpText(merged.Object, "mergeState") != "merged" {
		t.Errorf("merge state %s, want merged", rpText(merged.Object, "mergeState"))
	}
	var states []string
	for _, operation := range w.objects("operations", projectID) {
		if rpText(operation, "kind") == "merge" {
			states = append(states, rpText(operation, "state"))
		}
	}
	if !slices.Equal(states, []string{"confirmed"}) {
		t.Errorf("merge receipts %q, want the earlier one confirmed", states)
	}
	if len(provider.writes) != 0 {
		t.Errorf("provider writes %q, want none", provider.writes)
	}
	if by := rpText(w.object("pulls", pullID), "mergedBy", "by"); by != "milo" {
		t.Errorf("merged by %q, want milo", by)
	}
}

// merge-conditions.test.ts > stopping what Milo has not merged yet > cancels the provider queue Milo started and
// merges nothing new once the delivering run is stopped / the request is cancelled: after the control pass
// cancelled Milo's queue and processed the tier (recorded calls), Milo's merge is blocked with the stop's reason
// and sends nothing.
func TestNoMergeAfterTheQueueOfAStoppedChangeWasCancelled(t *testing.T) {
	for _, stop := range []struct{ test, reason string }{
		{"once the delivering run is stopped", "실행이 중단되었거나 종료 결과가 불명확합니다."},
		{"once the request is cancelled", "원본 요청이 취소되었습니다."},
	} {
		t.Run(stop.test, func(t *testing.T) {
			test := "cancels the provider queue Milo started and merges nothing new " + stop.test
			cancelled := rpCaseOf(t, test, "cancelQueued", nil)
			processed := rpCaseOf(t, test, "classify", nil)
			w := rpAfter(t, processed)
			args := rpAt(cancelled, "args")
			projectID, pullID := rpText(args, "projectId"), rpText(args, "id")
			project := w.object("projects", projectID)
			remote, _ := w.object("pulls", pullID).Object("remote")
			connection, _ := project.Object("connection")
			probe := jsjson.Obj("repositoryId", rpAt(connection, "repositoryId"), "repository", rpAt(connection, "repository"),
				"branchSha", rpAt(remote, "baseSha"), "cloneUrl", "", "capabilities", rpAt(connection, "capabilities"),
				"enforcedChecks", []any{})
			provider := &scriptedProvider{w: w, pullID: pullID, probe: probe, edit: func(remote *jsjson.Object) *jsjson.Object { return remote }}
			w.extra = provider.answer
			after, err := w.automation.Merge(t.Context(), w.actor(rpAt(args, "actor")), projectID, pullID)
			if err != nil {
				t.Fatalf("the merge failed: %v", err)
			}
			if rpText(after.Object, "mergeState") != "blocked" || !slices.Contains(rpTexts(rpAt(after.Object, "mergeReasons")), stop.reason) {
				t.Errorf("the merge answered %s %q, want blocked with %q", rpText(after.Object, "mergeState"),
					rpTexts(rpAt(after.Object, "mergeReasons")), stop.reason)
			}
			if len(provider.writes) != 0 || rpText(after.Object, "remote", "state") != "open" {
				t.Errorf("provider writes %q, remote %s", provider.writes, rpText(after.Object, "remote", "state"))
			}
			var merges int
			for _, operation := range w.objects("operations", projectID) {
				if rpText(operation, "kind") == "merge" {
					merges++
				}
			}
			if merges != 1 {
				t.Errorf("%d merge receipts, want only the one that queued it", merges)
			}
		})
	}
}
