package requestshandler

import (
	"context"
	"regexp"
	"slices"
	"strings"

	"github.com/haandol/milo/server/internal/api/platform"
	cstore "github.com/haandol/milo/server/internal/contract/store"
	"github.com/haandol/milo/server/internal/domain"
	"github.com/haandol/milo/server/internal/domain/budget"
	"github.com/haandol/milo/server/internal/domain/requestanswers"
	"github.com/haandol/milo/server/internal/js"
	"github.com/haandol/milo/server/internal/jsjson"
)

// The most subtasks a split has and the most discoveries one analysis records.
const (
	SubtasksMax    = 8
	DiscoveriesMax = 3
)

// Pull is a pull request record.
type Pull = cstore.PullsClass

// ValidSplit is a usable split, in dependency order: 2 to SubtasksMax subtasks with unique keys whose
// dependencies name other subtasks, each once, and form no cycle. Anything else is nil, and the request is
// handled whole.
func ValidSplit(subtasks []cstore.AnalysisSubtask) []cstore.AnalysisSubtask {
	if len(subtasks) < 2 || len(subtasks) > SubtasksMax {
		return nil
	}
	byKey := map[string]cstore.AnalysisSubtask{}
	for _, subtask := range subtasks {
		if _, ok := byKey[subtask.Key]; !ok {
			byKey[subtask.Key] = subtask
		}
	}
	if len(byKey) != len(subtasks) {
		return nil
	}
	for _, subtask := range subtasks {
		if !uniqueStrings(subtask.DependsOn) || slices.ContainsFunc(subtask.DependsOn, func(key string) bool {
			_, ok := byKey[key]
			return key == subtask.Key || !ok
		}) {
			return nil
		}
	}
	ordered := []cstore.AnalysisSubtask{}
	state := map[string]string{}
	var visit func(subtask cstore.AnalysisSubtask) bool
	visit = func(subtask cstore.AnalysisSubtask) bool {
		switch state[subtask.Key] {
		case "done":
			return true
		case "visiting":
			return false
		}
		state[subtask.Key] = "visiting"
		for _, key := range subtask.DependsOn {
			if !visit(byKey[key]) {
				return false
			}
		}
		state[subtask.Key] = "done"
		ordered = append(ordered, subtask)
		return true
	}
	for _, subtask := range subtasks {
		if !visit(subtask) {
			return nil
		}
	}
	return ordered
}

// endedState reports whether a request has ended whatever became of its change: no_change, cancelled or done.
func endedState(state cstore.WorkRequestState) bool {
	return state == cstore.WorkRequestStateNoChange || state == cstore.WorkRequestStateCancelled || state == cstore.WorkRequestStateDone
}

// RequestFinished reports whether a request has ended for its split parent: its change merged or it ended
// without one, cancellation included. The parent ends when every subtask ended this way.
func RequestFinished(request *cstore.WorkRequest, runs []*cstore.RunsClass, pulls []*Pull) bool {
	return endedState(request.State) || changeMerged(request, runs, pulls)
}

// mergedRequests are the requests a pull request delivered by one of their own runs merged.
func mergedRequests(runs []*cstore.RunsClass, pulls []*Pull) map[string]bool {
	requestOf := map[string]*string{}
	for _, run := range runs {
		requestOf[run.ID] = run.RequestID
	}
	merged := map[string]bool{}
	for _, pull := range pulls {
		if pull.Remote.State == cstore.RemotePullStateMerged {
			if id := text(requestOf[pull.RunID]); id != "" {
				merged[id] = true
			}
		}
	}
	return merged
}

// changeMerged reports whether a pull request delivered by one of the request's own runs merged.
func changeMerged(request *cstore.WorkRequest, runs []*cstore.RunsClass, pulls []*Pull) bool {
	own := map[string]bool{}
	for _, run := range runs {
		if text(run.RequestID) == request.ID && run.RequestID != nil {
			own[run.ID] = true
		}
	}
	return slices.ContainsFunc(pulls, func(pull *Pull) bool { return own[pull.RunID] && pull.Remote.State == cstore.RemotePullStateMerged })
}

