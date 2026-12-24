// Package observabilityhandler is the observability feature's services: the read-only project dashboard (its
// workflow canvas, execution snapshot and CloudWatch header values) and the factory telemetry, the metrics,
// spans, agent traces and alarm metrics Milo exports about its own work from canonical state transitions.
package observabilityhandler

import (
	"cmp"
	"context"
	"encoding/json"
	"math"
	"regexp"
	"slices"
	"strconv"
	"strings"
	"sync"

	factoryloopdomain "github.com/haandol/milo/server/internal/api/features/factory-loop/domain"
	factoryloophandler "github.com/haandol/milo/server/internal/api/features/factory-loop/handler"
	requestshandler "github.com/haandol/milo/server/internal/api/features/requests/handler"
	runsdomain "github.com/haandol/milo/server/internal/api/features/runs/domain"
	ticketshandler "github.com/haandol/milo/server/internal/api/features/tickets/handler"
	"github.com/haandol/milo/server/internal/api/platform"
	"github.com/haandol/milo/server/internal/api/platform/telemetry"
	cstore "github.com/haandol/milo/server/internal/contract/store"
	"github.com/haandol/milo/server/internal/domain"
	"github.com/haandol/milo/server/internal/domain/approval"
	"github.com/haandol/milo/server/internal/domain/budget"
	"github.com/haandol/milo/server/internal/domain/pulldisplay"
	metrics "github.com/haandol/milo/server/internal/domain/telemetry"
	"github.com/haandol/milo/server/internal/js"
	"github.com/haandol/milo/server/internal/jsjson"
	"github.com/haandol/milo/server/internal/store"
)

// Stage is a node of the dashboard's workflow canvas.
type Stage struct {
	ID    string
	Label string
}

// Stages are the canvas stages in workflow order; repairs and feedback are drawn as edges back to earlier
// stages.
var Stages = []Stage{
	{"intake", "접수"},
	{"analysis", "요청 분석"},
	{"decision", "결정 확인"},
	{"plan", "계획"},
	{"change", "코드 수정"},
	{"checks", "개발 검사"},
	{"evaluation", "독립 평가"},
	{"delivery", "PR 전달"},
	{"tier", "리뷰 등급"},
	{"approval", "사람 승인"},
	{"fastlane", "바로 병합"},
	{"merged", "병합"},
}

// Edge is a hand-off between canvas stages: the workflow's flow, a repair back to an earlier stage, or the
// feedback a merge gives the next analysis.
type Edge struct {
	From, To string
	Kind     string
}

// Edges are the canvas hand-offs, flows first.
var Edges = []Edge{
	{"intake", "analysis", "flow"},
	{"analysis", "decision", "flow"},
	{"decision", "plan", "flow"},
	{"plan", "change", "flow"},
	{"change", "checks", "flow"},
	{"checks", "evaluation", "flow"},
	{"evaluation", "delivery", "flow"},
	{"delivery", "tier", "flow"},
	{"tier", "approval", "flow"},
	{"tier", "fastlane", "flow"},
	{"approval", "merged", "flow"},
	{"fastlane", "merged", "flow"},
	{"evaluation", "change", "repair"},
	{"evaluation", "plan", "repair"},
	{"merged", "analysis", "feedback"},
}

// The item states of the canvas. Stopped work ended without a result and waits for someone to resume or
// replace it.
const (
	stateActive       = "active"
	stateQueued       = "queued"
	stateWaitingHuman = "waiting_human"
	stateStopped      = "stopped"
	stateDone         = "done"
)

const day = 24 * 60 * 60 * 1000

// open are the statuses of a request's or a factory work's run that keep it on the canvas: in flight or
// awaiting its user.
var open = append(slices.Clone(domain.InFlightStatuses), cstore.AwaitingUser)

// humanPull are the merge states of a pull request that waits for people's reviews.
var humanPull = []cstore.PullMergeState{cstore.ReviewWaiting, cstore.ReviewerShortage}

// phases are where a runtime-reported step of a change run stands on the canvas.
var phases = map[cstore.RuntimeExecutionPhase]struct{ stage, text string }{
	cstore.RuntimeExecutionPhasePlanning:   {"plan", "계획"},
	cstore.RuntimeExecutionPhaseModifying:  {"change", "코드 수정"},
	cstore.Checking:                        {"checks", "개발 검사"},
	cstore.RuntimeExecutionPhaseEvaluating: {"evaluation", "독립 평가"},
}

// kinds are the titles of the preparation work that belongs to no request.
var kinds = map[string]string{
	"baseline": "기준선 준비",
	"ontology": "온톨로지 준비",
	"analysis": "요청 분석",
}

