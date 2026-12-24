package runshandler

import (
	"context"
	"encoding/json"
	"errors"
	"fmt"
	"math"
	"slices"
	"sort"
	"sync"

	profiledomain "github.com/haandol/milo/server/internal/api/features/profile/domain"
	"github.com/haandol/milo/server/internal/api/features/projects/handler/replaytest"
	"github.com/haandol/milo/server/internal/api/platform"
	"github.com/haandol/milo/server/internal/api/platform/ports"
	runtimeplatform "github.com/haandol/milo/server/internal/api/platform/runtime"
	"github.com/haandol/milo/server/internal/connectors/events"
	sourceport "github.com/haandol/milo/server/internal/connectors/source"
	rt "github.com/haandol/milo/server/internal/contract/runtime"
	cstore "github.com/haandol/milo/server/internal/contract/store"
	"github.com/haandol/milo/server/internal/domain"
	"github.com/haandol/milo/server/internal/jsjson"
)

// The fakes of the runs replay: each answers the calls the TypeScript service made on its port, in order, as the
// TypeScript port answered them, moves the replay's clock to when that answer came, and notes every call that
// differs from the recorded one.

// replayed is what one recorded runs call recorded of its ports and hooks (args.replay of the fixture).
type replayed struct {
	Runner       []runnerEntry     `json:"runner"`
	Conductors   []conductorEntry  `json:"conductors"`
	FirstStepMS  *float64          `json:"firstStepMs"`
	Observes     bool              `json:"observes"`
	Present      []string          `json:"present"`
	Capabilities json.RawMessage   `json:"capabilities"`
	Logs         []json.RawMessage `json:"logs"`
	Picks        []pickEntry       `json:"picks"`
	Spawned      []spawnEntry      `json:"spawned"`
	Hooks        []hookEntry       `json:"hooks"`
	// Revisions are earlier revisions of records the call may read by revision (as testdata/typescript-runs.json.gz
	// records them).
	Revisions []recordWrite `json:"revisions"`
}

// failed is a recorded failure: its code and kind (domain, infrastructure, detached, commitLimit, template:<phase>,
// thrown).
type failed struct {
	Failure *string `json:"failure"`
	Kind    *string `json:"kind"`
}

// err is the recorded failure as the Go port fails, nil for none.
func (f failed) err() error {
	if f.Failure == nil {
		return nil
	}
	code := domain.Code(*f.Failure)
	kind := ""
	if f.Kind != nil {
		kind = *f.Kind
	}
	switch kind {
	case "detached":
		return runtimeplatform.ErrWorkDetached
	case "infrastructure":
		return &runtimeplatform.InfrastructureFailure{Code: code}
	case "commitLimit":
		return &sourceport.CommitLimitExceeded{}
	case "thrown":
		return errors.New("the port failed")
	case "template:parse":
		return &profiledomain.TemplateError{Phase: profiledomain.TemplateParse}
	case "template:render":
		return &profiledomain.TemplateError{Phase: profiledomain.TemplateRender}
	}
	return domain.NewError(code)
}

type lifecycleEvent struct {
	Event   string          `json:"event"`
	WorkID  *string         `json:"workId"`
	Answer  *float64        `json:"answer"`
	Failure *string         `json:"failure"`
	Round   json.RawMessage `json:"round"`
}

type collectedEntry struct {
	Round json.RawMessage `json:"round"`
	RunID *string         `json:"runId"`
}

type runnerEntry struct {
	failed
	Operation string           `json:"operation"`
	Input     json.RawMessage  `json:"input"`
	Attach    *string          `json:"attach"`
	Detach    bool             `json:"detach"`
	Events    []lifecycleEvent `json:"events"`
	Followed  []string         `json:"followed"`
	RunID     string           `json:"runId"`
	Collected []collectedEntry `json:"collected"`
	Answer    json.RawMessage  `json:"answer"`
	Now       float64          `json:"now"`
	Writes    []recordWrite    `json:"writes"`
}

type conductorEntry struct {
	failed
	Operation string          `json:"operation"`
	RunID     string          `json:"runId"`
	Conductor string          `json:"conductor"`
	Answer    json.RawMessage `json:"answer"`
	Now       float64         `json:"now"`
}