// DependencyFinished reports whether a subtask is one its dependents may build on: its change merged or it
// ended without a change. A cancelled subtask is neither, so a subtask that depends on it keeps waiting.
func DependencyFinished(request *cstore.WorkRequest, runs []*cstore.RunsClass, pulls []*Pull) bool {
	return request.State == cstore.WorkRequestStateNoChange || changeMerged(request, runs, pulls)
}

// LatestRevision is the latest input revision of the request: an answer or a fresh start replaces a subtask by
// a newer revision of the same logical subtask, which carries its work from then on.
func LatestRevision(request *cstore.WorkRequest, requests []*cstore.WorkRequest) *cstore.WorkRequest {
	current := request
	for range requests {
		index := slices.IndexFunc(requests, func(item *cstore.WorkRequest) bool {
			return item.PredecessorID != nil && *item.PredecessorID == current.ID
		})
		if index < 0 {
			break
		}
		current = requests[index]
	}
	return current
}

// UnfinishedDependencies are the sibling subtasks the request still waits for before its code work may
// start, each as its latest revision: a dependency that was answered or started afresh finishes when that
// revision merged or ended without a change.
func UnfinishedDependencies(request *cstore.WorkRequest, requests []*cstore.WorkRequest, runs []*cstore.RunsClass, pulls []*Pull) []*cstore.WorkRequest {
	out := []*cstore.WorkRequest{}
	for _, id := range request.DependsOn {
		index := slices.IndexFunc(requests, func(item *cstore.WorkRequest) bool { return item.ID == id })
		if index < 0 {
			continue
		}
		if latest := LatestRevision(requests[index], requests); !DependencyFinished(latest, runs, pulls) {
			out = append(out, latest)
		}
	}
	return out
}

// continuedRevisions are the input revisions whose work the request continues: itself and, through its
// predecessors, the earlier revisions of the same logical request that an answer or a fresh start replaced.
// The walk stops before an earlier revision that ended (merged, ended without a change, or cancelled): a fresh
// revision after it is new work, not the continuation of the ended one.
func continuedRevisions(request *cstore.WorkRequest, requests []*cstore.WorkRequest, runs []*cstore.RunsClass, pulls []*Pull) map[string]bool {
	lineage := map[string]bool{request.ID: true}
	for item := request; text(item.PredecessorID) != "" && !lineage[*item.PredecessorID]; {
		id := *item.PredecessorID
		index := slices.IndexFunc(requests, func(other *cstore.WorkRequest) bool { return other.ID == id })
		if index < 0 {
			break
		}
		previous := requests[index]
		if previous.LogicalKey != request.LogicalKey || RequestFinished(previous, runs, pulls) {
			break
		}
		lineage[previous.ID] = true
		item = previous
	}
	return lineage
}

// CodeWorkStarted reports whether the code work of the logical request started, judged across the revisions
// it continues: a change run of the request, or of an earlier revision that an answer or a fresh start
// replaced, was claimed for execution, which pins the run's execution settings. Code work only queued, or
// refused or cancelled before its claim, has not started. An answer therefore never turns started work into
// unstarted work that a parent's cancellation or revision would silently stop.
func CodeWorkStarted(request *cstore.WorkRequest, requests []*cstore.WorkRequest, runs []*cstore.RunsClass, pulls []*Pull) bool {
	lineage := continuedRevisions(request, requests, runs, pulls)
	return slices.ContainsFunc(runs, func(run *cstore.RunsClass) bool {
		return text(run.RequestID) != "" && lineage[*run.RequestID] && run.Kind == cstore.RunKindChange &&
			(run.Execution != nil || len(run.Attempts) > 0 || run.Rounds > 0)
	})
}

