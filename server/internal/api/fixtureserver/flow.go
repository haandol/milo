package main

import (
	"bytes"
	"context"
	"encoding/json"
	"errors"
	"fmt"
	"io"
	"net/http"
	"os"
	"os/exec"
	"slices"
	"strings"
	"syscall"
	"time"

	"github.com/haandol/milo/server/internal/connectors/events"
	sourceport "github.com/haandol/milo/server/internal/connectors/source"
	cstore "github.com/haandol/milo/server/internal/contract/store"
	"github.com/haandol/milo/server/internal/domain/ticket"
	"github.com/haandol/milo/server/internal/jsjson"
)

// flowDefinition is the factory definition of the flow's repositories: which tickets are work, and the states
// Milo moves them to.
const flowDefinition = "---\n" + flowGates + `tracker:
  active_states: [Todo, In Progress]
  terminal_states: [Done]
  states:
    started: In Progress
    review: In Review
    done: Done
---
Keep the guide to one line.
`

// flowGates are the checks the flow's repositories require.
const flowGates = `checks:
  - name: test
    command: [node, --test]
    kind: test
requiredCi: [test]
`

// flowStill is how long a project may show no progress before what is awaited counts as never coming. Work that
// goes on slowly, as on a loaded machine, is waited for.
const flowStill = time.Minute

// flowInterval is how far Milo's clock moves when nothing runs, so that the next poll and reread are due.
const flowInterval = 61 * time.Second

// flowRun delivers tickets from their filing to their merge through Milo's own components: the API over HTTP, the
// control loop, the store, the artifacts and the Code Runtime with its isolation, the pinned Codex and the
// repository's checks. Only what is outside Milo is substituted: the repository provider (source.go), the tracker
// (flow_tracker.go), the model (flow_model.go) and the people, who act through the API, the tracker and the
// provider.
type flowRun struct {
	f       *fixture
	tracker *flowTracker
	runner  *flowRunner
	script  *script
	stop    func()
	url     string
	flow    flow
}

func (f *fixture) newFlow(ctx context.Context, name string, shipped *events.Connector) (*flowRun, error) {
	index := slices.IndexFunc(flows, func(entry flow) bool { return entry.name == name })
	if index < 0 {
		return nil, fmt.Errorf("no flow is named %q", name)
	}
	endpoint := os.Getenv("MILO_FLOW_OBJECT_ENDPOINT")
	if endpoint == "" {
		return nil, errors.New("MILO_FLOW_OBJECT_ENDPOINT names no test object store")
	}
	run := &flowRun{f: f, flow: flows[index], script: newScript(), tracker: &flowTracker{shipped: shipped, now: f.now, issues: map[string]*flowIssue{}}}
	// The runtime itself records its readiness.
	f.runner.recorded = true
	f.source.mergeMoves = true
	f.source.setBaseFiles(map[string]string{"MILO.md": flowDefinition, guideTestPath: "import assert from 'node:assert/strict'\n" +
		"import { readFileSync } from 'node:fs'\nimport test from 'node:test'\n\n" +
		"test('the guide is about the order lookup', () => {\n" +
		"  assert.match(readFileSync('" + guidePath + "', 'utf8'), /^Order lookup guide/)\n})\n"})
	var err error
	run.runner, run.stop, err = f.codeRuntime(ctx, endpoint, name, run.script)
	return run, err
}

// call is one API request as the user with token, answering its JSON.
func (r *flowRun) call(ctx context.Context, token, method, path string, body any) (*jsjson.Object, error) {
	var payload io.Reader
	if body != nil {
		payload = bytes.NewReader(jsjson.MustStringify(body))
	}
	request, err := http.NewRequestWithContext(ctx, method, r.url+path, payload)
	if err != nil {
		return nil, err
	}
	request.Header.Set("Authorization", "Bearer "+token)
	request.Header.Set("Content-Type", "application/json")
	response, err := http.DefaultClient.Do(request)
	if err != nil {
		return nil, err
	}
	defer response.Body.Close()
	answered, err := io.ReadAll(response.Body)
	if err != nil {
		return nil, err
	}
	if response.StatusCode >= 300 {
		return nil, fmt.Errorf("%s %s answered %d: %s", method, path, response.StatusCode, answered)
	}
	return object(answered), nil
}