type pickEntry struct {
	failed
	RunID  string  `json:"runId"`
	Answer *string `json:"answer"`
	Now    float64 `json:"now"`
}

type spawnEntry struct {
	ID   string `json:"id"`
	Step struct {
		Resuming bool    `json:"resuming"`
		Attach   *string `json:"attach"`
	} `json:"step"`
}

type hookEntry struct {
	failed
	Hook   string           `json:"hook"`
	ID     *string          `json:"id"`
	Args   json.RawMessage  `json:"args"`
	Events []lifecycleEvent `json:"events"`
	Answer json.RawMessage  `json:"answer"`
	Now    *float64         `json:"now"`
	Writes []recordWrite    `json:"writes"`
	Audits []struct {
		ProjectID string  `json:"projectId"`
		ActorID   string  `json:"actorId"`
		Action    string  `json:"action"`
		TargetID  string  `json:"targetId"`
		At        float64 `json:"at"`
	} `json:"audits"`
	Before *int `json:"before"`
	// inverse maps the TypeScript ids of the records the hook started from to the Go call's, once compared.
	inverse  map[string]string
	compared bool
}

// replayClock is the replay's clock: it stands at the call's start and moves to each recorded answer's time,
// the source port's (which moves the world's clock) as well as the other fakes'.
type replayClock struct {
	mu         sync.Mutex
	value      int64
	lastSource int64
	world      func() int64
}

func (c *replayClock) now() int64 {
	c.mu.Lock()
	defer c.mu.Unlock()
	if c.world != nil {
		if source := c.world(); source != c.lastSource {
			c.lastSource, c.value = source, source
		}
	}
	return c.value
}

func (c *replayClock) set(at float64) {
	c.mu.Lock()
	defer c.mu.Unlock()
	// A source answer that came before this one is seen now, so it never moves the clock back later.
	if c.world != nil {
		c.lastSource = c.world()
	}
	c.value = int64(at)
}

// mismatches are the differences the fakes noted, and the values they compare once the ids of the records the Go
// call created are mapped to the TypeScript call's (see compared).
type mismatches struct {
	mu    sync.Mutex
	list  []string
	pairs [][3]string
}

// compare notes values that must be the same once the Go call's new ids are mapped.
func (m *mismatches) compare(label, got, want string) {
	m.mu.Lock()
	defer m.mu.Unlock()
	m.pairs = append(m.pairs, [3]string{label, got, want})
}

// compared are the differences of the noted values, the Go ids mapped.
func (m *mismatches) compared(mapping map[string]string) []string {
	m.mu.Lock()
	defer m.mu.Unlock()
	var out []string
	for _, pair := range m.pairs {
		if got := replaceAll(pair[1], mapping); got != pair[2] {
			out = append(out, fmt.Sprintf("%s:\n got %s\nwant %s", pair[0], got, pair[2]))
		}
	}
	return out
}

func (m *mismatches) add(format string, args ...any) {
	m.mu.Lock()
	defer m.mu.Unlock()
	m.list = append(m.list, fmt.Sprintf(format, args...))
}

func (m *mismatches) all() []string {
	m.mu.Lock()
	defer m.mu.Unlock()
	return slices.Clone(m.list)
}

// codeText is a failure's public code as the recording names it, "" for none.
func codeText(err error) string {
	if err == nil {
		return ""
	}
	if code := replaytest.Code(err); code != "" {
		return string(code)
	}
	return "thrown"
}

func recordedText(code *string) string {
	if code == nil {
		return ""
	}
	return *code
}

// modelRound reads a recorded model-call round.
func modelRound(raw json.RawMessage) (runtimeplatform.ModelCallRound, error) {
	var round struct {
		WorkID      string         `json:"workId"`
		Model       *string        `json:"model"`
		Calls       []rt.ModelCall `json:"calls"`
		Interrupted bool           `json:"interrupted"`
	}
	err := json.Unmarshal(raw, &round)
	return runtimeplatform.ModelCallRound{WorkID: round.WorkID, Model: round.Model, Calls: round.Calls, Interrupted: round.Interrupted}, err
}