// continuedAnalysis is the latest analysis among the revisions the request continues, as stored; nil when none
// of them was analysed.
func continuedAnalysis(request Request, requests []Request) *jsjson.Object {
	seen := map[string]bool{}
	for item := &request; item != nil && !seen[item.Value.ID]; {
		if analysis, ok := item.Object.Object("analysis"); ok {
			return analysis
		}
		seen[item.Value.ID] = true
		predecessor := item.Value.PredecessorID
		item = nil
		for i := range requests {
			other := requests[i]
			if predecessor != nil && other.Value.ID == *predecessor && other.Value.LogicalKey == request.Value.LogicalKey {
				item = &requests[i]
				break
			}
		}
	}
	return nil
}

// DecompositionRefusal is why the decomposition rules refuse work of the kind (a run kind) on the request now,
// "" when they allow it. Every entry that starts request work applies them: admission, resumption, and the
// checks before a run's claim and each of its rounds (inProgress marks the checks made around a model call
// already running).
//
//   - A split request, and one whose subtasks all ended, does no analysis, decision drafting or code work of
//     its own (not_ready): its subtasks carry the work.
//   - A subtask whose code work has not started, judged across the revisions it continues, starts nothing once
//     its parent is cancelled (cancelled).
//   - A subtask whose parent revision was replaced starts no further work (conflict); only the model call
//     already in progress keeps its input.
//   - A subtask's code work starts, and each of its rounds continues, only while every subtask it depends on
//     merged or ended without a change (not_ready).
func DecompositionRefusal(ctx context.Context, s platform.StateStore, request *cstore.WorkRequest, kind string, inProgress bool) (domain.Code, error) {
	if (kind == "analysis" || kind == "decision" || kind == "change") &&
		(request.State == cstore.Split || request.State == cstore.WorkRequestStateDone) {
		return domain.NotReady, nil
	}
	if !isSubtask(request) || parentID(request) == "" || kind == "review" {
		return "", nil
	}
	parent, err := getRecord[cstore.WorkRequest](ctx, s, "requests", parentID(request))
	if err != nil {
		return "", err
	}
	requests, runs, pulls, err := projectWork(ctx, s, request.ProjectID)
	if err != nil {
		return "", err
	}
	if parent != nil && parent.Value.State == cstore.WorkRequestStateCancelled &&
		!CodeWorkStarted(request, values(requests), values(runs), values(pulls)) {
		return domain.Cancelled, nil
	}
	if inProgress {
		return "", nil
	}
	replaced, err := ParentRevisionReplaced(ctx, s, request)
	if err != nil {
		return "", err
	}
	if replaced {
		return domain.Conflict, nil
	}
	if kind == "change" && len(request.DependsOn) > 0 &&
		len(UnfinishedDependencies(request, values(requests), values(runs), values(pulls))) > 0 {
		return domain.NotReady, nil
	}
	return "", nil
}

// projectWork are the project's requests, runs and pull requests.
func projectWork(ctx context.Context, s platform.StateStore, projectID string) ([]Request, []Run, []Stored[Pull], error) {
	requests, err := listRecords[cstore.WorkRequest](ctx, s, "requests", inProject(projectID))
	if err != nil {
		return nil, nil, nil, err
	}
	runs, err := listRecords[cstore.RunsClass](ctx, s, "runs", inProject(projectID))
	if err != nil {
		return nil, nil, nil, err
	}
	pulls, err := listRecords[Pull](ctx, s, "pulls", inProject(projectID))
	if err != nil {
		return nil, nil, nil, err
	}
	return requests, runs, pulls, nil
}

// CancellationRequested is a run's record with a cancellation request recorded at now that is not the
// request's hold (see budget.CancellationRequested), updated now.
func CancellationRequested(run Run, now int64) *jsjson.Object {
	return budget.CancellationRequested(run.Object.Clone(), run.Value, float64(now), false).Set("updatedAt", now)
}