// Actions are the activity record's text for each audited action; an action without one shows as itself.
var Actions = map[string]string{
	"run.queued":                     "작업을 대기열에 넣었습니다",
	"run.completed":                  "작업을 마쳤습니다",
	"run.round_recorded":             "수정 라운드 결과를 기록했습니다",
	"publication.recorded":           "PR을 전달했습니다",
	"pull.classified":                "리뷰 등급을 정했습니다",
	"pull.tier_raised":               "사람이 리뷰 등급을 올렸습니다",
	"pull.tier_withdrawn":            "리뷰 등급 상향을 철회했습니다",
	"merge.blocked":                  "병합 조건을 확인했습니다",
	"external.admitted":              "원격 쓰기를 접수했습니다",
	"request.created":                "요청을 접수했습니다",
	"decision.reviewed":              "ADR 결정을 확인했습니다",
	"policy.activated":               "등급 기준을 활성화했습니다",
	"review.pattern":                 "패턴 리뷰를 시작했습니다",
	"benchmark.started":              "벤치마크 비교를 시작했습니다",
	"benchmark.replay_queued":        "벤치마크 재실행을 대기열에 넣었습니다",
	"run.cancelled":                  "작업을 취소했습니다",
	"run.resumed":                    "작업을 다시 시작했습니다",
	"run.result_recorded":            "작업 결과를 기록했습니다",
	"request.answered":               "추가 확인에 답했습니다",
	"request.meaning_changed":        "요청의 의미가 바뀌었습니다",
	"request.premise_changed":        "요청의 전제가 바뀌었습니다",
	"decision.revised":               "ADR 결정을 고쳤습니다",
	"decisions.reviewed":             "ADR 결정들을 확인했습니다",
	"event.received":                 "외부 이벤트를 받았습니다",
	"feedback.created":               "피드백을 기록했습니다",
	"baseline.adopted":               "기준 문서를 채택했습니다",
	"evolution.proposed":             "개정을 제안했습니다",
	"evolution.confirmed":            "개정을 확인했습니다",
	"evolution.rejected":             "개정을 거절했습니다",
	"evolution.adopted":              "개정을 채택했습니다",
	"evaluation_case.archived":       "평가 사례를 보관했습니다",
	"project.review_mode":            "리뷰 처리 방식을 바꿨습니다",
	"project.created":                "프로젝트를 연결했습니다",
	"project.changed":                "프로젝트 설정을 바꿨습니다",
	"project.reconnected":            "프로젝트를 다시 연결했습니다",
	"profile.created":                "실행 프로필을 만들었습니다",
	"profile.activated":              "실행 프로필을 활성화했습니다",
	"membership.changed":             "구성원 역할을 바꿨습니다",
	"reviewer.registered":            "리뷰어를 등록했습니다",
	"reviewer.removed":               "리뷰어를 해제했습니다",
	"baseline.publication_recorded":  "기준 문서 PR을 기록했습니다",
	"baseline.renewed":               "기준 문서를 갱신했습니다",
	"baseline.renewed_branch":        "브랜치의 다른 커밋을 포함해 기준 문서를 갱신했습니다",
	"control_job.queued":             "제어 작업을 대기열에 넣었습니다",
	"event_connection.created":       "이벤트 연결을 만들었습니다",
	"event_connection.write_back":    "티켓 상태 반영 설정을 바꿨습니다",
	"request.split":                  "요청을 하위 작업으로 나눴습니다",
	"request.discovered":             "범위 밖 작업을 발견해 요청으로 만들었습니다",
	"request.discovery_duplicate":    "발견한 작업이 이미 열린 요청과 같아 새 요청을 만들지 않았습니다",
	"request.completed":              "하위 작업이 모두 끝나 요청을 마쳤습니다",
	"pull.integrated":                "대상 브랜치를 PR에 통합했습니다",
	"pull.ci_rerun":                  "실패한 필수 CI를 다시 실행했습니다",
	"events.polled":                  "외부 이벤트를 확인했습니다",
	"example.marked":                 "등급 예시를 표시했습니다",
	"example.counterexample":         "판정 등급의 반례 후보를 기록했습니다",
	"policy.drafted":                 "등급 기준 초안을 만들었습니다",
	"policy.validated":               "등급 기준을 검증했습니다",
	"policy.paused":                  "등급 기준을 멈췄습니다",
	"policy.under_tier_paused":       "검증에서 과소 등급이 기록되어 등급 기준을 멈췄습니다",
	"policy.archived":                "등급 기준을 보관했습니다",
	"decision.reviewed_in_evolution": "개정 안의 ADR 결정을 확인했습니다",
	"evolution.rework_recorded":      "개정 재작업을 기록했습니다",
	"request.held":                   "원본 티켓이 작업 상태 밖으로 옮겨져 요청을 보류했습니다",
	"request.released":               "원본 티켓이 돌아와 요청의 보류를 풀었습니다",
	"request.source_closed":          "원본 티켓이 종료 상태가 되어 요청을 멈췄습니다",
	"run.retry_scheduled":            "인프라 실패로 작업을 다시 시도하도록 예약했습니다",
}

// UnreadableMetric is the reason a header value is unknown when its query failed; the provider's own error
// text is never shown.
const UnreadableMetric = "CloudWatch 지표를 조회할 수 없습니다."

// projectLabel is what a project identifier must be to be quoted into a PromQL label matcher: identifiers are
// generated, and anything else could not be quoted safely.
var projectLabel = regexp.MustCompile(`^[A-Za-z0-9-]+$`)

// records are a project's runs, requests and pull requests, decoded, with each run's record as stored for the
// values the dashboard passes through as they were written.
type records struct {
	runs     []*cstore.RunsClass
	stored   map[*cstore.RunsClass]*jsjson.Object
	requests []*cstore.WorkRequest
	pulls    []*cstore.PullsClass
}

func decode[T any](kind store.Kind, raw json.RawMessage) (*T, error) {
	var value T
	if err := cstore.Decode(string(kind), raw, &value); err != nil {
		return nil, err
	}
	return &value, nil
}

func listed[T any](ctx context.Context, s platform.StateStore, kind store.Kind, projectID *string) ([]*T, []json.RawMessage, error) {
	raws, err := s.List(ctx, kind, projectID)
	if err != nil {
		return nil, nil, err
	}
	out := make([]*T, len(raws))
	for i, raw := range raws {
		if out[i], err = decode[T](kind, raw); err != nil {
			return nil, nil, err
		}
	}
	return out, raws, nil
}

