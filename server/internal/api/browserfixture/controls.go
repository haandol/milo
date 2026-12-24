package main

import (
	"context"
	"encoding/json"
	"errors"
	"fmt"
	"net/http"
	"strings"
	"time"

	deliveryhandler "github.com/haandol/milo/server/internal/api/features/delivery/handler"
	profilehandler "github.com/haandol/milo/server/internal/api/features/profile/handler"
	runshandler "github.com/haandol/milo/server/internal/api/features/runs/handler"
	ticketshandler "github.com/haandol/milo/server/internal/api/features/tickets/handler"
	"github.com/haandol/milo/server/internal/connectors/events"
	sourceport "github.com/haandol/milo/server/internal/connectors/source"
	rt "github.com/haandol/milo/server/internal/contract/runtime"
	cstore "github.com/haandol/milo/server/internal/contract/store"
	"github.com/haandol/milo/server/internal/domain"
	"github.com/haandol/milo/server/internal/domain/budget"
	factorysettings "github.com/haandol/milo/server/internal/domain/factory"
	"github.com/haandol/milo/server/internal/jsjson"
	"github.com/haandol/milo/server/internal/store"
)

// answer is a control's answer: its status and JSON body.
type answer struct {
	status int
	body   any
}

func ok(body any) answer { return answer{http.StatusOK, body} }

func refusal(status int, message string) answer {
	return answer{status, map[string]any{"error": message}}
}

// controls are the fixture's arrangements of provider state, each a POST under /__fixture/ with the operator's
// token.
func (f *fixture) controls() http.Handler {
	routes := map[string]func(ctx context.Context, input map[string]json.RawMessage) (answer, error){
		"adopt-guide-model":    f.adoptGuideModel,
		"hold":                 f.hold,
		"release":              f.release,
		"merge-batch":          f.mergeBatch,
		"exhaust-comparisons":  f.exhaustComparisons,
		"definition":           f.definition,
		"ci-left-to-people":    f.ciLeftToPeople,
		"flaky-ci":             f.flakyCI,
		"unclear-integration":  f.unclearIntegration,
		"allowance-used":       f.allowanceUsed,
		"required-ci":          f.requiredCI,
		"ticket-writes":        f.ticketWrites,
		"tracker-issue":        f.trackerIssue,
		"protection-approvals": f.protectionApprovals,
		"unconfirmed-end":      f.unconfirmedEnd,
		"capability":           f.capability,
		"installation-agent":   f.installationAgent,
	}
	for name, control := range f.agentControls() {
		routes[name] = control
	}
	return http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		respond := func(result answer) {
			w.Header().Set("Content-Type", "application/json; charset=utf-8")
			w.WriteHeader(result.status)
			_ = json.NewEncoder(w).Encode(result.body)
		}
		route := routes[strings.TrimPrefix(r.URL.Path, "/__fixture/")]
		if route == nil || r.Method != http.MethodPost {
			respond(refusal(http.StatusNotFound, "no such fixture control"))
			return
		}
		if r.Header.Get("Authorization") != "Bearer "+adminToken {
			respond(refusal(http.StatusForbidden, "fixture only"))
			return
		}
		input := map[string]json.RawMessage{}
		if r.ContentLength != 0 {
			if err := json.NewDecoder(r.Body).Decode(&input); err != nil {
				respond(refusal(http.StatusBadRequest, "a JSON object is required"))
				return
			}
		}
		f.passing.Lock()
		result, err := route(r.Context(), input)
		f.passing.Unlock()
		if err != nil {
			fmt.Println("browser fixture control", r.URL.Path, "failed:", err)
			var public *domain.Error
			if errors.As(err, &public) {
				respond(refusal(http.StatusConflict, string(public.Code)))
				return
			}
			respond(refusal(http.StatusInternalServerError, err.Error()))
			return
		}
		respond(result)
	})
}

func field[T any](input map[string]json.RawMessage, key string) (T, bool) {
	var value T
	raw, present := input[key]
	if !present || string(raw) == "null" {
		return value, false
	}
	if json.Unmarshal(raw, &value) != nil {
		return value, false
	}
	return value, true
}