// stopOpenRuns records stop intent on the request's unfinished runs, so queued work is never claimed. In the
// caller's transaction.
func stopOpenRuns(ctx context.Context, c *platform.Context, request *cstore.WorkRequest) error {
	runs, err := listRecords[cstore.RunsClass](ctx, c.Store, "runs", inProject(request.ProjectID))
	if err != nil {
		return err
	}
	for _, run := range runs {
		if text(run.Value.RequestID) == request.ID && run.Value.RequestID != nil && !domain.RunEnded(run.Value.Status) {
			if _, err := putRecord[cstore.RunsClass](ctx, c.Store, "runs", CancellationRequested(run, c.Now()), run.Value.Revision); err != nil {
				return err
			}
		}
	}
	return nil
}

// SplitFrom are the subtasks split from any revision in parents, every revision of each, as recorded in
// requests.
func SplitFrom(parents []*cstore.WorkRequest, requests []Request) []Request {
	ids := map[string]bool{}
	for _, parent := range parents {
		ids[parent.ID] = true
	}
	out := []Request{}
	for _, request := range requests {
		if isSubtask(request.Value) && parentID(request.Value) != "" && ids[parentID(request.Value)] {
			out = append(out, request)
		}
	}
	return out
}

// EndSplitFrom ends the subtasks split from parents together with the ticket those came from, as its end ends
// them: each subtask that has not ended (merged, ended without a change or cancelled) is cancelled, started or
// not, and its unfinished runs receive stop intent. A subtask that ended keeps the runs about its ended work.
// It answers the ended subtasks, as they were before, and the runs that were executing or parked for a session,
// which the caller interrupts. In the caller's transaction.
func EndSplitFrom(ctx context.Context, c *platform.Context, projectID string, parents []*cstore.WorkRequest) (ended []Request, stopped []string, err error) {
	requests, runs, pulls, err := projectWork(ctx, c.Store, projectID)
	if err != nil {
		return nil, nil, err
	}
	ended = []Request{}
	ids := map[string]bool{}
	for _, subtask := range SplitFrom(parents, requests) {
		if !RequestFinished(subtask.Value, values(runs), values(pulls)) {
			ended = append(ended, subtask)
			ids[subtask.Value.ID] = true
		}
	}
	for _, subtask := range ended {
		if _, err := putRecord[cstore.WorkRequest](ctx, c.Store, "requests",
			subtask.Object.Clone().Set("state", string(cstore.WorkRequestStateCancelled)).Set("updatedAt", c.Now()),
			subtask.Value.Revision); err != nil {
			return nil, nil, err
		}
	}
	stopped = []string{}
	for _, run := range runs {
		if text(run.Value.RequestID) != "" && ids[*run.Value.RequestID] && !domain.RunEnded(run.Value.Status) {
			if _, err := putRecord[cstore.RunsClass](ctx, c.Store, "runs", CancellationRequested(run, c.Now()), run.Value.Revision); err != nil {
				return nil, nil, err
			}
			if run.Value.Status == cstore.RunStatusRunning || run.Value.Stage == "worker_waiting" {
				stopped = append(stopped, run.Value.ID)
			}
		}
	}
	return ended, stopped, nil
}

// stopUnstarted stops a subtask whose code work has not started: it is cancelled and its unfinished runs
// receive stop intent. Nothing changes once it ended or its code work started meanwhile. In the caller's
// transaction.
func stopUnstarted(ctx context.Context, c *platform.Context, id string) error {
	current, err := requireRecord[cstore.WorkRequest](ctx, c.Store, "requests", id)
	if err != nil {
		return err
	}
	requests, runs, pulls, err := projectWork(ctx, c.Store, current.Value.ProjectID)
	if err != nil {
		return err
	}
	if endedState(current.Value.State) || CodeWorkStarted(current.Value, values(requests), values(runs), values(pulls)) {
		return nil
	}
	if _, err := putRecord[cstore.WorkRequest](ctx, c.Store, "requests",
		current.Object.Clone().Set("state", string(cstore.WorkRequestStateCancelled)).Set("updatedAt", c.Now()),
		current.Value.Revision); err != nil {
		return err
	}
	return stopOpenRuns(ctx, c, current.Value)
}