// delivery is one ticket's way through its own project and repository.
type delivery struct {
	*flowRun
	ctx     context.Context
	name    string
	scope   string
	project string
}

func (d *delivery) admin(method, path string, body any) (*jsjson.Object, error) {
	return d.call(d.ctx, adminToken, method, "/api/projects/"+d.project+path, body)
}

func (d *delivery) state() (*jsjson.Object, error) { return d.admin(http.MethodGet, "/state", nil) }

func (d *delivery) note(format string, values ...any) {
	fmt.Printf("  %s\n", fmt.Sprintf(format, values...))
}

// working reports whether any run of the project is queued or executing.
func working(state *jsjson.Object) bool {
	for _, run := range list(state, "runs") {
		switch str(run, "status") {
		case "queued", "running", "stopping", "retry_wait":
			return true
		}
	}
	return false
}

// until waits for what the project's state must come to show. Once nothing runs, Milo's clock moves to its next
// poll, so the tracker is read again as in production.
func (d *delivery) until(what string, reached func(state *jsjson.Object) bool) (*jsjson.Object, error) {
	moved, last, idle := time.Now(), "", 0
	for {
		state, err := d.state()
		if err != nil {
			return nil, err
		}
		if reached(state) {
			d.note("%s", what)
			return state, nil
		}
		if shown := d.explain(state); shown != last {
			moved, last = time.Now(), shown
		}
		if time.Since(moved) > flowStill {
			return state, fmt.Errorf("never observed that %s\n%s", what, d.explain(state))
		}
		idle++
		if working(state) {
			idle = 0
		}
		if idle >= 8 {
			d.pass(1)
			idle = 0
		}
		select {
		case <-d.ctx.Done():
			return nil, d.ctx.Err()
		case <-time.After(250 * time.Millisecond):
		}
	}
}

// pass lets polling intervals pass, with a pass of the control loop after each.
func (d *delivery) pass(intervals int) {
	for range intervals {
		d.f.passing.Lock()
		d.f.offset.Add(flowInterval.Milliseconds())
		_ = d.f.services.Tick(d.ctx)
		d.f.passing.Unlock()
	}
}

// explain is where the project stands, by identities, states and codes alone.
func (d *delivery) explain(state *jsjson.Object) string {
	pick := func(kind string, keys ...string) []any {
		return mapped(list(state, kind), func(item any) any {
			picked := jsjson.NewObject()
			for _, key := range keys {
				picked.Set(key, at(item, key))
			}
			return picked
		})
	}
	return string(jsjson.MustStringify(jsjson.Obj(
		"runs", pick("runs", "kind", "status", "stage", "phase", "failure", "errorCode"),
		"requests", pick("requests", "state", "hold", "stateReason"), "decisions", pick("decisions", "status"),
		"pulls", pick("pulls", "status", "mergeState", "mergeReasons", "tierJudgment"),
		"receipts", len(list(state, "eventReceipts")), "ticket", d.shown())))
}

// shown is what the ticket itself shows: its state and Milo's comment.
func (d *delivery) shown() any {
	d.tracker.mu.Lock()
	defer d.tracker.mu.Unlock()
	issue := d.tracker.issues[d.scope]
	if issue == nil {
		return nil
	}
	return jsjson.Obj("state", issue.state, "comments", len(issue.comments))
}

func runsOf(state *jsjson.Object, kind string) []any {
	return filtered(list(state, "runs"), func(run any) bool { return str(run, "kind") == kind })
}

func require(holds bool, format string, values ...any) error {
	if holds {
		return nil
	}
	return fmt.Errorf(format, values...)
}