// record is a stored record as an ordered object.
func (f *fixture) record(ctx context.Context, kind store.Kind, id string) (*jsjson.Object, error) {
	raw, err := f.store.Require(ctx, kind, id)
	if err != nil {
		return nil, err
	}
	return object(raw), nil
}

// change writes a record again with what change sets on it, in one transaction.
func (f *fixture) change(ctx context.Context, kind store.Kind, id string, change func(record *jsjson.Object) error) (*jsjson.Object, error) {
	var saved *jsjson.Object
	err := f.store.Atomic(ctx, func(ctx context.Context) error {
		current, err := f.record(ctx, kind, id)
		if err != nil {
			return err
		}
		if err := change(current); err != nil {
			return err
		}
		revision, _ := num(current, "revision")
		raw, err := f.guards.Put(ctx, kind, jsjson.MustStringify(current), int64(revision))
		saved = object(raw)
		return err
	})
	return saved, err
}

// project is a project record and its typed value.
func (f *fixture) project(ctx context.Context, id string) (*cstore.Project, error) {
	raw, err := f.store.Require(ctx, "projects", id)
	if err != nil {
		return nil, err
	}
	var project cstore.Project
	if err := cstore.Decode("projects", raw, &project); err != nil {
		return nil, err
	}
	return &project, nil
}

// firstPull is the project's first pull request record.
func (f *fixture) firstPull(ctx context.Context, projectID string) (*jsjson.Object, error) {
	pulls, err := f.store.List(ctx, "pulls", &projectID)
	if err != nil || len(pulls) == 0 {
		return nil, err
	}
	return object(pulls[0]), nil
}

// work runs one task to its end as the dispatcher would, driving the queue until it ends.
func (f *fixture) work(ctx context.Context, projectID string, kind cstore.TaskKind) (*jsjson.Object, error) {
	raw, err := f.services.Runs.Enqueue(ctx, f.actor, projectID, kind, nil, runshandler.EnqueueOptions{})
	if err != nil {
		return nil, err
	}
	id := str(object(raw), "id")
	var run *jsjson.Object
	for pass := 0; pass < 40; pass++ {
		if err := f.services.Runs.Tick(ctx); err != nil {
			return nil, err
		}
		if err := f.services.Runs.Idle(ctx); err != nil {
			return nil, err
		}
		if run, err = f.record(ctx, "runs", id); err != nil {
			return nil, err
		}
		if status := str(run, "status"); status == "completed" || status == "failed" || status == "cancelled" {
			break
		}
		time.Sleep(100 * time.Millisecond)
	}
	return run, nil
}

// adoptGuideModel makes the project adopt a model whose terms cite the guide every fixture pull request changes,
// so the files of its examples and pull requests map to one business boundary.
func (f *fixture) adoptGuideModel(ctx context.Context, input map[string]json.RawMessage) (answer, error) {
	projectID, given := field[string](input, "projectId")
	if !given {
		return refusal(http.StatusBadRequest, "projectId is required"), nil
	}
	project, err := f.project(ctx, projectID)
	if err != nil {
		return answer{}, err
	}
	snapshot, err := f.source.Snapshot(ctx, project.Connection, sourceCredential, base)
	if err != nil {
		return answer{}, err
	}
	var guide rt.RuntimeSnapshotFile
	for _, file := range snapshot.Files {
		if file.Path == "docs/guide.md" {
			guide = file
		}
	}
	if _, err := f.change(ctx, "projects", projectID, func(record *jsjson.Object) error {
		record.Set("ontologyEnabled", true)
		return nil
	}); err != nil {
		return answer{}, err
	}
	run, err := f.work(ctx, projectID, "ontology")
	if err != nil {
		return answer{}, err
	}
	resultID := str(run, "resultId")
	if resultID == "" {
		return refusal(http.StatusServiceUnavailable, "ontology run "+str(run, "status")+"/"+str(run, "stage")), nil
	}
	changed, err := f.change(ctx, "ontologies", resultID, func(record *jsjson.Object) error {
		record.Set("concepts", mapped(list(record, "concepts"), func(concept any) any {
			return spread(concept.(*jsjson.Object), "importance", "low", "sourceVerdict", "stated",
				"evidence", []any{jsjson.Obj("path", guide.Path, "digest", guide.Digest, "quote", jsjson.Trim(*guide.Content))})
		}))
		return nil
	})
	if err != nil {
		return answer{}, err
	}
	revision, _ := num(changed, "revision")
	if _, err := f.services.Baselines.AdoptOntology(ctx, f.actor, projectID, str(changed, "id"), int64(revision),
		profilehandler.OntologyAdopted); err != nil {
		return answer{}, err
	}
	return ok(map[string]any{"ok": true}), nil
}