// confirmParentRevision sends a started subtask whose parent revision changed its split to its owner's
// confirmation before any further work: its analysis gains the parent-revision question. A revision not
// analysed yet, such as an answer recorded before the parent changed, shows that single question on the latest
// analysis of the revisions it continues, and its queued analysis, which would read the replaced premise,
// receives stop intent; started work is never left waiting where neither its owner nor Milo can move it. In
// the caller's transaction.
func confirmParentRevision(ctx context.Context, c *platform.Context, id, actorID string, requests []Request) error {
	current, err := requireRecord[cstore.WorkRequest](ctx, c.Store, "requests", id)
	if err != nil {
		return err
	}
	if current.Value.Analysis != nil {
		switch current.Value.State {
		case cstore.Ready, cstore.NeedsDecision, cstore.NeedsClarification:
			return ConfirmChangedPremises(ctx, c, current.Object, actorID, []string{ParentRevised})
		}
		return nil
	}
	analysis := continuedAnalysis(current, requests)
	if analysis == nil {
		return nil
	}
	if err := stopOpenRuns(ctx, c, current.Value); err != nil {
		return err
	}
	return ConfirmChangedPremises(ctx, c, current.Object.Clone().Set("analysis", analysis.Clone().Set("uncertainties", []any{})),
		actorID, []string{ParentRevised})
}

const parentHeader = "\n\n상위 요청:\n"

var subtaskPrefix = regexp.MustCompile(`^Milo 하위 작업 [0-9]+/[0-9]+: `)

// subtaskText is the fixed request text of subtask index of count: its goal, then the parent request it came
// from.
func subtaskText(index, count int, goal, parentText string) string {
	return "Milo 하위 작업 " + jsjson.FormatNumber(float64(index+1)) + "/" + jsjson.FormatNumber(float64(count)) + ": " +
		goal + parentHeader + parentText
}

// SameTitle is a request title as discovered work is compared: trimmed, with runs of white space as one space,
// case-folded as JavaScript's toLowerCase does.
func SameTitle(title string) string {
	var b strings.Builder
	space := false
	for _, r := range jsjson.Trim(title) {
		if jsjson.IsSpace(r) {
			space = true
			continue
		}
		if space {
			b.WriteByte(' ')
			space = false
		}
		b.WriteRune(r)
	}
	return js.ToLowerCase(b.String())
}

// statesGoal reports whether a subtask's fixed request text states the goal, whatever its position in the
// split and its parent's text.
func statesGoal(text, goal string) bool {
	prefix := subtaskPrefix.FindString(text)
	return prefix != "" && strings.HasPrefix(text[len(prefix):], goal+parentHeader)
}

// requestSourceBody is a request's original source text, without the answers Milo appended.
func requestSourceBody(request *cstore.WorkRequest) string {
	if request.SourceBody != nil {
		return *request.SourceBody
	}
	return request.Body
}