// replayLifecycle invokes the recorded lifecycle callbacks of a runner or pull task call in order, as the
// TypeScript port invoked them, and answers the failure that ended the call there, if any.
func replayLifecycle(ctx context.Context, label string, events []lifecycleEvent, lifecycle *runtimeplatform.Lifecycle, m *mismatches) error {
	for i, event := range events {
		switch event.Event {
		case "waiting":
			var err error
			if lifecycle == nil || lifecycle.Waiting == nil {
				m.add("%s: event %d waiting without a callback", label, i)
			} else {
				err = lifecycle.Waiting(ctx)
			}
			if got, want := codeText(err), recordedText(event.Failure); got != want {
				m.add("%s: waiting failed %q (%v), TypeScript %q", label, got, err, want)
			}
			if err != nil {
				return err
			}
		case "started":
			var answer float64
			var err error
			workID := ""
			if event.WorkID != nil {
				workID = *event.WorkID
			}
			if lifecycle == nil || lifecycle.Started == nil {
				m.add("%s: event %d started without a callback", label, i)
			} else {
				answer, err = lifecycle.Started(ctx, workID)
			}
			if got, want := codeText(err), recordedText(event.Failure); got != want {
				m.add("%s: started failed %q (%v), TypeScript %q", label, got, err, want)
			}
			if err != nil {
				return err
			}
			if event.Answer != nil && answer != *event.Answer {
				m.add("%s: started answered %v, TypeScript %v", label, answer, *event.Answer)
			}
		case "modelCalls":
			round, err := modelRound(event.Round)
			if err != nil {
				m.add("%s: model calls %v", label, err)
				continue
			}
			if lifecycle != nil && lifecycle.ModelCalls != nil {
				lifecycle.ModelCalls(round)
			}
		}
	}
	return nil
}

// fakeRunner answers the recorded runner calls.
type fakeRunner struct {
	mu      sync.Mutex
	calls   []runnerEntry
	next    int
	clock   *replayClock
	m       *mismatches
	answers map[*runtimeplatform.WorkResult]*jsjson.Object
	// write writes the execution records a TypeScript runner call wrote.
	write func(writes []recordWrite)
}

// observingRunner is the fake runner of a TypeScript runner that reads executions again.
type observingRunner struct{ *fakeRunner }

var (
	_ runtimeplatform.Runner   = (*fakeRunner)(nil)
	_ runtimeplatform.Observer = observingRunner{}
)

// answered moves the clock to when the recorded call answered and writes the execution records it wrote.
func (r *fakeRunner) answered(call *runnerEntry) {
	r.clock.set(call.Now)
	if len(call.Writes) > 0 && r.write != nil {
		r.write(call.Writes)
	}
}

func (r *fakeRunner) take(operation string) *runnerEntry {
	r.mu.Lock()
	defer r.mu.Unlock()
	if r.next >= len(r.calls) {
		r.m.add("an extra runner %s", operation)
		return nil
	}
	call := &r.calls[r.next]
	r.next++
	if call.Operation != operation {
		r.m.add("runner call %d: %s, TypeScript made %s", r.next, operation, call.Operation)
		return nil
	}
	return call
}

// decodeWork reads a recorded work result: the runtime contract's result and the execution it names.
func decodeWork(raw json.RawMessage) (*runtimeplatform.WorkResult, *jsjson.Object, error) {
	value, err := jsjson.ParseBytes(raw)
	object, ok := value.(*jsjson.Object)
	if err != nil || !ok {
		return nil, nil, fmt.Errorf("not an object")
	}
	contract := object.Clone()
	workID, _ := contract.String("workId")
	contract.Delete("workId")
	var result rt.RuntimeWorkResult
	if err := rt.Decode("runtimeWorkResult", jsjson.MustStringify(contract), &result); err != nil {
		return nil, nil, err
	}
	return &runtimeplatform.WorkResult{RuntimeWorkResult: result, WorkID: workID}, object, nil
}

func (r *fakeRunner) Readiness(context.Context) (runtimeplatform.ToolReadiness, error) {
	r.m.add("an unrecorded runner readiness call")
	return runtimeplatform.ToolReadiness{}, errors.New("unexpected")
}