// sourceCredential is what the fixture's source is asked with; it reads no credential.
var sourceCredential = sourceport.Credential{}

func (f *fixture) hold(ctx context.Context, input map[string]json.RawMessage) (answer, error) {
	projectID, given := field[string](input, "projectId")
	if !given {
		return refusal(http.StatusBadRequest, "projectId is required"), nil
	}
	if _, err := f.project(ctx, projectID); err != nil {
		return answer{}, err
	}
	held := &hold{projectID: projectID, planRevision: -1, released: make(chan struct{})}
	if phase, given := field[string](input, "phase"); given {
		held.phase = phase
		if revision, given := field[float64](input, "planRevision"); given {
			held.planRevision = revision
		}
	}
	f.runner.mu.Lock()
	if f.runner.held != nil {
		close(f.runner.held.released)
	}
	f.runner.held = held
	f.runner.mu.Unlock()
	return ok(map[string]any{"ok": true}), nil
}

func (f *fixture) release(context.Context, map[string]json.RawMessage) (answer, error) {
	f.runner.mu.Lock()
	if f.runner.held != nil {
		close(f.runner.held.released)
		f.runner.held = nil
	}
	f.runner.mu.Unlock()
	return ok(map[string]any{"ok": true}), nil
}

// baseline runs the project's baseline and adopts its candidate.
func (f *fixture) baseline(ctx context.Context, projectID string) error {
	run, err := f.work(ctx, projectID, "baseline")
	if err != nil {
		return err
	}
	candidate, err := f.record(ctx, "baselines", str(run, "resultId"))
	if err != nil {
		return err
	}
	revision, _ := num(candidate, "revision")
	_, err = f.services.Baselines.Adopt(ctx, f.actor, projectID, str(candidate, "id"), int64(revision))
	return err
}

// moveBranch makes commit, with files changed from the base files, the head of the project's repository.
func (f *fixture) moveBranch(repository, commit string, files map[string]string, parent bool) {
	f.source.mu.Lock()
	defer f.source.mu.Unlock()
	f.source.snapshots[commit] = snapshot(with(f.source.files, files), commit)
	if parent {
		f.source.parents[commit] = []string{f.source.head(repository)}
	}
	f.source.branches[strings.ToLower(repository)] = commit
}

// mergeBatch has the administrator merge the project's improvement batch: the default branch then holds its
// MILO.md, Milo observes the definition and the baseline follows the merged version. Only the project's own
// repository moves.
func (f *fixture) mergeBatch(ctx context.Context, input map[string]json.RawMessage) (answer, error) {
	projectID, given := field[string](input, "projectId")
	if !given {
		return refusal(http.StatusBadRequest, "projectId is required"), nil
	}
	runs, err := f.store.List(ctx, "runs", &projectID)
	if err != nil {
		return answer{}, err
	}
	batchID := ""
	for _, raw := range runs {
		if run := object(raw); at(run, "improvement") != nil {
			batchID = str(run, "id")
		}
	}
	if batchID == "" {
		return refusal(http.StatusNotFound, "no improvement batch"), nil
	}
	pulls, err := f.store.List(ctx, "pulls", &projectID)
	if err != nil {
		return answer{}, err
	}
	var pull *jsjson.Object
	for _, raw := range pulls {
		if item := object(raw); str(item, "runId") == batchID {
			pull = item
			break
		}
	}
	if pull == nil {
		return refusal(http.StatusNotFound, "no pull request of the batch"), nil
	}
	f.source.update(str(pull, "remote", "remoteId"), func(remote *cstore.RemotePull) { remote.State = cstore.RemotePullStateMerged })
	if _, err := f.services.Delivery.Refresh(ctx, f.actor, projectID, str(pull, "id")); err != nil {
		return answer{}, err
	}
	project, err := f.project(ctx, projectID)
	if err != nil {
		return answer{}, err
	}
	f.moveBranch(project.Connection.Repository, sha("merged-definition-"+improvedDefinition), map[string]string{"MILO.md": improvedDefinition}, false)
	if _, err := f.services.FactoryDefinitions.Observe(ctx, f.actor, projectID, nil); err != nil {
		return answer{}, err
	}
	if err := f.baseline(ctx, projectID); err != nil {
		return answer{}, err
	}
	return ok(map[string]any{"ok": true}), nil
}