// Decompose creates child requests for a valid split and discovered requests for found work, inside the
// analysis acceptance transaction, and reports whether the parent was split. Only a top-level request Milo did
// not create does this (depth 1). Creation only queues analysis: every child still passes the same decision,
// tier, approval and allowance boundaries. analysis is the accepted analysis of parent.
//
// A logical subtask is every input revision sharing one logical key (its parent's logical key and its key in
// the split); answers and fresh starts add revisions, each naming the one it replaces as predecessor. These
// rules, and the ones fed by them, keep four invariants for it:
//
//  1. At most one current request per logical key. A revision is current until a newer one names it as its
//     predecessor; a split reuses the current revision of each key it names, whether it is still in an earlier
//     split of this parent or was continued as its owner's own work, and never creates a second one.
//  2. Whether code work started is judged across the revisions a subtask continues (CodeWorkStarted), so an
//     answer or a fresh start never turns started work into unstarted work that is silently stopped.
//  3. A fresh revision carries the answers recorded on the revision it replaces, appended to its new text.
//  4. A pull request merges automatically only for a ready request whose current analysis admitted the code
//     work that produced it (DeliveredUnderCurrentAnalysis, checked on the merge path), so a re-analysis, a
//     split or a confirmation never lets an earlier analysis's change through.
//
// Together with them, a subtask's premise includes its parent's current revision and the goal that revision's
// split gives it. The analysis of a newer parent revision therefore settles the current revision of every
// subtask its logical parent has had:
//
//   - Kept by the new split: one that merged or ended without a change moves to the new revision as finished
//     while its goal stays the same, and starts afresh on a changed goal; one whose text stays the same moves;
//     one whose code work started and that holds an analysis moves, keeping its work, but waits for its owner
//     to confirm the changed premise; any other, unstarted, cancelled or not analysed yet, starts afresh: a new
//     revision with the revised text and the carried answers, waiting for analysis, while the replaced revision
//     stays as history.
//   - No longer in the new split: one that ended stays as it ended, one whose code work started waits for its
//     owner's confirmation, and any other stops. A revision continued as its owner's own work stays so.
//
// Discovered work is one request per title, whatever its case and spacing (SameTitle): its parent never
// creates it twice, and work the project already has open, from whichever request, is not created again; such
// a skip is recorded with the open request it repeats.
func Decompose(ctx context.Context, c *platform.Context, parent Request, analysis *cstore.Analysis) (bool, error) {
	// A subtask or discovered request, even one continued as its owner's own work, never splits or discovers.
	if parentID(parent.Value) != "" || truthyString(parent.Value.Origin) {
		return false, nil
	}
	p := parent.Value
	requests, runs, pulls, err := projectWork(ctx, c.Store, p.ProjectID)
	if err != nil {
		return false, err
	}
	all, runValues, pullValues := values(requests), values(runs), values(pulls)
	existing := map[string]bool{}
	for _, item := range all {
		existing[item.LogicalKey] = true
	}
	replaced := ReplacedRevisions(all)
	revisions := map[string]bool{}
	for _, item := range all {
		if item.LogicalKey == p.LogicalKey {
			revisions[item.ID] = true
		}
	}
	// The current revision of every logical subtask, by its logical key (invariant 1), in the order the keys
	// were first seen.
	current := map[string]Request{}
	var keys []string
	for _, item := range requests {
		if isSubtask(item.Value) && !replaced[item.Value.ID] {
			if _, ok := current[item.Value.LogicalKey]; !ok {
				keys = append(keys, item.Value.LogicalKey)
			}
			current[item.Value.LogicalKey] = item
		}
	}
	settled := map[string]bool{}
	base := func(object *jsjson.Object) *jsjson.Object { return childBase(object, p) }
	redact, err := c.Store.Redactor(ctx, p.ProjectID)
	if err != nil {
		return false, err
	}
	revision := jsjson.FormatNumber(p.Revision)
	parentText := p.Title + "\n" + p.Body
	var split []cstore.AnalysisSubtask
	if analysis.Kind != cstore.RequestKindNoChange && analysis.Kind != cstore.Clarification {
		split = ValidSplit(analysis.Subtasks)
	}
	ids := map[string]string{}
	for index, subtask := range split {
		logicalKey := platform.Hash(p.LogicalKey + ":subtask:" + subtask.Key)
		title := redact(subtask.Title)
		goal := redact(subtask.Goal)
		text := subtaskText(index, len(split), goal, parentText)
		dependsOn := make([]any, len(subtask.DependsOn))
		for i, key := range subtask.DependsOn {
			dependsOn[i] = ids[key]
		}
		prior, hasPrior := current[logicalKey]
		settled[logicalKey] = true
		carried := "fresh"
		if hasPrior {
			switch {
			case DependencyFinished(prior.Value, runValues, pullValues):
				if statesGoal(requestSourceBody(prior.Value), goal) {
					carried = "keep"
				}
			case prior.Value.State == cstore.WorkRequestStateCancelled:
			case prior.Value.Title == title && requestSourceBody(prior.Value) == text:
				carried = "keep"
			case prior.Value.Analysis != nil && CodeWorkStarted(prior.Value, all, runValues, pullValues):
				carried = "confirm"
			}
		}
		if hasPrior && carried != "fresh" {
			ids[subtask.Key] = prior.Value.ID
			if _, err := putRecord[cstore.WorkRequest](ctx, c.Store, "requests",
				prior.Object.Clone().Set("parentId", p.ID).Set("dependsOn", dependsOn).Set("updatedAt", c.Now()),
				prior.Value.Revision); err != nil {
				return false, err
			}
			if carried == "confirm" {
				if err := confirmParentRevision(ctx, c, prior.Value.ID, p.InitiatorID, requests); err != nil {
					return false, err
				}
			}
			continue
		}
		// A fresh start never reuses an ended or analysed record: the control loop analyses a new revision.
		identity := jsjson.Obj("subtask", p.ID, "key", subtask.Key)
		if hasPrior {
			identity.Set("predecessor", prior.Value.ID)
		}
		id := platform.Hash(identity)[:36]
		ids[subtask.Key] = id
		// Work of the replaced revision stops; a finished one keeps the runs about its ended work, such as a review.
		if hasPrior && !DependencyFinished(prior.Value, runValues, pullValues) {
			if err := stopOpenRuns(ctx, c, prior.Value); err != nil {
				return false, err
			}
		}
		// Answers recorded on the replaced revision stay part of the subtask's request (invariant 3).
		answers := []any{}
		if hasPrior {
			if list, ok := orNull(member(prior.Object, "answers")).([]any); ok {
				answers = list
			}
		}
		entity, err := c.Entity(p.ProjectID, id)
		if err != nil {
			return false, err
		}
		var predecessor any
		if hasPrior {
			predecessor = prior.Value.ID
		}
		body, err := requestanswers.BodyWithAnswers(text, answers)
		if err != nil {
			return false, err
		}
		object := base(entity.Object()).Set("predecessorId", predecessor).Set("title", title).Set("body", body)
		if len(answers) > 0 {
			object.Set("sourceBody", text).Set("answers", answers)
		}
		object.Set("logicalKey", logicalKey).
			Set("source", jsjson.Obj("provider", string(cstore.Direct), "objectId", p.ID+":"+subtask.Key, "revision", revision, "url", nil)).
			Set("origin", string(cstore.Subtask)).Set("dependsOn", dependsOn)
		if _, err := putRecord[cstore.WorkRequest](ctx, c.Store, "requests", object, 0); err != nil {
			return false, err
		}
		if err := c.Store.Audit(ctx, p.ProjectID, p.InitiatorID, "request.split", id, c.Now()); err != nil {
			return false, err
		}
	}
	// Subtasks still in an earlier split of this parent that this revision no longer has.
	for _, key := range keys {
		dropped := current[key]
		if settled[key] || parentID(dropped.Value) == "" || !revisions[parentID(dropped.Value)] ||
			RequestFinished(dropped.Value, runValues, pullValues) {
			continue
		}
		if CodeWorkStarted(dropped.Value, all, runValues, pullValues) {
			err = confirmParentRevision(ctx, c, dropped.Value.ID, p.InitiatorID, requests)
		} else {
			err = stopUnstarted(ctx, c, dropped.Value.ID)
		}
		if err != nil {
			return false, err
		}
	}
	var discoveries []cstore.AnalysisDiscovery
	if analysis.Kind != cstore.Clarification {
		discoveries = analysis.Discoveries
		if len(discoveries) > DiscoveriesMax {
			discoveries = discoveries[:DiscoveriesMax]
		}
	}
	if err := discover(ctx, c, p, discoveries, existing, runValues, pullValues, analysisDiscovery); err != nil {
		return false, err
	}
	return split != nil, nil
}