func (r *fakeRunner) Perform(ctx context.Context, input any, lifecycle *runtimeplatform.Lifecycle) (*runtimeplatform.WorkResult, error) {
	call := r.take("perform")
	if call == nil {
		return nil, errors.New("an unexpected runner call")
	}
	label := fmt.Sprintf("perform %d", r.next)
	r.m.compare(label+" input", string(jsjson.MustStringify(snapshotSorted(input))), string(jsjson.MustStringify(snapshotSorted(jsonOf(call.Input)))))
	attach := ""
	if lifecycle != nil {
		attach = lifecycle.Attach
	}
	if want := recordedText(call.Attach); attach != want {
		r.m.add("%s attaches %q, TypeScript %q", label, attach, want)
	}
	if detach := lifecycle != nil && lifecycle.Detach != nil; detach != call.Detach {
		r.m.add("%s detaches %v, TypeScript %v", label, detach, call.Detach)
	}
	if err := replayLifecycle(ctx, label, call.Events, lifecycle, r.m); err != nil {
		r.answered(call)
		return nil, err
	}
	r.answered(call)
	if err := call.err(); err != nil {
		return nil, err
	}
	result, object, err := decodeWork(call.Answer)
	if err != nil {
		r.m.add("%s answer: %v", label, err)
		return nil, err
	}
	r.mu.Lock()
	r.answers[result] = object
	r.mu.Unlock()
	return result, nil
}

// snapshotSorted is a work input with its source snapshot's keys in sorted order: the Go source port answers a
// snapshot as the runtime contract's value, whose keys come in that type's field order, where the TypeScript port
// answered the provider's object as it built it. The runtime reads the snapshot by its keys, so only its key order
// differs; every other member is compared as sent.
func snapshotSorted(input any) any {
	object, ok := input.(*jsjson.Object)
	if !ok {
		return input
	}
	snapshot, ok := object.Get("snapshot")
	if !ok {
		return input
	}
	return object.Clone().Set("snapshot", sortedKeys(snapshot))
}

func sortedKeys(value any) any {
	switch value := value.(type) {
	case *jsjson.Object:
		keys := slices.Clone(value.Keys())
		sort.Strings(keys)
		out := jsjson.Obj()
		for _, key := range keys {
			member, _ := value.Get(key)
			out.Set(key, sortedKeys(member))
		}
		return out
	case []any:
		out := make([]any, len(value))
		for i, item := range value {
			out[i] = sortedKeys(item)
		}
		return out
	}
	return value
}

// resultObject is the recorded work result the fake answered, in the key order the TypeScript runner answered it.
func (r *fakeRunner) resultObject(result *runtimeplatform.WorkResult) *jsjson.Object {
	r.mu.Lock()
	defer r.mu.Unlock()
	if object, ok := r.answers[result]; ok {
		return object.Clone()
	}
	r.m.add("a work result the fake runner did not answer")
	return jsjson.Obj()
}

func (r *fakeRunner) Assess(context.Context, *jsjson.Object, *runtimeplatform.Lifecycle) (*rt.RuntimeReviewResult, error) {
	r.m.add("an unrecorded runner assess call")
	return nil, errors.New("unexpected")
}

func (r *fakeRunner) Check(context.Context, *jsjson.Object, *runtimeplatform.Lifecycle) (*rt.RuntimeCheckResult, error) {
	r.m.add("an unrecorded runner check call")
	return nil, errors.New("unexpected")
}

func (r *fakeRunner) collect(label string, entries []collectedEntry, collected runtimeplatform.CollectedRounds) {
	for _, entry := range entries {
		round, err := modelRound(entry.Round)
		if err != nil {
			r.m.add("%s collected: %v", label, err)
			continue
		}
		if collected != nil {
			collected(round, entry.RunID)
		}
	}
}