func (f *fixture) exhaustComparisons(ctx context.Context, input map[string]json.RawMessage) (answer, error) {
	projectID, given := field[string](input, "projectId")
	if !given {
		return refusal(http.StatusBadRequest, "projectId is required"), nil
	}
	if _, err := f.project(ctx, projectID); err != nil {
		return answer{}, err
	}
	f.guards.mu.Lock()
	f.guards.exhausted[projectID] = true
	f.guards.mu.Unlock()
	return ok(map[string]any{"ok": true}), nil
}

// definition has someone merge content as the project's MILO.md, or with path as its factory loop definition;
// only the project's own repository moves, and Milo observes the definition at once instead of on its next
// control pass. With late, Milo's observation of the project's definition stays to come instead.
func (f *fixture) definition(ctx context.Context, input map[string]json.RawMessage) (answer, error) {
	projectID, given := field[string](input, "projectId")
	content, hasContent := field[string](input, "content")
	if !given || !hasContent {
		return refusal(http.StatusBadRequest, "projectId and content are required"), nil
	}
	project, err := f.project(ctx, projectID)
	if err != nil {
		return answer{}, err
	}
	path, _ := field[string](input, "path")
	late, _ := field[bool](input, "late")
	file := path
	if file == "" {
		file = "MILO.md"
	}
	tip := sha("definition-" + project.ID + path + content)
	if late {
		f.guards.mu.Lock()
		f.guards.late[projectID] = true
		f.guards.mu.Unlock()
	}
	f.moveBranch(project.Connection.Repository, tip, map[string]string{file: content}, false)
	if late {
		return ok(map[string]any{"commit": tip, "status": nil}), nil
	}
	var raw json.RawMessage
	if path == factorysettings.FactoryLoopPath {
		raw, err = f.services.FactoryDefinitions.FactoryLoop.Observe(ctx, f.actor, projectID, nil, nil)
	} else {
		raw, err = f.services.FactoryDefinitions.Observe(ctx, f.actor, projectID, nil)
	}
	if err != nil {
		return answer{}, err
	}
	record := object(raw)
	return ok(map[string]any{"commit": str(record, "commit"), "status": at(record, "status")}), nil
}