func (r *records) load(ctx context.Context, s platform.StateStore, projectID *string, pulls bool) error {
	runs, raws, err := listed[cstore.RunsClass](ctx, s, "runs", projectID)
	if err != nil {
		return err
	}
	r.runs, r.stored = runs, map[*cstore.RunsClass]*jsjson.Object{}
	for i, raw := range raws {
		object, err := jsjson.ParseBytes(raw)
		if err != nil {
			return err
		}
		r.stored[runs[i]], _ = object.(*jsjson.Object)
	}
	if r.requests, _, err = listed[cstore.WorkRequest](ctx, s, "requests", projectID); err != nil {
		return err
	}
	if pulls {
		r.pulls, _, err = listed[cstore.PullsClass](ctx, s, "pulls", projectID)
	}
	return err
}

func text(value *string) string {
	if value == nil {
		return ""
	}
	return *value
}

func orNull(value *string) any {
	if value == nil {
		return nil
	}
	return *value
}

func number(value *float64, otherwise float64) float64 {
	if value == nil {
		return otherwise
	}
	return *value
}

// MergedActivity is how a merge Milo observed came about: who merged, and whether the tier's qualified
// approvals were met.
func MergedActivity(pull *cstore.PullsClass) string {
	if activity := pulldisplay.PersonMerge(pull); activity != "" {
		return activity
	}
	return "병합 완료"
}

// waitsForPerson reports whether an open pull request waits for a person: for reviews, or because Milo left
// the current head's failing required CI or its integration to people. One that waits for Milo to read its own
// commit back does not.
func waitsForPerson(pull *cstore.PullsClass) bool {
	if slices.Contains(humanPull, pull.MergeState) {
		return true
	}
	for _, record := range []*cstore.PullCiRepair{pulldisplay.HeadRecord(pull, pulldisplay.CIRepair), pulldisplay.HeadRecord(pull, pulldisplay.Landing)} {
		if record != nil && !pulldisplay.ReadingBack(record) {
			return true
		}
	}
	return false
}

// Counts are the factory counts the exported gauges carry.
type Counts struct {
	// InFlight: runs queued, running or awaiting an external result.
	InFlight float64
	// AwaitingHuman: runs awaiting their user, requests awaiting a decision or clarification, and open pull
	// requests that wait for a person.
	AwaitingHuman float64
}

func (c Counts) object() *jsjson.Object {
	return jsjson.Obj("inFlight", c.InFlight, "awaitingHuman", c.AwaitingHuman)
}

// FactoryCounts are the factory counts of the canonical state; the gauges Milo exports carry exactly these
// values.
func FactoryCounts(runs []*cstore.RunsClass, requests []*cstore.WorkRequest, pulls []*cstore.PullsClass) Counts {
	var counts Counts
	for _, run := range runs {
		if slices.Contains(domain.InFlightStatuses, run.Status) {
			counts.InFlight++
		}
		if run.Status == cstore.AwaitingUser {
			counts.AwaitingHuman++
		}
	}
	for _, request := range requests {
		if request.State == cstore.NeedsDecision || request.State == cstore.NeedsClarification {
			counts.AwaitingHuman++
		}
	}
	for _, pull := range pulls {
		if pull.Remote.State == cstore.Open && waitsForPerson(pull) {
			counts.AwaitingHuman++
		}
	}
	return counts
}

// factoryState is the project's execution snapshot from canonical state: running work with its turns and
// source ticket, work waiting for an infrastructure retry, held requests, token and run-time totals and the
// latest rate limits Codex reported, as stored. Totals are the sums of the per-run records.
func factoryState(r *records, now float64) *jsjson.Object {
	byID := map[string]*cstore.WorkRequest{}
	for _, request := range r.requests {
		byID[request.ID] = request
	}
	ticket := func(request *cstore.WorkRequest) *jsjson.Object {
		snapshot, _ := request.Ticket.Get()
		return jsjson.Obj("identifier", orNull(snapshot.Identifier), "url", orNull(request.Source.URL))
	}
	ticketOf := func(run *cstore.RunsClass) any {
		request := byID[text(run.RequestID)]
		if run.RequestID == nil || *run.RequestID == "" || request == nil {
			return nil
		}
		if _, ok := request.Ticket.Get(); !ok && text(request.Source.URL) == "" {
			return nil
		}
		return ticket(request)
	}
	var input, output, total, runtimeMS float64
	var rateLimits any
	var observedAt float64
	for _, run := range r.runs {
		if run.Usage != nil {
			input += run.Usage.InputTokens
			output += run.Usage.OutputTokens
			total += runsdomain.TotalTokens(*run.Usage)
		}
		runtimeMS += budget.EndedActiveMS(run, now)
		if limits, ok := run.RateLimits.Get(); ok && (rateLimits == nil || limits.ObservedAt > observedAt) {
			rateLimits, _ = r.stored[run].Get("rateLimits")
			observedAt = limits.ObservedAt
		}
	}
	running, retrying, held := []any{}, []any{}, []any{}
	for _, run := range r.runs {
		if run.Status == cstore.RunStatusRunning {
			turns := 0.0
			if run.Usage != nil {
				turns = number(run.Usage.Turns, 0)
			}
			running = append(running, jsjson.Obj("runId", run.ID, "requestId", orNull(run.RequestID), "kind", string(run.Kind),
				"stage", run.Stage, "since", number(run.ActiveSince, run.UpdatedAt), "turns", turns, "ticket", ticketOf(run)))
		}
	}
	for _, run := range r.runs {
		if retry, ok := run.Retry.Get(); ok && run.Status == cstore.RunStatusQueued {
			retrying = append(retrying, jsjson.Obj("runId", run.ID, "requestId", orNull(run.RequestID), "kind", string(run.Kind),
				"dueAt", retry.DueAt, "failures", retry.Failures, "reason", orNull(run.Reason), "ticket", ticketOf(run)))
		}
	}
	for _, request := range r.requests {
		if hold, ok := request.Hold.Get(); ok {
			held = append(held, jsjson.Obj("requestId", request.ID, "reason", string(hold.Reason), "since", hold.Since,
				"ticket", ticket(request)))
		}
	}
	return jsjson.Obj("running", running, "retrying", retrying, "held", held,
		"tokens", jsjson.Obj("input", input, "output", output, "total", total), "runtimeMs", runtimeMS, "rateLimits", rateLimits)
}