func (r *fakeRunner) Recover(_ context.Context, followed map[string]bool, collected runtimeplatform.CollectedRounds) (runtimeplatform.Recovery, error) {
	call := r.take("recover")
	if call == nil {
		return runtimeplatform.Recovery{}, errors.New("an unexpected runner call")
	}
	var got []string
	for id := range followed {
		got = append(got, id)
	}
	want := slices.Clone(call.Followed)
	sort.Strings(got)
	sort.Strings(want)
	if !slices.Equal(got, want) {
		r.m.add("recover follows %q, TypeScript %q", got, want)
	}
	r.collect("recover", call.Collected, collected)
	r.answered(call)
	if err := call.err(); err != nil {
		return runtimeplatform.Recovery{}, err
	}
	var answer struct {
		Terminated bool     `json:"terminated"`
		Followed   []string `json:"followed"`
	}
	if err := json.Unmarshal(call.Answer, &answer); err != nil {
		r.m.add("recover answer: %v", err)
	}
	return runtimeplatform.Recovery{Terminated: answer.Terminated, Followed: answer.Followed}, nil
}

func (r observingRunner) Observe(_ context.Context, runID string, collected runtimeplatform.CollectedRounds) (runtimeplatform.Observation, error) {
	call := r.take("observe")
	if call == nil {
		return "", errors.New("an unexpected runner call")
	}
	if call.RunID != runID {
		r.m.add("observe %s, TypeScript %s", runID, call.RunID)
	}
	r.collect("observe", call.Collected, collected)
	r.answered(call)
	if err := call.err(); err != nil {
		return "", err
	}
	var answer string
	_ = json.Unmarshal(call.Answer, &answer)
	return runtimeplatform.Observation(answer), nil
}

// fakeConductors answers the recorded conductor port calls; Started are the starts it was asked for, as
// "run conductor".
type fakeConductors struct {
	mu      sync.Mutex
	calls   []conductorEntry
	next    int
	clock   *replayClock
	m       *mismatches
	started []string
}

// timedConductors is the fake port of a TypeScript port that states its first-step time.
type timedConductors struct {
	*fakeConductors
	firstStep int64
}

func (c timedConductors) FirstStepMS() int64 { return c.firstStep }

func (c *fakeConductors) take(operation string) *conductorEntry {
	c.mu.Lock()
	defer c.mu.Unlock()
	if c.next >= len(c.calls) {
		c.m.add("an extra conductor %s", operation)
		return nil
	}
	call := &c.calls[c.next]
	c.next++
	if call.Operation != operation {
		c.m.add("conductor call %d: %s, TypeScript made %s", c.next, operation, call.Operation)
		return nil
	}
	return call
}

func (c *fakeConductors) Start(_ context.Context, runID, conductor string) error {
	call := c.take("start")
	if call == nil {
		return errors.New("an unexpected conductor call")
	}
	if call.RunID != runID {
		c.m.add("conductor start for %s, TypeScript %s", runID, call.RunID)
	}
	c.mu.Lock()
	c.started = append(c.started, runID+" "+conductor)
	c.mu.Unlock()
	c.clock.set(call.Now)
	return call.err()
}

func (c *fakeConductors) Live(context.Context) (map[string]struct{}, bool, error) {
	call := c.take("live")
	if call == nil {
		return nil, false, errors.New("an unexpected conductor call")
	}
	c.clock.set(call.Now)
	if err := call.err(); err != nil {
		return nil, false, err
	}
	var ids []string
	if err := json.Unmarshal(call.Answer, &ids); err != nil || ids == nil {
		return nil, false, nil
	}
	live := map[string]struct{}{}
	for _, id := range ids {
		live[id] = struct{}{}
	}
	return live, true, nil
}

// replayTrackers answers the trackers' capabilities as the TypeScript connectors answered them; the runs service
// calls nothing else of the trackers in a recorded call.
type replayTrackers struct {
	declared map[string]events.Capabilities
	m        *mismatches
}

var _ platform.EventPort = (*replayTrackers)(nil)

func (t *replayTrackers) Capabilities(provider string) events.Capabilities {
	if _, ok := t.declared[provider]; !ok {
		t.m.add("capabilities of %s, which TypeScript did not read", provider)
	}
	return t.declared[provider]
}

func (t *replayTrackers) unexpected(name string) error {
	t.m.add("an unrecorded tracker %s call", name)
	return errors.New("unexpected")
}