// ciLeftToPeople fails the project's pull request's required CI after its request used its whole allowance,
// so Milo leaves the failure to people.
func (f *fixture) ciLeftToPeople(ctx context.Context, input map[string]json.RawMessage) (answer, error) {
	projectID, given := field[string](input, "projectId")
	if !given {
		return refusal(http.StatusBadRequest, "projectId is required"), nil
	}
	project, err := f.project(ctx, projectID)
	if err != nil {
		return answer{}, err
	}
	pull, err := f.firstPull(ctx, projectID)
	if err != nil || pull == nil {
		return refusal(http.StatusNotFound, "no pull request"), err
	}
	f.source.update(str(pull, "remote", "remoteId"), func(remote *cstore.RemotePull) {
		remote.UpToDate = cstore.Of(true)
		for i := range remote.Checks {
			remote.Checks[i].HeadSHA, remote.Checks[i].Status = remote.HeadSHA, cstore.CiCheckStatusFailed
		}
	})
	if err := f.store.Atomic(ctx, func(ctx context.Context) error {
		if _, err := f.change(ctx, "profiles", project.ProfileID, func(profile *jsjson.Object) error {
			factory := obj(profile, "factory")
			if factory == nil {
				factory = jsjson.NewObject()
				profile.Set("factory", factory)
			}
			landing := obj(factory, "landing")
			if landing == nil {
				landing = jsjson.NewObject()
				factory.Set("landing", landing)
			}
			landing.Set("ciRetries", 0)
			return nil
		}); err != nil {
			return err
		}
		_, err := f.change(ctx, "runs", str(pull, "runId"), func(run *jsjson.Object) error {
			var typed cstore.RunsClass
			if err := cstore.Decode("runs", jsjson.MustStringify(run), &typed); err != nil {
				return err
			}
			run.Set("rounds", budget.RunBudget(&typed).Limits.Rounds)
			return nil
		})
		return err
	}); err != nil {
		return answer{}, err
	}
	refreshed, err := f.services.Delivery.Refresh(ctx, f.actor, projectID, str(pull, "id"))
	if err != nil {
		return answer{}, err
	}
	if project, err = f.project(ctx, projectID); err != nil {
		return answer{}, err
	}
	if err := f.services.Landing.Consider(ctx, f.actor, project, refreshed); err != nil {
		return answer{}, err
	}
	return ok(map[string]any{"ok": true}), nil
}

// flakyCI fails the project's pull request's required CI on its head, lets Milo re-run it once, and has the
// re-run pass in a new execution, so Milo records the check flaky on that head.
func (f *fixture) flakyCI(ctx context.Context, input map[string]json.RawMessage) (answer, error) {
	projectID, given := field[string](input, "projectId")
	if !given {
		return refusal(http.StatusBadRequest, "projectId is required"), nil
	}
	pull, err := f.firstPull(ctx, projectID)
	if err != nil || pull == nil {
		return refusal(http.StatusNotFound, "no pull request"), err
	}
	for _, status := range []cstore.CiCheckStatus{cstore.CiCheckStatusFailed, cstore.CiCheckStatusPassed} {
		f.source.update(str(pull, "remote", "remoteId"), func(remote *cstore.RemotePull) {
			remote.UpToDate = cstore.Of(true)
			remote.Checks = []cstore.CiCheck{{Name: "test", HeadSHA: remote.HeadSHA, Status: status, Trusted: true, Enforced: true,
				Execution: cstore.Of("flaky-" + string(status))}}
		})
		refreshed, err := f.services.Delivery.Refresh(ctx, f.actor, projectID, str(pull, "id"))
		if err != nil {
			return answer{}, err
		}
		project, err := f.project(ctx, projectID)
		if err != nil {
			return answer{}, err
		}
		if err := f.services.Landing.Consider(ctx, f.actor, project, refreshed); err != nil {
			return answer{}, err
		}
	}
	latest, err := f.record(ctx, "pulls", str(pull, "id"))
	if err != nil {
		return answer{}, err
	}
	return ok(map[string]any{"ciFlaky": at(latest, "ciFlaky")}), nil
}