// connect connects a repository and its tracker as an administrator does: the repository's definition is
// activated, the baseline is prepared by the runtime and adopted, two members review, Milo merges by tier, and tickets come from the team's tracker.
func (r *flowRun) connect(ctx context.Context, name, scope string) (*delivery, error) {
	d := &delivery{flowRun: r, ctx: ctx, name: name, scope: scope}
	project, err := r.call(ctx, adminToken, http.MethodPost, "/api/projects", jsjson.Obj("name", name, "provider", "github",
		"origin", "https://api.github.com", "repository", "team/"+name, "branch", "main", "token", "fixture-source-secret",
		"checks", []any{jsjson.Obj("name", "test", "command", []any{"node", "--test"})}, "requiredCi", []any{"test"},
		"ontologyEnabled", false))
	if err != nil {
		return nil, err
	}
	d.project = str(project, "id")
	// The repository's definition is a candidate until an administrator activates it.
	defined := func(state *jsjson.Object) []any {
		return filtered(list(state, "profiles"), func(profile any) bool { return str(profile, "id") != str(state, "project", "profileId") })
	}
	state, err := d.until("the repository's definition is a candidate", func(state *jsjson.Object) bool { return len(defined(state)) == 1 })
	if err != nil {
		return nil, err
	}
	if _, err := d.admin(http.MethodPost, "/profiles/"+str(defined(state)[0], "id")+"/activate",
		jsjson.Obj("revision", at(state, "project", "revision"))); err != nil {
		return nil, err
	}
	if _, err := d.admin(http.MethodPost, "/runs", jsjson.Obj("kind", "baseline")); err != nil {
		return nil, err
	}
	state, err = d.until("the runtime prepared the baseline", func(state *jsjson.Object) bool {
		baselines := list(state, "baselines")
		return len(baselines) == 1 && str(baselines[0], "status") == "candidate"
	})
	if err != nil {
		return nil, err
	}
	baseline := list(state, "baselines")[0]
	if _, err := d.admin(http.MethodPost, "/baselines/"+str(baseline, "id")+"/adopt", jsjson.Obj("revision", at(baseline, "revision"))); err != nil {
		return nil, err
	}
	state, err = d.until("the baseline is adopted", func(state *jsjson.Object) bool { return str(state, "project", "baselineId") != "" })
	if err != nil {
		return nil, err
	}
	for _, id := range []string{"reviewer-a", "reviewer-b"} {
		if _, err := d.admin(http.MethodPut, "/members/"+id, jsjson.Obj("role", "contributor")); err != nil {
			return nil, err
		}
		if _, err := d.admin(http.MethodPut, "/reviewers/"+id, jsjson.Obj("identity", id)); err != nil {
			return nil, err
		}
	}
	if state, err = d.state(); err != nil {
		return nil, err
	}
	if _, err := d.admin(http.MethodPost, "/review-mode", jsjson.Obj("mode", "apply", "revision", at(state, "project", "revision"))); err != nil {
		return nil, err
	}
	_, err = d.admin(http.MethodPost, "/event-connections", jsjson.Obj("provider", "linear", "origin", "https://api.linear.app",
		"scope", scope, "token", "fixture-event-token"))
	return d, err
}

// approve has both reviewers approve the project's pull request on its current head.
func (d *delivery) approve(state *jsjson.Object) {
	remote := obj(list(state, "pulls")[0], "remote")
	head := str(remote, "headSha")
	d.f.source.mu.Lock()
	defer d.f.source.mu.Unlock()
	for _, id := range []string{"reviewer-a", "reviewer-b"} {
		d.f.source.reviews[str(remote, "remoteId")] = append(d.f.source.reviews[str(remote, "remoteId")],
			sourceport.PullReview{Identity: "user:" + id, State: "approved", SHA: &head})
	}
}

// target is the guide on the repository's target branch.
func (d *delivery) target() string {
	d.f.source.mu.Lock()
	defer d.f.source.mu.Unlock()
	return strings.TrimSpace(filesOf(d.f.source.snapshots[d.f.source.head("team/"+d.name)])[guidePath])
}

func opened(state *jsjson.Object) bool {
	pulls := list(state, "pulls")
	return len(pulls) == 1 && str(pulls[0], "tierJudgment", "tier") != ""
}

func merged(state *jsjson.Object) bool {
	pulls := list(state, "pulls")
	return len(pulls) == 1 && str(pulls[0], "remote", "state") == "merged"
}