func (t *replayTrackers) Poll(context.Context, cstore.EventConnection, events.Credential, events.PollOptions) (*events.PollResult, error) {
	return nil, t.unexpected("poll")
}

func (t *replayTrackers) FetchIssues(context.Context, cstore.EventConnection, events.Credential, []string, map[string]string, *float64) ([]events.IncomingEvent, error) {
	return nil, t.unexpected("fetchIssues")
}

func (t *replayTrackers) TicketAccess(context.Context, cstore.EventConnection, events.Credential) (events.TicketAccess, error) {
	return events.TicketAccess{}, t.unexpected("ticketAccess")
}

func (t *replayTrackers) TicketWrite(context.Context, cstore.EventConnection, events.Credential, events.TicketWrite, events.TicketTransitionSending) (events.TicketWriteOutcome, error) {
	return events.TicketWriteOutcome{}, t.unexpected("ticketWrite")
}

func (t *replayTrackers) TicketReview(context.Context, cstore.EventConnection, events.Credential, events.TicketReviewWrite) (events.TicketReviewWriteResult, error) {
	return events.TicketReviewWriteResult{}, t.unexpected("ticketReview")
}

// fakePicks answers a dispatcher's picks as the TypeScript claim session answered them.
type fakePicks struct {
	mu    sync.Mutex
	calls []pickEntry
	next  int
	clock *replayClock
	m     *mismatches
}

func (p *fakePicks) pick(_ context.Context, run *cstore.RunsClass) (ClaimPick, error) {
	p.mu.Lock()
	defer p.mu.Unlock()
	if p.next >= len(p.calls) {
		p.m.add("an extra pick of %s", run.ID)
		return Skip, nil
	}
	call := p.calls[p.next]
	p.next++
	if call.RunID != run.ID {
		p.m.add("pick %d of %s, TypeScript picked %s", p.next, run.ID, call.RunID)
	}
	p.clock.set(call.Now)
	if err := call.err(); err != nil {
		return "", err
	}
	return ClaimPick(recordedText(call.Answer)), nil
}

// jsonOf is recorded JSON as a jsjson value (nil for none).
func jsonOf(raw json.RawMessage) any {
	if len(raw) == 0 {
		return nil
	}
	value, err := jsjson.ParseBytes(raw)
	if err != nil {
		return nil
	}
	return value
}

// infinite reads a recorded number that may be the recorder's "Infinity".
func infinite(raw json.RawMessage) float64 {
	var text string
	if json.Unmarshal(raw, &text) == nil {
		switch text {
		case "Infinity":
			return math.Inf(1)
		case "-Infinity":
			return math.Inf(-1)
		}
	}
	var number float64
	_ = json.Unmarshal(raw, &number)
	return number
}

var _ ports.ConductorPort = (*fakeConductors)(nil)

// tracedSource notes the probes and snapshots the Go service asked the recorded source port for, in order.
type tracedSource struct {
	sourceport.Port
	// clock is the replay's clock, whose lock also serializes the recorded port's calls: it moves the world's
	// clock, which the replay's clock reads.
	clock      *replayClock
	mu         sync.Mutex
	operations []string
}

func (s *tracedSource) note(operation string) {
	s.mu.Lock()
	defer s.mu.Unlock()
	s.operations = append(s.operations, operation)
}

func (s *tracedSource) Probe(ctx context.Context, target sourceport.Target, credential sourceport.Credential) (*sourceport.ProbeResult, error) {
	s.clock.mu.Lock()
	result, err := s.Port.Probe(ctx, target, credential)
	s.clock.mu.Unlock()
	if err != nil {
		s.note("probe failed: " + err.Error())
	} else {
		s.note("probe")
	}
	return result, err
}

func (s *tracedSource) Snapshot(ctx context.Context, connection cstore.SourceConnection, credential sourceport.Credential, sha string) (*rt.RuntimeSnapshot, error) {
	s.clock.mu.Lock()
	snapshot, err := s.Port.Snapshot(ctx, connection, credential, sha)
	s.clock.mu.Unlock()
	if err != nil {
		s.note("snapshot " + sha + " failed: " + err.Error())
	} else {
		s.note("snapshot " + sha)
	}
	return snapshot, err
}