// unclearIntegration makes the project's pull request fall behind its target so Milo integrates it, with the
// provider's answer lost and its branch no longer readable; the target then moves again, so landing waits for
// the read-back.
func (f *fixture) unclearIntegration(ctx context.Context, input map[string]json.RawMessage) (answer, error) {
	projectID, given := field[string](input, "projectId")
	if !given {
		return refusal(http.StatusBadRequest, "projectId is required"), nil
	}
	project, err := f.project(ctx, projectID)
	if err != nil {
		return answer{}, err
	}
	pull, err := f.firstPull(ctx, projectID)
	if err != nil || pull == nil {
		return refusal(http.StatusNotFound, "no pull request"), err
	}
	remoteID := str(pull, "remote", "remoteId")
	moveTarget := func(n int) (*deliveryhandler.Pull, error) {
		tip := sha(fmt.Sprintf("unclear-integration-%s%d", project.ID, n))
		f.moveBranch(project.Connection.Repository, tip, map[string]string{"src/order.ts": fmt.Sprintf("moved %d\n", n)}, true)
		f.source.update(remoteID, func(remote *cstore.RemotePull) { remote.UpToDate = cstore.Of(false) })
		return f.services.Delivery.Refresh(ctx, f.actor, projectID, str(pull, "id"))
	}
	f.source.mu.Lock()
	f.source.unfindable[str(pull, "remote", "branch")] = true
	f.source.losePublishResponse = true
	f.source.mu.Unlock()
	moved, err := moveTarget(1)
	if err == nil {
		err = f.services.Landing.Consider(ctx, f.actor, project, moved)
	}
	f.source.mu.Lock()
	f.source.losePublishResponse = false
	f.source.mu.Unlock()
	var public *domain.Error
	if err != nil && !(errors.As(err, &public) && public.Code == domain.OutcomeUnknown) {
		return answer{}, err
	}
	if project, err = f.project(ctx, projectID); err != nil {
		return answer{}, err
	}
	if moved, err = moveTarget(2); err != nil {
		return answer{}, err
	}
	if err := f.services.Landing.Consider(ctx, f.actor, project, moved); err != nil {
		return answer{}, err
	}
	latest, err := f.record(ctx, "pulls", str(pull, "id"))
	if err != nil {
		return answer{}, err
	}
	return ok(map[string]any{"landing": at(latest, "landing")}), nil
}

// allowanceUsed makes the request behind the project's pull request use its whole allowance when a person commits
// to the pull request, so the new head's re-check and review cannot start.
func (f *fixture) allowanceUsed(ctx context.Context, input map[string]json.RawMessage) (answer, error) {
	projectID, given := field[string](input, "projectId")
	if !given {
		return refusal(http.StatusBadRequest, "projectId is required"), nil
	}
	pull, err := f.firstPull(ctx, projectID)
	if err != nil || pull == nil {
		return refusal(http.StatusNotFound, "no pull request"), err
	}
	if _, err := f.change(ctx, "runs", str(pull, "runId"), func(run *jsjson.Object) error {
		var typed cstore.RunsClass
		if err := cstore.Decode("runs", jsjson.MustStringify(run), &typed); err != nil {
			return err
		}
		run.Set("activeMs", budget.RunBudget(&typed).Limits.ActiveMS)
		return nil
	}); err != nil {
		return answer{}, err
	}
	f.source.pushHuman(str(pull, "remote", "remoteId"), text("user:contributor"), nil)
	return ok(map[string]any{"ok": true}), nil
}

// requiredCI makes the provider report the project's pull request's required test CI on its head as status (or
// not at all with missing), with files long changed files when given; Milo then reads it.
func (f *fixture) requiredCI(ctx context.Context, input map[string]json.RawMessage) (answer, error) {
	projectID, given := field[string](input, "projectId")
	status, _ := field[string](input, "status")
	if !given || (status != "missing" && status != "pending" && status != "passed") {
		return refusal(http.StatusBadRequest, "projectId and status are required"), nil
	}
	files, _ := field[int](input, "files")
	pull, err := f.firstPull(ctx, projectID)
	if err != nil || pull == nil {
		return refusal(http.StatusNotFound, "no pull request"), err
	}
	lines := make([]string, 40)
	for line := range lines {
		lines[line] = fmt.Sprintf("-old line %d\n+new line %d", line, line)
	}
	patch := strings.Join(lines, "\n")
	f.source.update(str(pull, "remote", "remoteId"), func(remote *cstore.RemotePull) {
		remote.Checks = []cstore.CiCheck{}
		if status != "missing" {
			remote.Checks = []cstore.CiCheck{{Name: "test", HeadSHA: remote.HeadSHA, BaseSHA: nil, Status: cstore.CiCheckStatus(status),
				Trusted: true, Enforced: true}}
		}
		if files > 0 {
			remote.Files = []cstore.DiffFile{}
			for index := range files {
				remote.Files = append(remote.Files, cstore.DiffFile{Path: fmt.Sprintf("docs/long-%d.md", index), Additions: 40,
					Deletions: 40, Patch: text(patch), Kind: cstore.FileKind("text")})
			}
		}
	})
	if _, err := f.services.Delivery.Refresh(ctx, f.actor, projectID, str(pull, "id")); err != nil {
		return answer{}, err
	}
	return ok(map[string]any{"ok": true}), nil
}