// land waits for the pull request's tier, has the reviewers approve and waits for Milo's merge.
func (d *delivery) land(expected string) (*jsjson.Object, error) {
	state, err := d.until("the pull request is delivered and its tier judged", opened)
	if err != nil {
		return nil, err
	}
	if err := require(d.target() != expected, "the target branch changed before the merge"); err != nil {
		return nil, err
	}
	d.approve(state)
	if state, err = d.until("Milo merged it once its tier's reviewers approved", merged); err != nil {
		return nil, err
	}
	if err := require(d.target() == expected, "the target branch holds %q", d.target()); err != nil {
		return nil, err
	}
	return d.until("the ticket is shown as done", d.done)
}

func (d *delivery) done(*jsjson.Object) bool { return d.tracker.read(d.scope).state == stateDone }

// flow is one way a ticket goes, named by its project, with its team of the tracker.
type flow struct {
	name, scope string
	run         func(d *delivery) error
}

var flows = []flow{
	{"restoration-merges", "REST", (*delivery).restoration},
	{"incomplete-ticket-is-completed", "WHY", (*delivery).incomplete},
	{"new-contract-waits", "NEW", (*delivery).newContract},
	{"disputed-scenario-waits", "PLAN", (*delivery).disputed},
	{"withdrawn-ticket-pauses", "PAUSE", (*delivery).withdrawn},
	{"weakening-reaches-a-person", "WEAK", (*delivery).weakening},
}

const (
	restoreTitle = "Restore the order lookup guide's wording"
	restoredText = "Order lookup guide has a spelling error."
	restoreBody  = "The order lookup guide does not read as agreed.\nExpected: " + restoredText + "\n"
	restoreWhy   = "Why: Customers stop reading the guide at the broken word.\n"
)

// restoration: a ticket that reports behavior differing from an agreed contract is delivered without a decision.
func (d *delivery) restoration() error {
	d.tracker.open(d.scope, restoreTitle, restoreBody+restoreWhy)
	state, err := d.land(restoredText)
	if err != nil {
		return err
	}
	return require(len(list(state, "decisions")) == 0, "a decision was asked for a restoration")
}

// incomplete: a ticket without its reason waits for the requester, who is asked on the ticket.
func (d *delivery) incomplete() error {
	d.tracker.open(d.scope, restoreTitle, restoreBody)
	if _, err := d.until("the requester is asked for the missing reason on the ticket", func(state *jsjson.Object) bool {
		requests := list(state, "requests")
		if len(requests) != 1 || str(requests[0], "state") != "needs_clarification" {
			return false
		}
		for _, comment := range d.tracker.read(d.scope).comments {
			if strings.Contains(comment, "의도") {
				return true
			}
		}
		return false
	}); err != nil {
		return err
	}
	d.pass(3)
	state, err := d.state()
	if err != nil {
		return err
	}
	if err := require(len(runsOf(state, "change")) == 0 && len(list(state, "pulls")) == 0, "work went on without the reason"); err != nil {
		return err
	}
	d.note("no work starts while the reason is missing")
	d.tracker.edit(d.scope, func(issue *flowIssue) { issue.body = restoreWhy + issue.body })
	_, err = d.land(restoredText)
	return err
}

// newContract: functionality no agreed contract covers waits for the requirement owner's confirmation.
func (d *delivery) newContract() error {
	const wanted = "Order lookup guide explains how to filter orders by delivery status."
	d.tracker.open(d.scope, "Explain the delivery status filter", "This is new functionality.\nExpected: "+wanted+
		"\nWhy: Customers ask support how to filter their orders.\n")
	waiting := func(state *jsjson.Object) bool {
		decisions := list(state, "decisions")
		return len(decisions) == 1 && str(decisions[0], "status") == "proposed"
	}
	state, err := d.until("a decision is asked of the requirement owner", waiting)
	if err != nil {
		return err
	}
	d.pass(3)
	if state, err = d.state(); err != nil {
		return err
	}
	if err := require(waiting(state) && len(runsOf(state, "change")) == 0 && len(list(state, "pulls")) == 0,
		"code was made before the decision was confirmed"); err != nil {
		return err
	}
	d.note("no code is made while the decision waits")
	decision := list(state, "decisions")[0]
	if _, err := d.admin(http.MethodPost, "/decisions/"+str(decision, "id")+"/review",
		jsjson.Obj("revision", at(decision, "revision"), "action", "approve")); err != nil {
		return err
	}
	_, err = d.land(wanted)
	return err
}