// SettleSplits ends split parents whose every child, by its latest revision, merged, ended without a change or
// was cancelled, recording it as the parent's requester's request.completed, and stops the children of a
// cancelled parent whose code work has not started (no change run of the revisions they continue was claimed),
// together with their queued work, each in its own transaction after the admission check. Children whose code
// work started, in this revision or one an answer replaced, keep their own lifecycle; their cancellation is the
// owner's action, unless the parent's ticket ended, which ends them with it (EndSplitFrom). A replaced parent
// revision does not end here: its newer revision settles its children.
func SettleSplits(ctx context.Context, c *platform.Context) error {
	projects, err := listRecords[cstore.Project](ctx, c.Store, "projects", nil)
	if err != nil {
		return err
	}
	for _, project := range projects {
		projectID := project.Value.ID
		records, err := listRecords[cstore.WorkRequest](ctx, c.Store, "requests", inProject(projectID))
		if err != nil {
			return err
		}
		requests := values(records)
		var children []*cstore.WorkRequest
		for _, request := range requests {
			if parentID(request) != "" && isSubtask(request) {
				children = append(children, request)
			}
		}
		if len(children) == 0 {
			continue
		}
		runs, err := listRecords[cstore.RunsClass](ctx, c.Store, "runs", inProject(projectID))
		if err != nil {
			return err
		}
		pulls, err := listRecords[Pull](ctx, c.Store, "pulls", inProject(projectID))
		if err != nil {
			return err
		}
		runValues, pullValues := values(runs), values(pulls)
		// An edit recorded while Milo's ticket review label gates the ticket replaces no revision.
		replaced := ReplacedRevisions(requests)
		for _, parent := range requests {
			if parent.State != cstore.Split && parent.State != cstore.WorkRequestStateCancelled {
				continue
			}
			// Each subtask counts by its latest revision; an answered or restarted revision replaces the earlier one.
			var own []*cstore.WorkRequest
			for _, child := range children {
				if parentID(child) == parent.ID && !replaced[child.ID] {
					own = append(own, child)
				}
			}
			if len(own) == 0 {
				continue
			}
			if parent.State == cstore.Split && !replaced[parent.ID] && !slices.ContainsFunc(own, func(child *cstore.WorkRequest) bool {
				return !RequestFinished(child, runValues, pullValues)
			}) {
				if err := c.Store.Atomic(ctx, func(ctx context.Context) error {
					if err := c.CheckControl(ctx); err != nil {
						return err
					}
					current, err := requireRecord[cstore.WorkRequest](ctx, c.Store, "requests", parent.ID)
					if err != nil || current.Value.State != cstore.Split {
						return err
					}
					if _, err := putRecord[cstore.WorkRequest](ctx, c.Store, "requests",
						current.Object.Clone().Set("state", string(cstore.WorkRequestStateDone)).Set("updatedAt", c.Now()),
						current.Value.Revision); err != nil {
						return err
					}
					return c.Store.Audit(ctx, projectID, current.Value.InitiatorID, "request.completed", current.Value.ID, c.Now())
				}); err != nil {
					return err
				}
			}
			if parent.State == cstore.WorkRequestStateCancelled {
				for _, child := range own {
					if CodeWorkStarted(child, requests, runValues, pullValues) || RequestFinished(child, runValues, pullValues) {
						continue
					}
					if err := c.Store.Atomic(ctx, func(ctx context.Context) error {
						if err := c.CheckControl(ctx); err != nil {
							return err
						}
						return stopUnstarted(ctx, c, child.ID)
					}); err != nil {
						return err
					}
				}
			}
		}
	}
	return nil
}