// Dashboard is the read-only dashboard of one project: the workflow canvas with every request, run and pull
// request at its current stage, the latest runs and the activity record, all from canonical state, and the five
// header values from CloudWatch. Reading it changes no record.
type Dashboard struct {
	ctx *platform.Context
}

// NewDashboard is the dashboard over the context.
func NewDashboard(c *platform.Context) *Dashboard { return &Dashboard{ctx: c} }

func runState(run *cstore.RunsClass) string {
	switch run.Status {
	case cstore.AwaitingUser:
		return stateWaitingHuman
	case cstore.RunStatusQueued:
		return stateQueued
	}
	return stateActive
}

// workTitle is the title of work that belongs to no request: what kind of factory work it is.
func workTitle(run *cstore.RunsClass) string {
	switch {
	case run.Benchmark != nil:
		return "개선 비교 재실행"
	case run.Improvement != nil:
		return "팩토리 개선 요청"
	case run.Kind == cstore.RunKindReview:
		return "패턴 리뷰"
	}
	return kindTitle(run)
}

func kindTitle(run *cstore.RunsClass) string {
	if title, ok := kinds[string(run.Kind)]; ok {
		return title
	}
	return string(run.Kind)
}

// placed is where an open run is on the canvas, in the key order the canvas item holds: stage, state, since,
// activity and reason.
func placed(stage, state string, since float64, activity string, reason any) *jsjson.Object {
	return jsjson.Obj("stage", stage, "state", state, "since", since, "activity", activity, "reason", reason)
}

// place is where an open run is on the canvas: by its kind, its recorded stage and the step its execution
// reported; a change run without a report, running or waiting, by its recorded phase from when that phase
// began.
func place(run *cstore.RunsClass, execution *cstore.RuntimeExecution) *jsjson.Object {
	coding := run.Kind == cstore.RunKindChange
	phase := cstore.RunPhasePlanning
	if run.Phase != nil {
		phase = *run.Phase
	}
	// A change run's plan and evaluation belong to the build they come before or after; only a build adds a round.
	building := !coding || phase == cstore.Building
	round := ""
	if coding {
		rounds := len(run.Attempts)
		if run.Status == cstore.RunStatusRunning && building {
			rounds++
		}
		round = " · " + jsjson.FormatNumber(float64(rounds)) + "회차"
	}
	since := number(run.ActiveSince, run.UpdatedAt)
	var reason any
	if run.Status == cstore.AwaitingUser {
		if run.Reason != nil {
			reason = *run.Reason
		} else {
			reason = run.Stage
		}
	}
	if run.Kind == cstore.RunKindDecision || run.Stage == "scope_review" {
		activity := "범위 밖 변경 · 결정 확인 대기"
		if run.Kind == cstore.RunKindDecision {
			activity = "ADR 결정 초안 작성"
		}
		return placed("decision", runState(run), since, activity, reason)
	}
	if !coding {
		activity := kindTitle(run)
		if run.Kind == cstore.RunKindReview {
			activity = "패턴 리뷰"
		}
		return placed("analysis", runState(run), since, activity, reason)
	}
	if run.Stage == "publication_waiting" || run.Status == cstore.AwaitingExternal {
		return placed("delivery", runState(run), run.UpdatedAt, "PR 게시", nil)
	}
	if execution != nil {
		if reported, ok := execution.Phase.Get(); ok && run.Status == cstore.RunStatusRunning && reported != "" {
			step := phases[reported]
			return placed(step.stage, stateActive, execution.UpdatedAt, step.text+round, nil)
		}
	}
	// Without a report from the runtime, a change run is placed by the phase recorded on it, also while its next
	// execution of that phase waits to start or to be retried: its plan and its evaluation are not code
	// modification. Its elapsed time is the phase's own, from when it began or last became active within it.
	stage, activity := "change", "코드 수정"
	switch phase {
	case cstore.RunPhasePlanning:
		stage, activity = "plan", "계획"
	case cstore.RunPhaseEvaluating:
		stage, activity = "evaluation", "독립 평가"
	}
	switch run.Status {
	case cstore.RunStatusQueued:
		activity = "작업자 대기"
	case cstore.AwaitingUser:
		activity = "사용자 확인 대기"
	}
	if reason == nil && run.Status == cstore.RunStatusQueued {
		reason = run.Stage
	}
	return placed(stage, runState(run), math.Max(number(run.PhaseSince, since), since), activity+round, reason)
}

// item is a canvas item: base members first, then the placement, then the rest, a member set again keeping its
// place.
func item(parts ...*jsjson.Object) *jsjson.Object {
	out := jsjson.NewObject()
	for _, part := range parts {
		for _, key := range part.Keys() {
			value, _ := part.Get(key)
			out.Set(key, value)
		}
	}
	return out
}

// latestFirst sorts runs by their last update, newest first, keeping the order of runs updated together.
func latestFirst(runs []*cstore.RunsClass) []*cstore.RunsClass {
	out := slices.Clone(runs)
	slices.SortStableFunc(out, func(a, b *cstore.RunsClass) int { return cmp.Compare(b.UpdatedAt, a.UpdatedAt) })
	return out
}

func values[T any](items []*T) []T {
	out := make([]T, len(items))
	for i, item := range items {
		out[i] = *item
	}
	return out
}

// optional is a number as the dashboard answers it: null when unknown.
func optional(value *float64) any {
	if value == nil {
		return nil
	}
	return *value
}