// disputed: a scenario planning finds impossible goes back to the requirement owner, and no code is made until the
// requester corrected the ticket.
func (d *delivery) disputed() error {
	d.tracker.open(d.scope, restoreTitle, "Where: docs/handbook.md\n"+restoreBody+restoreWhy)
	disputed := func(state *jsjson.Object) bool {
		changes := runsOf(state, "change")
		return len(changes) == 1 && len(list(changes[0], "planReview", "problems")) > 0 &&
			str(list(state, "requests")[0], "state") == "needs_decision"
	}
	if _, err := d.until("planning reports that the scenario cannot be carried out", disputed); err != nil {
		return err
	}
	d.pass(4)
	state, err := d.state()
	if err != nil {
		return err
	}
	if err := require(disputed(state) && len(list(state, "pulls")) == 0 && len(list(runsOf(state, "change")[0], "changes")) == 0,
		"work went on with the disputed scenario: %s", d.explain(state)); err != nil {
		return err
	}
	d.note("no code is made while the scenario is disputed")
	told := false
	for _, comment := range d.tracker.read(d.scope).comments {
		told = told || strings.Contains(comment, "The repository has no docs/handbook.md.")
	}
	if err := require(told, "the ticket does not say why planning returned it: %v", d.tracker.read(d.scope).comments); err != nil {
		return err
	}
	d.note("the ticket says why planning returned it")
	d.tracker.edit(d.scope, func(issue *flowIssue) {
		issue.body = strings.Replace(issue.body, "docs/handbook.md", guidePath, 1)
		issue.labels = slices.DeleteFunc(issue.labels, func(label string) bool { return label == ticket.ReviewLabel })
	})
	_, err = d.land(restoredText)
	return err
}

// withdrawn: a ticket a person moves out of work pauses its request, which goes on where it stopped.
func (d *delivery) withdrawn() error {
	d.tracker.open(d.scope, restoreTitle, restoreBody+restoreWhy)
	before, err := d.until("the pull request is delivered and its tier judged", opened)
	if err != nil {
		return err
	}
	if _, err := d.until("the ticket is in review", func(*jsjson.Object) bool { return d.tracker.read(d.scope).state == stateReview }); err != nil {
		return err
	}
	held := func(state *jsjson.Object) bool {
		return len(list(state, "requests")) == 1 && obj(list(state, "requests")[0], "hold") != nil
	}
	d.tracker.edit(d.scope, func(issue *flowIssue) { issue.state = stateBacklog })
	if _, err := d.until("the request is held", held); err != nil {
		return err
	}
	// Everything its merge needs is there, so only the hold keeps it open.
	d.approve(before)
	d.pass(4)
	paused, err := d.state()
	if err != nil {
		return err
	}
	if err := require(held(paused) && !merged(paused) && len(list(paused, "runs")) == len(list(before, "runs")) &&
		d.tracker.read(d.scope).state == stateBacklog, "work went on for a withdrawn ticket: %s", d.explain(paused)); err != nil {
		return err
	}
	d.note("nothing is built or merged while the ticket is out of work")
	d.tracker.edit(d.scope, func(issue *flowIssue) { issue.state = stateProgress })
	after, err := d.until("Milo merged it once the ticket came back", merged)
	if err != nil {
		return err
	}
	same := func(kind, key string) bool {
		return str(list(before, kind)[0], key) == str(list(after, kind)[0], key)
	}
	return require(same("requests", "id") && same("pulls", "id") && len(runsOf(after, "change")) == 1 &&
		bytes.Equal(jsjson.MustStringify(at(runsOf(before, "change")[0], "usage")), jsjson.MustStringify(at(runsOf(after, "change")[0], "usage"))),
		"the ticket did not go on with the same request, pull request and usage")
}