// ticketWrites configures the write-back of the given connections and, with issue, receives that issue on one
// of them as a new request; Milo then reflects the project's tickets at once instead of on its next control
// pass.
func (f *fixture) ticketWrites(ctx context.Context, input map[string]json.RawMessage) (answer, error) {
	projectID, given := field[string](input, "projectId")
	connections, configured := field[map[string]struct {
		Access struct {
			State  string  `json:"state"`
			Reason *string `json:"reason"`
		} `json:"access"`
		Write *string `json:"write"`
	}](input, "connections")
	if !given || !configured {
		return refusal(http.StatusBadRequest, "projectId and connections are required"), nil
	}
	for id, behaviour := range connections {
		connection, err := f.record(ctx, "eventConnections", id)
		if err != nil {
			return answer{}, err
		}
		if str(connection, "projectId") != projectID {
			return refusal(http.StatusBadRequest, "connection of another project"), nil
		}
		configured := ticketBehaviour{access: events.TicketAccess{State: behaviour.Access.State, Reason: behaviour.Access.Reason}}
		if behaviour.Write != nil {
			configured.write = domain.Code(*behaviour.Write)
		}
		f.trackers.mu.Lock()
		f.trackers.writes[id] = configured
		f.trackers.mu.Unlock()
	}
	if issue, given := field[struct {
		ConnectionID string `json:"connectionId"`
		Number       int    `json:"number"`
	}](input, "issue"); given {
		connection, err := f.record(ctx, "eventConnections", issue.ConnectionID)
		if err != nil {
			return answer{}, err
		}
		number := fmt.Sprint(issue.Number)
		received, err := f.services.Intake.Receive(ctx, issue.ConnectionID, events.IncomingEvent{IncomingEvent: rt.IncomingEvent{
			ObjectID: number, Revision: "1", OccurredAt: float64(time.Now().UnixMilli()), Kind: rt.EventKind("created"),
			Title: "Ticket " + number, Body: "Repair the order lookup guide.",
			URL: text("https://github.com/" + str(connection, "scope") + "/issues/" + number)}})
		if err != nil {
			return answer{}, err
		}
		// Analysis gives the ticket a progress to show; the control loop may have queued it already.
		if request := object(received); request != nil {
			id := str(request, "id")
			_, _ = f.services.Runs.Enqueue(ctx, f.actor, str(connection, "projectId"), "analysis", &id, runshandler.EnqueueOptions{})
		}
	}
	if err := f.services.Tickets.Reconcile(ctx, projectID, ticketshandler.Unbounded); err != nil {
		return answer{}, err
	}
	return ok(map[string]any{"ok": true}), nil
}

// trackerIssue puts an open GitHub issue on a connection: every poll of the connection reads it from then on, as a
// tracker answers an issue that has not changed since.
func (f *fixture) trackerIssue(ctx context.Context, input map[string]json.RawMessage) (answer, error) {
	connectionID, given := field[string](input, "connectionId")
	number, numbered := field[int](input, "number")
	title, titled := field[string](input, "title")
	body, _ := field[string](input, "body")
	if !given || !numbered || !titled {
		return refusal(http.StatusBadRequest, "connectionId, number and title are required"), nil
	}
	connection, err := f.record(ctx, "eventConnections", connectionID)
	if err != nil {
		return answer{}, err
	}
	id, at := fmt.Sprint(number), float64(time.Now().UnixMilli())
	issue := events.IncomingEvent{IncomingEvent: rt.IncomingEvent{ObjectID: id, Revision: "1", OccurredAt: at,
		Kind: rt.EventKind("created"), Title: title, Body: body,
		URL: text("https://github.com/" + str(connection, "scope") + "/issues/" + id)}}
	f.trackers.mu.Lock()
	f.trackers.issues[connectionID] = []events.IncomingEvent{issue}
	f.trackers.mu.Unlock()
	return ok(map[string]any{"ok": true}), nil
}