// measure is a loop's tension measure in the key order the dashboard answers it.
func measure(m cstore.TensionMeasure) *jsjson.Object {
	return jsjson.Obj("goal", string(m.Goal), "tension", string(m.Tension), "ended", m.Ended, "completed", m.Completed,
		"completionRate", optional(m.CompletionRate), "ciFirstPass", optional(m.CiFirstPass),
		"tokensPerCompleted", optional(m.TokensPerCompleted), "activeMsPerCompleted", optional(m.ActiveMSPerCompleted),
		"roundsPerCompleted", optional(m.RoundsPerCompleted))
}

// StagesJSON are the canvas stages as the dashboard answers them.
func StagesJSON() []any {
	out := make([]any, len(Stages))
	for i, stage := range Stages {
		out[i] = jsjson.Obj("id", stage.ID, "label", stage.Label)
	}
	return out
}

// EdgesJSON are the canvas hand-offs as the dashboard answers them.
func EdgesJSON() []any {
	out := make([]any, len(Edges))
	for i, edge := range Edges {
		out[i] = jsjson.Obj("from", edge.From, "to", edge.To, "kind", edge.Kind)
	}
	return out
}

// View is the project's dashboard, for any member: its tension pairs, the canvas, the counts the gauges carry,
// the execution snapshot, the latest 20 runs and the latest 40 activity entries.
func (d *Dashboard) View(ctx context.Context, actor *cstore.User, projectID string) (*jsjson.Object, error) {
	c := d.ctx
	project, err := c.Project(ctx, actor.ID, projectID, cstore.Viewer)
	if err != nil {
		return nil, err
	}
	now := float64(c.Now())
	var r records
	if err := r.load(ctx, c.Store, &projectID, true); err != nil {
		return nil, err
	}
	executions, _, err := listed[cstore.RuntimeExecution](ctx, c.Store, "runtimeExecutions", &projectID)
	if err != nil {
		return nil, err
	}
	allRuns, requests, pulls := r.runs, r.requests, r.pulls
	// Benchmark replays are no request's work; they appear in the run list of the improvement loop only.
	runs := slices.DeleteFunc(slices.Clone(allRuns), func(run *cstore.RunsClass) bool { return run.Benchmark != nil })
	running := map[string]*cstore.RuntimeExecution{}
	for _, execution := range executions {
		if id := text(execution.RunID); id != "" && execution.State == cstore.RuntimeExecutionStateRunning && !execution.Terminated {
			if known := running[id]; known == nil || known.CreatedAt < execution.CreatedAt {
				running[id] = execution
			}
		}
	}
	items := []any{}
	pulled := map[string]bool{}
	for _, pull := range pulls {
		pulled[pull.RunID] = true
	}
	// A request replaced by a newer revision is shown through that revision only. An edit recorded while Milo's
	// ticket review label gates its ticket is no work and replaces nothing until it is applied.
	superseded := requestshandler.ReplacedRevisions(requests)
	for _, request := range requests {
		if request.State == cstore.WorkRequestStateCancelled || request.State == cstore.WorkRequestStateNoChange ||
			request.State == cstore.WorkRequestStateDone || superseded[request.ID] || (request.Unapplied != nil && *request.Unapplied) {
			continue
		}
		label := "#" + js.PrefixUTF16(request.ID, 6)
		// A split request is shown by its progress; its subtasks carry the work on the canvas.
		if request.State == cstore.Split {
			// Each subtask counts by its latest revision.
			finished, children := 0, 0
			for _, child := range requests {
				parent, has := child.ParentID.Get()
				origin, _ := child.Origin.Get()
				if has && parent == request.ID && origin == cstore.Subtask && !superseded[child.ID] {
					children++
					if requestshandler.RequestFinished(child, allRuns, pulls) {
						finished++
					}
				}
			}
			items = append(items, jsjson.Obj("key", "request:"+request.ID, "label", label, "title", request.Title,
				"stage", "analysis", "state", stateActive, "since", request.UpdatedAt,
				"activity", "하위 작업 "+jsjson.FormatNumber(float64(finished))+"/"+jsjson.FormatNumber(float64(children))+" 끝남",
				"reason", nil, "requestId", request.ID, "runId", nil, "pullId", nil))
			continue
		}
		var own []*cstore.RunsClass
		for _, run := range runs {
			if run.RequestID != nil && *run.RequestID == request.ID {
				own = append(own, run)
			}
		}
		own = latestFirst(own)
		// Pull request tasks belong to the pull request's item; factory reviews are not request work.
		var active *cstore.RunsClass
		for _, run := range own {
			if run.Kind != cstore.RunKindReview && run.PullTask == nil && slices.Contains(open, run.Status) {
				active = run
				break
			}
		}
		base := jsjson.Obj("key", "request:"+request.ID, "label", label, "title", request.Title, "requestId", request.ID, "pullId", nil)
		// A ticket request's content waits for its review until it has a verdict, also while its analysis, which
		// is that review, runs. The review is read only where that wait is shown.
		ticket := ticketshandler.NeedsTicketReview(c, request)
		unreviewed := false
		if ticket && ((active != nil && active.Kind == cstore.RunKindAnalysis) || (active == nil && request.State == cstore.Received)) {
			review, err := ticketshandler.TicketReviewOf(ctx, c, request)
			if err != nil {
				return nil, err
			}
			unreviewed = review == nil
		}
		if active != nil {
			entry := item(base, place(active, running[active.ID]))
			if unreviewed {
				entry.Set("activity", "티켓 리뷰 대기")
			}
			items = append(items, entry.Set("runId", active.ID))
			continue
		}
		var change *cstore.RunsClass
		for _, run := range own {
			if run.Kind == cstore.RunKindChange {
				change = run
				break
			}
		}
		// A delivered request is shown by its pull request from here on.
		if change != nil && pulled[change.ID] {
			continue
		}
		waiting := func(stage, activity string) *jsjson.Object {
			return item(base, placed(stage, stateWaitingHuman, request.UpdatedAt, activity, string(request.State))).Set("runId", nil)
		}
		switch {
		case request.State == cstore.Received:
			activity := "분석 대기"
			if unreviewed {
				activity = "티켓 리뷰 대기"
			}
			items = append(items, item(base, placed("intake", stateQueued, request.CreatedAt, activity, nil)).Set("runId", nil))
		case request.State == cstore.Analyzing:
			items = append(items, item(base, placed("analysis", stateQueued, request.UpdatedAt, "분석 대기", nil)).Set("runId", nil))
		case request.State == cstore.NeedsClarification:
			// A ticket request waits for its requester to complete the ticket.
			activity := "추가 확인 답변 대기"
			if ticket {
				activity = "티켓 보완 대기"
			}
			items = append(items, waiting("analysis", activity))
		case request.State == cstore.NeedsDecision:
			items = append(items, waiting("decision", "ADR 결정 확인 대기"))
		case change == nil:
			pending := requestshandler.UnfinishedDependencies(request, requests, allRuns, pulls)
			// A cancelled dependency never merges, so the subtask waits for a person rather than for other work.
			blocked := slices.ContainsFunc(pending, func(item *cstore.WorkRequest) bool { return item.State == cstore.WorkRequestStateCancelled })
			state, activity := stateQueued, "코드 수정 대기"
			if blocked {
				state, activity = stateWaitingHuman, "선행 하위 작업이 취소되어 담당자 확인 대기"
			} else if len(pending) > 0 {
				activity = "선행 하위 작업 대기"
			}
			items = append(items, item(base, placed("change", state, request.UpdatedAt, activity, nil)).Set("runId", nil))
		case change.Status == cstore.RunStatusCompleted:
			items = append(items, item(base, placed("delivery", stateQueued, change.UpdatedAt, "PR 전달 대기", nil)).Set("runId", change.ID))
		default:
			var reason any = string(change.Status)
			if change.Reason != nil {
				reason = *change.Reason
			}
			items = append(items, item(base, placed("change", stateStopped, change.UpdatedAt, "실행 중단", reason)).Set("runId", change.ID))
		}
	}
	for _, pull := range pulls {
		var requestID any
		for _, run := range runs {
			if run.ID == pull.RunID {
				requestID = orNull(run.RequestID)
				break
			}
		}
		base := jsjson.Obj("key", "pull:"+pull.ID, "label", "PR "+pull.Remote.RemoteID, "title", pull.Remote.Title,
			"requestId", requestID, "runId", pull.RunID, "pullId", pull.ID)
		if pull.Remote.State == cstore.RemotePullStateMerged {
			if now-pull.UpdatedAt <= day {
				items = append(items, item(base, placed("merged", stateDone, pull.UpdatedAt, MergedActivity(pull), nil)))
			}
			continue
		}
		if pull.Remote.State != cstore.Open {
			continue
		}
		var task *cstore.RunsClass
		for _, run := range runs {
			if run.PullTask != nil && run.PullTask.PullID == pull.ID && slices.Contains(domain.InFlightStatuses, run.Status) {
				task = run
				break
			}
		}
		if task != nil && (task.Kind == cstore.PullLand || task.Kind == cstore.PullRepair) {
			activity := "필수 CI 실패 수정"
			if task.Kind == cstore.PullLand {
				activity = "대상 브랜치 통합 충돌 해결"
			}
			items = append(items, item(base, placed("change", runState(task), number(task.ActiveSince, task.UpdatedAt), activity, nil)).Set("runId", task.ID))
			continue
		}
		// Required CI Milo left to people: the reason and the failing checks of the head. While Milo reads its
		// own commit on the pull request back, the item is Milo's result check, not a person's turn.
		if ciRepair := pulldisplay.HeadRecord(pull, pulldisplay.CIRepair); ciRepair != nil {
			var failing []string
			for _, check := range pull.Remote.Checks {
				if check.HeadSHA == pull.Remote.HeadSHA && check.Status == cstore.CiCheckStatusFailed && !slices.Contains(failing, check.Name) {
					failing = append(failing, check.Name)
				}
			}
			activity := ciRepair.Reason
			if len(failing) > 0 {
				activity += " (" + strings.Join(failing, ", ") + ")"
			}
			state, reason := stateWaitingHuman, "ci_failed"
			if pulldisplay.ReadingBack(ciRepair) {
				state, reason = stateActive, "outcome_unknown"
			}
			items = append(items, item(base, placed("approval", state, pull.UpdatedAt, activity, reason)))
			continue
		}
		if landing := pulldisplay.HeadRecord(pull, pulldisplay.Landing); landing != nil {
			state, reason := stateWaitingHuman, "integration_needed"
			if pulldisplay.ReadingBack(landing) {
				state, reason = stateActive, "outcome_unknown"
			}
			items = append(items, item(base, placed("approval", state, pull.UpdatedAt, landing.Reason, reason)))
			continue
		}
		judgment, judged := pull.TierJudgment.Get()
		switch {
		case task != nil && task.Kind == cstore.PullCheck:
			items = append(items, item(base, placed("checks", runState(task), number(task.ActiveSince, task.UpdatedAt), "새 head 재검사", nil)).Set("runId", task.ID))
		case task != nil:
			items = append(items, item(base, placed("tier", runState(task), number(task.ActiveSince, task.UpdatedAt), "4관점 리뷰", nil)).Set("runId", task.ID))
		case pull.Remote.Draft:
			items = append(items, item(base, placed("delivery", stateWaitingHuman, pull.UpdatedAt, "초안 PR · 사람 확인 필요", nil)))
		case !judged:
			items = append(items, item(base, placed("tier", stateQueued, pull.UpdatedAt, "리뷰 등급 판정 대기", nil)))
		case judgment.Tier == "low" && judgment.Status == cstore.Judged:
			state, activity := stateQueued, "low · 바로 병합 조건 확인"
			if pull.Remote.MergeQueued {
				state, activity = stateActive, "병합 대기열"
			}
			items = append(items, item(base, placed("fastlane", state, judgment.At, activity, string(pull.MergeState))))
		default:
			stopped := judgment.Status == cstore.Stopped
			state := stateActive
			if stopped || slices.Contains(humanPull, pull.MergeState) {
				state = stateWaitingHuman
			}
			approvals := 0
			if counted, ok := pull.Approvals.Get(); ok && counted.HeadSHA == pull.Remote.HeadSHA {
				approvals = len(counted.Approvers)
			}
			activity := string(judgment.Tier) + " · 승인 " + jsjson.FormatNumber(float64(approvals)) + "/" +
				jsjson.FormatNumber(approval.Required(&judgment, &pull.Remote))
			reason := string(pull.MergeState)
			if stopped {
				reason = "stopped"
			}
			items = append(items, item(base, placed("approval", state, judgment.At, activity, reason)))
		}
	}
	// Work of no request is placed too: baseline and ontology preparation, pattern reviews, improvement batches and
	// their comparison replays, each at its own stage with its kind as the title.
	for _, run := range allRuns {
		if text(run.RequestID) == "" && slices.Contains(open, run.Status) && !pulled[run.ID] {
			items = append(items, item(jsjson.Obj("key", "run:"+run.ID, "label", "#"+js.PrefixUTF16(run.ID, 6), "title", workTitle(run)),
				place(run, running[run.ID]), jsjson.Obj("requestId", nil, "runId", run.ID, "pullId", nil)))
		}
	}
	history, err := c.Store.RecentHistory(ctx, projectID, 40)
	if err != nil {
		return nil, err
	}
	// Each loop's tension pair over its own window, from the canonical records: the product loop's from its
	// active profile, the factory loop's from its active definition, which also pays for the factory loop's own
	// work.
	profileRaw, err := c.Store.Require(ctx, "profiles", project.ProfileID)
	if err != nil {
		return nil, err
	}
	profile, err := decode[cstore.Profile]("profiles", profileRaw)
	if err != nil {
		return nil, err
	}
	var productMetrics cstore.FactoryLoopDefinitionMetrics
	if profile.Factory != nil && profile.Factory.Metrics != nil {
		metrics := profile.Factory.Metrics
		productMetrics = factoryloopdomain.LoopMetrics(&cstore.FactoryLoopDefinitionMetrics{Goal: metrics.Goal, Tension: metrics.Tension,
			WindowDays: metrics.WindowDays})
	} else {
		productMetrics = factoryloopdomain.LoopMetrics(nil)
	}
	definition, err := factoryloophandler.ActiveFactoryLoopDefinition(ctx, c.Store, project)
	if err != nil {
		return nil, err
	}
	factoryMetrics := factoryloopdomain.LoopMetrics(factoryloopdomain.FactoryLoopSettingsOf(definition).Metrics)
	loop := factoryloopdomain.LoopRecords{Runs: values(allRuns), Requests: values(requests), Pulls: values(pulls)}
	firstPass := func(pull *cstore.PullsClass, run *cstore.RunsClass) *bool {
		return factoryloophandler.CIPassedFirst(pull, run.Profile.RequiredCi)
	}
	productFrom, productTo := factoryloopdomain.MetricWindow(&productMetrics, now)
	factoryFrom, factoryTo := factoryloopdomain.MetricWindow(&factoryMetrics, now)
	product := factoryloopdomain.TensionMeasure(loop, productFrom, productTo, factoryloopdomain.TensionOptions{Metrics: &productMetrics, FirstPass: firstPass})
	factory := factoryloopdomain.TensionMeasure(loop, factoryFrom, factoryTo,
		factoryloopdomain.TensionOptions{Metrics: &factoryMetrics, Factory: true, FirstPass: firstPass})
	// Beside the factory loop's pair, over its window: how its activated improvements were enforced.
	evolutions, _, err := listed[cstore.Evolution](ctx, c.Store, "evolutions", &projectID)
	if err != nil {
		return nil, err
	}
	enforcement := factoryloopdomain.EnforcementMeasureOf(loop, values(evolutions), factoryFrom, factoryTo)
	latest := latestFirst(runs)
	listedRuns := []any{}
	for _, run := range latest[:min(len(latest), 20)] {
		var title any
		for _, request := range requests {
			if run.RequestID != nil && request.ID == *run.RequestID {
				title = request.Title
				break
			}
		}
		listedRuns = append(listedRuns, jsjson.Obj("id", run.ID, "kind", string(run.Kind), "status", string(run.Status), "stage", run.Stage,
			"title", title, "rounds", float64(len(run.Attempts)), "activeMs", run.ActiveMS, "updatedAt", run.UpdatedAt))
	}
	activity := make([]any, len(history))
	for i, entry := range history {
		words, ok := Actions[entry.Action]
		if !ok {
			words = entry.Action
		}
		activity[i] = jsjson.Obj("sequence", entry.Sequence, "at", entry.At, "action", entry.Action, "text", words)
	}
	return jsjson.Obj(
		"tension", jsjson.Obj("product", measure(product), "factory", measure(factory),
			"productDays", productMetrics.WindowDays, "factoryDays", factoryMetrics.WindowDays,
			// Beside the product loop's pair: the share of its ended requests the token limit stopped.
			"productTokenLimitEnded", optional(factoryloopdomain.TokenLimitEnded(loop, productFrom, productTo)),
			"factoryEnforcement", jsjson.Obj("points", float64(enforcement.Points), "guidance", float64(enforcement.Guidance),
				"guidanceShare", optional(enforcement.GuidanceShare), "checkFailures", float64(enforcement.CheckFailures))),
		"project", jsjson.Obj("id", project.ID, "name", project.Name),
		"generatedAt", now,
		"stages", StagesJSON(),
		"edges", EdgesJSON(),
		"items", items,
		// The same set the exported gauges count, benchmark replays included.
		"counts", FactoryCounts(allRuns, requests, pulls).object(),
		"state", factoryState(&r, now),
		"runs", listedRuns,
		"activity", activity,
	), nil
}