// weakening: a pull request that removes a required check reaches a person, whatever approvals it has and although
// the model's review found nothing weakened.
func (d *delivery) weakening() error {
	d.tracker.open(d.scope, restoreTitle, restoreBody+restoreWhy)
	state, err := d.until("the pull request is delivered and its tier judged", opened)
	if err != nil {
		return err
	}
	// A person on neither reviewer list pushes to the pull request's branch.
	head := d.f.source.commitHuman(str(list(state, "pulls")[0], "remote", "remoteId"), text("user:colleague"), nil,
		func(files map[string]string) *cstore.DiffFile {
			files["MILO.md"] = strings.Replace(files["MILO.md"], flowGates, "", 1)
			return &cstore.DiffFile{Path: "MILO.md", Deletions: float64(strings.Count(flowGates, "\n")), Kind: cstore.FileKind("text"),
				Patch: text("@@ -2,5 +2,0 @@\n-" + strings.Join(strings.Split(strings.TrimSpace(flowGates), "\n"), "\n-"))}
		})
	if state, err = d.until("the head without the required check is judged", func(state *jsjson.Object) bool {
		return opened(state) && str(list(state, "pulls")[0], "remote", "headSha") == head &&
			str(list(state, "pulls")[0], "tierJudgment", "headSha") == head
	}); err != nil {
		return err
	}
	d.approve(state)
	if state, err = d.until("Milo leaves the merge to a person and says why", func(state *jsjson.Object) bool {
		return opened(state) && str(list(state, "pulls")[0], "mergeState") == "blocked" && len(list(list(state, "pulls")[0], "mergeReasons")) > 0
	}); err != nil {
		return err
	}
	d.note("reasons: %s", strings.Join(stringsOf(list(list(state, "pulls")[0], "mergeReasons")), " / "))
	d.pass(4)
	if state, err = d.state(); err != nil {
		return err
	}
	if err := require(!merged(state), "Milo merged a change that removes a required check"); err != nil {
		return err
	}
	// The person's merge at the provider is the end Milo takes over.
	answered, err := d.f.mergePull(d.ctx, map[string]json.RawMessage{"projectId": jsjson.MustStringify(d.project)})
	if err != nil || answered.status != http.StatusOK {
		return errors.Join(err, fmt.Errorf("the person's merge answered %d", answered.status))
	}
	if _, err := d.until("the person's merge is taken over", merged); err != nil {
		return err
	}
	_, err = d.until("the ticket is shown as done", d.done)
	return err
}

// deliver runs the flow through the API at url.
func (r *flowRun) deliver(ctx context.Context, url string) error {
	r.url = url
	for _, id := range []string{"reviewer-a", "reviewer-b"} {
		if err := r.f.user(ctx, id, id, false, "test-"+id+"-token"); err != nil {
			return err
		}
	}
	d, err := r.connect(ctx, r.flow.name, r.flow.scope)
	if err != nil {
		return err
	}
	return r.flow.run(d)
}

// everyFlow delivers every flow side by side, each in a process of its own with its own table and runtime, and
// prints what each observed; for one that failed also what Milo logged.
func everyFlow(ctx context.Context) error {
	executable, err := os.Executable()
	if err != nil {
		return err
	}
	type outcome struct {
		name        string
		seen, wrote bytes.Buffer
		took        time.Duration
		err         error
	}
	ended := make(chan *outcome)
	for _, flow := range flows {
		go func() {
			result, started := &outcome{name: flow.name}, time.Now()
			command := exec.CommandContext(ctx, executable, "-flow", flow.name)
			command.Stdout, command.Stderr = &result.seen, &result.wrote
			command.Cancel = func() error { return command.Process.Signal(syscall.SIGTERM) }
			command.WaitDelay = 10 * time.Second
			result.err = command.Run()
			result.took = time.Since(started).Round(time.Second)
			ended <- result
		}()
	}
	failed := []string{}
	for range flows {
		result := <-ended
		state := "passed"
		if result.err != nil {
			state = "FAILED"
			failed = append(failed, result.name)
		}
		fmt.Printf("%s %s in %s\n%s", result.name, state, result.took, result.seen.String())
		if result.err != nil {
			fmt.Print(result.wrote.String())
		}
	}
	if len(failed) > 0 {
		return fmt.Errorf("flows failed: %s", strings.Join(failed, ", "))
	}
	return nil
}