// protectionApprovals makes the repository's own protection require required approvals of the project's pull
// request.
func (f *fixture) protectionApprovals(ctx context.Context, input map[string]json.RawMessage) (answer, error) {
	projectID, given := field[string](input, "projectId")
	required, counted := field[float64](input, "required")
	if !given || !counted || required != float64(int(required)) {
		return refusal(http.StatusBadRequest, "projectId and required are required"), nil
	}
	pull, err := f.firstPull(ctx, projectID)
	if err != nil || pull == nil {
		return refusal(http.StatusNotFound, "no pull request"), err
	}
	f.source.update(str(pull, "remote", "remoteId"), func(remote *cstore.RemotePull) { remote.RequiredApprovals = cstore.Of(required) })
	if _, err := f.services.Delivery.Refresh(ctx, f.actor, projectID, str(pull, "id")); err != nil {
		return answer{}, err
	}
	return ok(map[string]any{"ok": true}), nil
}

// unconfirmedEnd makes a run one whose end Milo could not confirm: its cancellation is recorded and its
// termination never was.
func (f *fixture) unconfirmedEnd(ctx context.Context, input map[string]json.RawMessage) (answer, error) {
	runID, given := field[string](input, "runId")
	if !given {
		return refusal(http.StatusBadRequest, "runId is required"), nil
	}
	marked, err := f.change(ctx, "runs", runID, func(run *jsjson.Object) error {
		run.Set("status", "unknown")
		run.Set("stage", "termination_unknown")
		run.Set("reason", "outcome_unknown")
		run.Set("cancelRequested", true)
		run.Set("cancelRequestedAt", time.Now().UnixMilli())
		run.Set("activeSince", nil)
		return nil
	})
	if err != nil {
		return answer{}, err
	}
	revision, _ := num(marked, "revision")
	return ok(map[string]any{"revision": revision}), nil
}

// capability makes the provider answer the project's capability as value from now on: false or null leave it
// unconfirmed, true confirms it again.
func (f *fixture) capability(ctx context.Context, input map[string]json.RawMessage) (answer, error) {
	projectID, given := field[string](input, "projectId")
	capability, named := field[string](input, "capability")
	raw, valued := input["value"]
	if !given || !named || !valued || (capability != "checks" && capability != "review" && capability != "merge") {
		return refusal(http.StatusBadRequest, "projectId, capability and value are required"), nil
	}
	var value *bool
	if err := json.Unmarshal(raw, &value); err != nil {
		return refusal(http.StatusBadRequest, "value is a boolean or null"), nil
	}
	project, err := f.project(ctx, projectID)
	if err != nil {
		return answer{}, err
	}
	answered := cstore.Null[bool]()
	if value != nil {
		answered = cstore.Of(*value)
	}
	f.source.mu.Lock()
	defer f.source.mu.Unlock()
	override := f.source.overrides[project.Connection.Repository]
	slot := map[string]**cstore.Nullable[bool]{"checks": &override.Checks, "review": &override.Review, "merge": &override.Merge}[capability]
	if value != nil && *value {
		*slot = nil
	} else {
		*slot = &answered
	}
	f.source.overrides[project.Connection.Repository] = override
	return ok(map[string]any{"ok": true}), nil
}

// installationAgent records the installation agent's user as its first token request would; the console run is
// local, so it has no token.
func (f *fixture) installationAgent(ctx context.Context, _ map[string]json.RawMessage) (answer, error) {
	const id = "installation-agent"
	now := time.Now().UnixMilli()
	if err := f.store.Atomic(ctx, func(ctx context.Context) error {
		if existing, err := f.store.Get(ctx, "users", id); err != nil || existing != nil {
			return err
		}
		_, err := f.store.Put(ctx, "users", jsjson.MustStringify(jsjson.Obj("id", id, "projectId", "installation", "revision", 0,
			"createdAt", now, "updatedAt", now, "name", "설치 에이전트", "operator", true, "enabled", true, "agent", true)), 0)
		return err
	}); err != nil {
		return answer{}, err
	}
	return ok(map[string]any{"id": id}), nil
}