// State is the project's execution snapshot; only the project's members read it.
func (d *Dashboard) State(ctx context.Context, actor *cstore.User, projectID string) (*jsjson.Object, error) {
	c := d.ctx
	if _, err := c.Project(ctx, actor.ID, projectID, cstore.Viewer); err != nil {
		return nil, err
	}
	var r records
	if err := r.load(ctx, c.Store, &projectID, false); err != nil {
		return nil, err
	}
	generated := jsjson.Obj("generatedAt", float64(c.Now()))
	return item(generated, factoryState(&r, float64(c.Now()))), nil
}

// metricQueries are the five header values' PromQL queries for a project, in the order the dashboard answers
// them. Every selector names the project and, when the installation's namespace is known, the namespace its
// metrics carry as the resource attribute `service.namespace`, so installations sharing an account never mix.
// No range selector is longer than a day, the longest CloudWatch accepts: the week of first rounds is the sum
// of seven consecutive days.
func metricQueries(projectID, namespace string) [][2]string {
	installation := ""
	if namespace != "" {
		installation = `,"@resource.service.namespace"="` + namespace + `"`
	}
	of := func(name, extra string) string {
		return `{"` + name + `","milo.project.id"="` + projectID + `"` + installation + extra + `}`
	}
	// A counter with no data point in the window is 0 only while the project's gauge proves export is on.
	exporting := `(0 * max(last_over_time(` + of(metrics.MetricInFlight, "") + `[10m])))`
	window := func(name, span string) string {
		return `(sum(sum_over_time(` + of(name, "") + `[` + span + `])) or ` + exporting + `)`
	}
	// week is the count of the last seven days, one day at a time; a day without data points adds 0.
	week := func(selector string) string {
		days := make([]string, firstPassDays)
		for i := range days {
			offset := ""
			if i > 0 {
				offset = " offset " + strconv.Itoa(i) + "d"
			}
			days[i] = `(sum(sum_over_time(` + selector + `[1d]` + offset + `)) or vector(0))`
		}
		return `(` + strings.Join(days, " + ") + `)`
	}
	// A week without a first round has no rate: its count of 0 is filtered out rather than divided by.
	firstPass := week(of(metrics.MetricFirstRound, `,"milo.outcome"="passed"`)) + ` / (` +
		week(of(metrics.MetricFirstRound, "")) + ` > 0)`
	return [][2]string{
		{"inFlight", `max(last_over_time(` + of(metrics.MetricInFlight, "") + `[10m]))`},
		{"awaitingHuman", `max(last_over_time(` + of(metrics.MetricAwaitingHuman, "") + `[10m]))`},
		{"merged", window(metrics.MetricMerged, "24h")},
		{"ciFirstPass", firstPass},
		{"spans", window(metrics.MetricSpans, "24h")},
	}
}

// firstPassDays are the days the CI first-pass rate counts.
const firstPassDays = 7

// read is one header value; a query that fails leaves only that value unknown, without the provider's text.
func read(ctx context.Context, port telemetry.Port, promql string) (value telemetry.Value) {
	defer func() {
		if recover() != nil {
			value = telemetry.Value{Reason: UnreadableMetric}
		}
	}()
	return port.Query(ctx, promql)
}

func valueJSON(value telemetry.Value) *jsjson.Object {
	var number, reason any
	if value.Value != nil {
		number = *value.Value
	}
	if value.Reason != "" {
		reason = value.Reason
	}
	return jsjson.Obj("value", number, "reason", reason)
}

// Metrics are the five header values, each from CloudWatch PromQL and read at once; unknown with its reason
// when it cannot be read. Only the project's members read them.
func (d *Dashboard) Metrics(ctx context.Context, actor *cstore.User, projectID string) (*jsjson.Object, error) {
	c := d.ctx
	if _, err := c.Project(ctx, actor.ID, projectID, cstore.Viewer); err != nil {
		return nil, err
	}
	if !projectLabel.MatchString(projectID) {
		return nil, domain.NewError(domain.InvalidInput)
	}
	port := c.Telemetry
	namespace := telemetry.NamespaceOf(port)
	if !projectLabel.MatchString(namespace) {
		namespace = ""
	}
	queries := metricQueries(projectID, namespace)
	answers := make([]telemetry.Value, len(queries))
	var wait sync.WaitGroup
	for i, query := range queries {
		wait.Go(func() { answers[i] = read(ctx, port, query[1]) })
	}
	wait.Wait()
	result := jsjson.NewObject()
	for i, query := range queries {
		result.Set(query[0], valueJSON(answers[i]))
	}
	var source, console any
	if port.Enabled() {
		source = "cloudwatch"
	}
	if region := port.Region(); region != "" {
		console = "https://" + region + ".console.aws.amazon.com/cloudwatch/home?region=" + region
	}
	return jsjson.Obj("source", source, "consoleUrl", console, "values", result), nil
}
