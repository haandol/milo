package ticketshandler

import (
	"cmp"
	"context"
	"math"
	"slices"
	"strconv"
	"strings"
	"sync"

	requestshandler "github.com/haandol/milo/server/internal/api/features/requests/handler"
	ticketsdomain "github.com/haandol/milo/server/internal/api/features/tickets/domain"
	"github.com/haandol/milo/server/internal/api/platform"
	"github.com/haandol/milo/server/internal/api/platform/ports"
	"github.com/haandol/milo/server/internal/connectors/events"
	cstore "github.com/haandol/milo/server/internal/contract/store"
	"github.com/haandol/milo/server/internal/domain"
	"github.com/haandol/milo/server/internal/domain/budget"
	"github.com/haandol/milo/server/internal/domain/ticket"
	"github.com/haandol/milo/server/internal/js"
	"github.com/haandol/milo/server/internal/jsjson"
)

// TicketMarker is the identity line of the one Milo status comment; a lost comment id is found again by it.
const TicketMarker = "Milo 상태 코멘트 · 자동 갱신"

// UnappliedEditNotice is what the comment says of an edit Milo recorded but does not use while its ticket
// review label is on.
const UnappliedEditNotice = "- 리뷰 뒤 바뀐 내용은 작업에 반영되지 않았습니다. 리뷰됨 라벨을 떼면 다시 리뷰합니다."

// Stage is a ticket stage Milo transitions a ticket to.
type Stage = cstore.TicketStatusRecordStage

// stageOrder orders the stages: Milo only ever moves a ticket forward.
var stageOrder = map[Stage]float64{cstore.TicketReviewed: 0.5, cstore.TicketStatusRecordStageStarted: 1,
	cstore.TicketStatusRecordStageReview: 2, cstore.TicketStatusRecordStageDone: 3}

// accessRecheckMS is how long a recorded write access answer holds before it is asked again, by its state.
var accessRecheckMS = map[cstore.EventConnectionWriteAccessState]float64{
	cstore.EventConnectionWriteAccessStateConfirmed: 6 * 60 * 60_000,
	cstore.EventConnectionWriteAccessStateUnknown:   10 * 60_000,
	cstore.Denied: 60 * 60_000,
}

const (
	// retryMS is how long after a failed write the ticket is written again.
	retryMS = 60_000
	// targetsMax and targetMax bound the provider states a stage's attempts were sent towards that Milo keeps
	// (the latest ones), and each one's name in UTF-16 code units.
	targetsMax = 5
	targetMax  = 200
	// writerMS is how long a write-back holds the ticket it took for its write (see TicketStatusRecord.writer)
	// before another may take it over: by then the invocation that took it has ended, as one that admitted any
	// external write has (see ports.StoppedAdmissionMS), so a write it left without an outcome is not sent any more.
	writerMS = ports.StoppedAdmissionMS
)

// refused are the failures in which the provider refused the write, so the ticket did not move.
var refused = map[string]bool{string(domain.ProviderDenied): true, string(domain.Conflict): true}

// held reports whether a write-back holds the ticket of the record now; each write takes it under an identity
// of its own.
func held(record *cstore.TicketStatusRecord, now int64) bool {
	if record == nil {
		return false
	}
	writer, ok := record.Writer.Get()
	return ok && float64(now)-writer.At < writerMS
}

var activeStatuses = []cstore.RunStatus{cstore.RunStatusQueued, cstore.RunStatusRunning, cstore.AwaitingExternal, cstore.AwaitingUser}

func activeRun(run *cstore.RunsClass) bool { return slices.Contains(activeStatuses, run.Status) }

var kindText = map[cstore.RunKind]string{
	cstore.RunKindBaseline: "기준선 준비 중",
	cstore.RunKindOntology: "업무 모델 준비 중",
	cstore.RunKindAnalysis: "요청 분석 중",
	cstore.RunKindDecision: "ADR 결정 초안 작성 중",
}

// AwaitingBaselineNotice is the wait reason of a request while the project's baseline awaits an administrator's
// adoption.
const AwaitingBaselineNotice = "- 대기 이유: 관리자가 현재 버전의 기준선을 채택해야 합니다. 채택 전에는 분석·ADR 결정 확인·코드 수정·병합이 진행되지 않습니다."

// AwaitingModelNotice is the wait reason of a ticket request whose review waits for a business model: the
// ontology is on without a model adopted for the baseline, and only the project's owners can change that.
const AwaitingModelNotice = "- 대기 이유: 온톨로지가 켜져 있지만 현재 기준선에 채택한 업무 모델이 없습니다. 관리자나 지정한 업무 전문가가 Milo에서 업무 모델을 만들어 채택하거나, 관리자가 온톨로지를 끄면 티켓을 고치지 않아도 리뷰가 시작됩니다."

// AwaitsModel reports whether a ticket request's review waits for the project's business model: the ontology is
// on, the baseline is adopted, no model is adopted for it at its adopted version (see requestshandler.ModelReady)
// and no project generation of one is queued or executing. While a generation runs, Milo may still renew the
// model automatically.
func AwaitsModel(ctx context.Context, c *platform.Context, project *cstore.Project, baseline *cstore.Baseline, runs []*cstore.RunsClass) (bool, error) {
	if !project.OntologyEnabled || baseline == nil || baseline.Status != cstore.BaselineStatusAdopted || baseline.AdoptedSHA == nil {
		return false, nil
	}
	if slices.ContainsFunc(runs, func(run *cstore.RunsClass) bool {
		return run.Kind == cstore.RunKindOntology && run.RequestID == nil && activeRun(run)
	}) {
		return false, nil
	}
	ready, err := requestshandler.ModelReady(ctx, c.Store, project, baseline, *baseline.AdoptedSHA)
	return !ready, err
}

// PreparesBaseline reports whether the run prepares the project's baseline as it now stands: a baseline run of no
// request. One from before a stale baseline stopped holding prepared nothing for what invalidated it, such as a
// changed harness at the same version.
func PreparesBaseline(run *cstore.RunsClass, baseline *cstore.Baseline) bool {
	return run.Kind == cstore.RunKindBaseline && run.RequestID == nil &&
		(baseline.Status != cstore.BaselineStatusStale || run.CreatedAt >= baseline.UpdatedAt)
}

// BaselineAwaitsAdoption reports whether the project's baseline waits for an administrator's adoption: it no
// longer holds (the branch moved on, or a harness change or reconnect invalidated it) and the preparation of the
// current version, started since, finished without renewing it. Before that preparation ends the baseline may
// still renew automatically.
func BaselineAwaitsAdoption(baseline *cstore.Baseline, runs []*cstore.RunsClass) bool {
	if baseline == nil || baseline.Status != cstore.BaselineStatusStale {
		return false
	}
	prepared := false
	for _, run := range runs {
		if !PreparesBaseline(run, baseline) {
			continue
		}
		if activeRun(run) {
			return false
		}
		prepared = true
	}
	return prepared
}

var mergeText = map[cstore.PullMergeState]string{
	"not_requested":      "병합 미요청",
	"ci_waiting":         "CI 대기",
	"review_waiting":     "리뷰 대기",
	"reviewer_shortage":  "리뷰어 부족",
	"integration_needed": "대상 브랜치 통합 필요",
	"blocked":            "병합 조건 확인 중",
	"queued":             "병합 대기열",
	"merged":             "병합 완료",
}

// ViewedReview is the ticket review marks a ticket shows for its latest revision's verdict: the reviewed
// content's digest, the verdict, the ticket review section for the body and whether Milo confirmed its label for
// this very pass.
type ViewedReview struct {
	Digest         string
	Status         cstore.TicketTicketReviewStatus
	Section        string
	LabelConfirmed bool
}

// TicketView is what the ticket shows for a logical request: the stage to transition to (nil for none), the
// comment's lines and the review marks (nil while the content has none, for a verdict recovered from the
// ticket's own section, which the ticket shows already, or for a request whose ticket has no review).
type TicketView struct {
	Stage        *Stage
	Lines        []string
	TicketReview *ViewedReview
}

// TicketReviewState is a ticket request's review as the ticket shows it: whether it is a ticket request, the
// record of its content's review, the seal and machine-readable record its section carries (see
// TicketReviewSeal; nil for none), whether the request ended without a verdict — its analysis failed and is not
// tried again — and, for a pass: Labelled, Milo confirmed its label for it, so the label gates the ticket (see
// LabelledPass); Unapplied, an edit since the review was recorded but is not work input while the label is on;
// Questions, what a later analysis of the passed content asks the requester, redacted, once it needs
// clarification; AwaitsModel, the review waits for the project's business model (see AwaitsModel).
type TicketReviewState struct {
	Needed      bool
	Review      *cstore.TicketReview
	Seal        *string
	Payload     *string
	Failed      bool
	Labelled    bool
	Unapplied   bool
	Questions   []string
	AwaitsModel bool
}

// Children is the progress of a split: how many of its subtasks finished, of how many.
type Children struct {
	Finished int
	Total    int
}

// disputedScenarios are the scenario problems a change run waits on because its planning reported them.
func disputedScenarios(run *cstore.RunsClass) (cstore.RunPlanReview, bool) {
	if run == nil || run.Status != cstore.AwaitingUser || run.Phase == nil || *run.Phase != cstore.RunPhasePlanning {
		return cstore.RunPlanReview{}, false
	}
	review, ok := run.PlanReview.Get()
	return review, ok && len(review.Problems) > 0
}

// latestRequest is the request created last; of several created at once, the first given.
func latestRequest(requests []*cstore.WorkRequest) *cstore.WorkRequest {
	var latest *cstore.WorkRequest
	for _, request := range requests {
		if latest == nil || request.CreatedAt > latest.CreatedAt {
			latest = request
		}
	}
	return latest
}

func stagePointer(stage Stage) *Stage { return &stage }

func number(value float64) string { return jsjson.FormatNumber(value) }

// ViewTicket is what the ticket shows for a logical request: the stage to transition to, the comment's lines and
// the review marks. Only fixed Milo text, provider PR links, tiers, counts and the ticket review's items,
// scenarios and questions (redacted model output, bounded) appear; never request text, other model output,
// reasoning or errors. A held request has no stage, also with an open or merged pull request, so Milo never moves
// a ticket a person moved out of the work states; its comment shows the hold. A ticket request shows where its
// review stands: waiting while its content has no verdict, failed when it ended without one, and the verdict once
// there is one; a pass moves the ticket to `ticketReviewed` until its code work starts, and a failure moves it
// nowhere. While the content is reviewed again because a person took Milo's label off, the ticket moves nowhere
// and shows that its work waits, its pull request with it. An edit Milo recorded but does not use while its label
// is on is said to be so, with how to have it reviewed: taking the label off. While the project's baseline awaits
// an administrator's adoption (see BaselineAwaitsAdoption), a request whose analysis, decision, code work or
// merge waits on it says so, and a ticket whose review waits for the project's business model says what its
// owners must do (see AwaitsModel). Nil when there is nothing to show: no request, or a received request that is no
// ticket request and has no work yet.
func ViewTicket(requests []*cstore.WorkRequest, runs []*cstore.RunsClass, pulls []*cstore.PullsClass, children *Children,
	state TicketReviewState, awaitsAdoption bool) *TicketView {
	request := latestRequest(requests)
	if request == nil {
		return nil
	}
	ids := map[string]bool{}
	for _, item := range requests {
		ids[item.ID] = true
	}
	var own []*cstore.RunsClass
	for _, run := range runs {
		if run.RequestID != nil && ids[*run.RequestID] && run.Benchmark == nil && run.PullTask == nil {
			own = append(own, run)
		}
	}
	slices.SortStableFunc(own, func(a, b *cstore.RunsClass) int { return cmp.Compare(b.UpdatedAt, a.UpdatedAt) })
	// The latest revision's own pull request, else one an earlier revision left open; a pull request that
	// ended before this revision belongs to the earlier cycle.
	latestRuns, runIDs := map[string]bool{}, map[string]bool{}
	for _, run := range own {
		runIDs[run.ID] = true
		if *run.RequestID == request.ID {
			latestRuns[run.ID] = true
		}
	}
	recent := func(keep func(*cstore.PullsClass) bool) *cstore.PullsClass {
		var found *cstore.PullsClass
		for _, pull := range pulls {
			if keep(pull) && (found == nil || pull.UpdatedAt > found.UpdatedAt) {
				found = pull
			}
		}
		return found
	}
	pull := recent(func(item *cstore.PullsClass) bool { return latestRuns[item.RunID] })
	if pull == nil {
		pull = recent(func(item *cstore.PullsClass) bool {
			return runIDs[item.RunID] && (item.Remote.State == cstore.Open || item.UpdatedAt >= request.CreatedAt)
		})
	}
	lines := []string{}
	pullLine := func(value *cstore.PullsClass) {
		lines = append(lines, "- PR: "+value.Remote.URL)
		if judgment, ok := value.TierJudgment.Get(); ok && value.Remote.State == cstore.Open {
			merge, known := mergeText[value.MergeState]
			if !known {
				merge = string(value.MergeState)
			}
			lines = append(lines, "- 리뷰 등급 "+string(judgment.Tier)+" · 필요 승인 "+number(judgment.RequiredApprovals)+"명 · "+merge)
		}
	}
	reviewed := state.Needed
	var verdict *cstore.TicketReview
	if reviewed {
		verdict = state.Review
	}
	passed := verdict != nil && verdict.Status == cstore.TicketTicketReviewStatusPassed
	// A person took Milo's confirmed label off: the earlier revisions wait while the current content is reviewed.
	reviewing := reviewed && slices.ContainsFunc(requests, func(item *cstore.WorkRequest) bool {
		hold, ok := item.Hold.Get()
		return ok && hold.Reason == cstore.WorkRequestHoldReasonReview && item.State != cstore.WorkRequestStateCancelled
	})
	findRun := func(keep func(*cstore.RunsClass) bool) *cstore.RunsClass {
		if index := slices.IndexFunc(own, keep); index >= 0 {
			return own[index]
		}
		return nil
	}
	stage := stagePointer(cstore.TicketStatusRecordStageStarted)
	// Whether the request's next step needs the project's current baseline.
	needsBaseline := false
	_, holding := request.Hold.Get()
	cancelled := request.State == cstore.WorkRequestStateCancelled
	switch {
	case holding && !cancelled:
		// A person moved the ticket out of the work states, or it is gone: Milo moves it nowhere while the hold
		// lasts, whatever its pull request shows, and the stage it reached is written once the ticket is back.
		stage = nil
		lines = append(lines, "- 단계: 티켓이 작업 상태 밖에 있어 보류 중입니다. 돌아오면 이어서 진행합니다.")
		if pull != nil {
			pullLine(pull)
			if pull.Remote.State == cstore.Open {
				lines = append(lines, "- 보류 중에는 Milo가 PR을 병합·통합하거나 CI를 다시 실행·수정하지 않습니다. 사람은 직접 병합할 수 있습니다.")
			}
		}
	case reviewing && !cancelled:
		stage = nil
		reviewRun := findRun(func(run *cstore.RunsClass) bool { return *run.RequestID == request.ID && activeRun(run) })
		switch {
		case verdict != nil && verdict.Status == cstore.TicketTicketReviewStatusFailed:
			lines = append(lines, "- 단계: 티켓 리뷰 · 보완 필요. 티켓 본문을 고치면 다시 리뷰합니다.")
		case reviewRun != nil && reviewRun.Kind == cstore.RunKindAnalysis:
			lines = append(lines, "- 단계: 리뷰됨 라벨이 떼어져 티켓을 다시 리뷰하는 중입니다.")
		default:
			lines = append(lines, "- 단계: 리뷰됨 라벨이 떼어져 작업을 멈추고 티켓을 다시 리뷰합니다.")
		}
		if pull != nil {
			pullLine(pull)
			if pull.Remote.State == cstore.Open {
				lines = append(lines, "- 다시 리뷰가 통과할 때까지 Milo는 이 PR에 게시하거나 병합·통합하지 않습니다. 사람은 직접 병합할 수 있습니다.")
			}
		}
	case pull != nil && pull.Remote.State == cstore.RemotePullStateMerged:
		stage = stagePointer(cstore.TicketStatusRecordStageDone)
		lines = append(lines, "- 단계: 병합 완료")
		pullLine(pull)
	case request.State == cstore.WorkRequestStateNoChange && pull != nil && pull.Remote.State == cstore.Open && !latestRuns[pull.RunID]:
		// The latest content needs no change: the pull request an earlier revision opened is left to people.
		stage = nil
		lines = append(lines, "- 단계: 코드 변경이 필요 없다고 판단했습니다.")
		pullLine(pull)
		lines = append(lines, "- 이전 작업의 PR은 사람에게 남깁니다. Milo는 이 PR을 병합·통합하거나 고치지 않습니다.")
	case pull != nil && pull.Remote.State == cstore.Open:
		stage = stagePointer(cstore.TicketStatusRecordStageReview)
		needsBaseline = true
		if pull.Remote.Draft {
			lines = append(lines, "- 단계: 초안 PR · 사람 확인 필요")
		} else {
			lines = append(lines, "- 단계: PR 리뷰 중")
		}
		pullLine(pull)
	case cancelled:
		stage = nil
		lines = append(lines, "- 단계: 요청이 취소되었습니다.")
	case request.State == cstore.WorkRequestStateNoChange:
		stage = nil
		lines = append(lines, "- 단계: 코드 변경이 필요 없다고 판단했습니다.")
	case request.State == cstore.Split || request.State == cstore.WorkRequestStateDone:
		if request.State == cstore.WorkRequestStateDone {
			stage = stagePointer(cstore.TicketStatusRecordStageDone)
			lines = append(lines, "- 단계: 모든 하위 작업이 끝났습니다.")
		} else {
			finished, total := 0, 0
			if children != nil {
				finished, total = children.Finished, children.Total
			}
			lines = append(lines, "- 단계: 하위 작업 진행 중 ("+strconv.Itoa(finished)+"/"+strconv.Itoa(total)+" 끝남)")
		}
	case request.State == cstore.NeedsClarification:
		// A ticket request is answered only by editing the ticket.
		switch {
		case !reviewed:
			lines = append(lines, "- 단계: 추가 확인 답변을 기다립니다.")
		case passed:
			// A later analysis of the passed content asks: its questions are the ticket's review questions, and
			// the passed review stays as it is. While Milo's label is on, an edit is reviewed only once it is
			// taken off.
			if state.Labelled {
				lines = append(lines, "- 단계: 추가 확인이 필요합니다. 티켓 본문을 고친 뒤 리뷰됨 라벨을 떼면 다시 리뷰합니다.")
			} else {
				lines = append(lines, "- 단계: 추가 확인이 필요합니다. 티켓 본문을 고치면 다시 리뷰합니다.")
			}
			for _, question := range state.Questions[:min(len(state.Questions), ticket.QuestionsMax)] {
				lines = append(lines, "- 질문: "+ticket.ReviewText(question))
			}
			if len(state.Questions) > ticket.QuestionsMax {
				lines = append(lines, "- 나머지 질문 "+strconv.Itoa(len(state.Questions)-ticket.QuestionsMax)+"개는 생략했습니다.")
			}
		default:
			stage = nil
			lines = append(lines, "- 단계: 티켓 리뷰 · 보완 필요. 티켓 본문을 고치면 다시 리뷰합니다.")
		}
	case request.State == cstore.NeedsDecision:
		needsBaseline = true
		disputed := findRun(func(run *cstore.RunsClass) bool {
			return *run.RequestID == request.ID && run.Kind == cstore.RunKindChange
		})
		if review, ok := disputedScenarios(disputed); ok {
			// Only the ticket changes a scenario, so its requester is told why it was returned and what to do.
			if state.Labelled {
				lines = append(lines, "- 단계: 계획 단계에서 티켓의 시나리오를 실행할 수 없다고 판단했습니다. 티켓 본문을 고친 뒤 리뷰됨 라벨을 떼면 다시 리뷰합니다.")
			} else {
				lines = append(lines, "- 단계: 계획 단계에서 티켓의 시나리오를 실행할 수 없다고 판단했습니다. 티켓 본문을 고치면 다시 리뷰합니다.")
			}
			for _, problem := range review.Problems[:min(len(review.Problems), ticket.QuestionsMax)] {
				lines = append(lines, "- 이유: "+ticket.ReviewText(problem.Reason))
			}
			if len(review.Problems) > ticket.QuestionsMax {
				lines = append(lines, "- 나머지 이유 "+strconv.Itoa(len(review.Problems)-ticket.QuestionsMax)+"개는 생략했습니다.")
			}
		} else {
			lines = append(lines, "- 단계: ADR 결정 확인을 기다립니다.")
		}
	default:
		needsBaseline = true
		active := findRun(activeRun)
		change := findRun(func(run *cstore.RunsClass) bool { return run.Kind == cstore.RunKindChange })
		switch {
		case active != nil && active.Kind == cstore.RunKindChange:
			if active.Status == cstore.AwaitingUser {
				lines = append(lines, "- 단계: 코드 수정 · 사용자 확인 대기")
			} else {
				lines = append(lines, "- 단계: 코드 수정 중 ("+strconv.Itoa(len(active.Attempts)+1)+"회차)")
			}
		case reviewed && verdict == nil:
			// Until its content has a verdict the ticket waits for its review, which its analysis is.
			stage = nil
			switch {
			case active != nil && active.Kind == cstore.RunKindAnalysis:
				lines = append(lines, "- 단계: 티켓 리뷰 대기 · 리뷰 진행 중")
			case state.Failed:
				lines = append(lines, "- 단계: 티켓 리뷰 실패. 리뷰를 더 시도하지 않습니다.")
			default:
				lines = append(lines, "- 단계: 티켓 리뷰 대기")
				if state.AwaitsModel {
					lines = append(lines, AwaitingModelNotice)
				}
			}
		case active != nil:
			text, known := kindText[active.Kind]
			if !known {
				text = "작업 중"
			}
			lines = append(lines, "- 단계: "+text)
		case change != nil && (change.Status == cstore.RunStatusFailed || change.Status == cstore.RunStatusCancelled || change.Status == cstore.RunStatusUnknown):
			lines = append(lines, "- 단계: 실행이 중단되었습니다. 재개가 필요합니다.")
		case request.State == cstore.Received && !reviewed:
			return nil
		case request.State == cstore.Ready:
			lines = append(lines, "- 단계: 코드 수정 대기")
		default:
			lines = append(lines, "- 단계: 요청 분석 대기")
		}
	}
	// A passed ticket shows as reviewed until its code work starts.
	if stage != nil && *stage == cstore.TicketStatusRecordStageStarted && passed &&
		!slices.ContainsFunc(own, func(run *cstore.RunsClass) bool { return run.Kind == cstore.RunKindChange }) {
		stage = stagePointer(cstore.TicketReviewed)
	}
	if awaitsAdoption && needsBaseline {
		lines = append(lines, AwaitingBaselineNotice)
	}
	if state.Unapplied && passed {
		lines = append(lines, UnappliedEditNotice)
	}
	if children != nil && children.Total != 0 && request.State != cstore.Split && request.State != cstore.WorkRequestStateDone {
		lines = append(lines, "- 하위 작업: "+strconv.Itoa(children.Finished)+"/"+strconv.Itoa(children.Total)+" 끝남")
	}
	view := &TicketView{Stage: stage, Lines: lines}
	if verdict != nil {
		shown := ticket.ShownOf(verdict)
		view.Lines = append(append(view.Lines, "", "**티켓 리뷰**"), ticket.ReviewLines(shown)...)
		// A verdict recovered from the ticket's own section is what the ticket shows already; nothing is written.
		if state.Seal != nil && *state.Seal != "" && verdict.Basis != cstore.TicketReviewBasisTicket {
			view.TicketReview = &ViewedReview{Digest: verdict.Digest, Status: verdict.Status,
				Section: ticket.Section(shown, *state.Seal, state.Payload), LabelConfirmed: LabelledPass(verdict)}
		}
	}
	return view
}

// TicketBody is the status comment Milo keeps on the ticket for the view, its marker last.
func TicketBody(view *TicketView) string {
	return strings.Join(append(append([]string{"**Milo 진행 상황**"}, view.Lines...), "", TicketMarker), "\n")
}

// reviewMarks are the review marks a write still has to make: the section (nil for none) and the label
// (`add`, `remove` or nil).
type reviewMarks struct {
	digest  string
	status  cstore.TicketTicketReviewStatus
	section *string
	label   *string
}

// ticketReviewMarks are the review marks a write still has to make for the view: the section when what the
// ticket's body shows of it changed, and the label for a pass whose label Milo has not confirmed yet — a refused
// or unclear write is written again — or for taking off the one it put on once a later content failed. A section
// is not written again, so one a person removed stays removed; a label a person took off returns only with a
// later pass, of the review its removal started. Nil when there is none to make.
func ticketReviewMarks(view *TicketView, record *cstore.TicketStatusRecord, capabilities events.Capabilities) *reviewMarks {
	review := view.TicketReview
	if review == nil || !capabilities.TicketReviewSection {
		return nil
	}
	var shown *cstore.TicketStatusRecordTicketReview
	if record != nil {
		if value, ok := record.TicketReview.Get(); ok {
			shown = &value
		}
	}
	section := &review.Section
	if shown != nil && shown.Section != nil && *shown.Section == platform.Hash(review.Section) {
		section = nil
	}
	var label *string
	switch {
	case !capabilities.TicketReviewLabel:
	case review.Status == cstore.TicketTicketReviewStatusPassed:
		if !review.LabelConfirmed {
			label = new("add")
		}
	case shown != nil && shown.Labeled:
		label = new("remove")
	}
	if section == nil && label == nil {
		return nil
	}
	return &reviewMarks{digest: review.Digest, status: review.Status, section: section, label: label}
}

// editedSince reports whether the ticket's newest content is an edit recorded but not used, other than the
// reviewed content digest.
func editedSince(group []*cstore.WorkRequest, digest string) bool {
	var edits []*cstore.WorkRequest
	for _, request := range group {
		if isTrue(request.Unapplied) {
			edits = append(edits, request)
		}
	}
	edit := latestRequest(edits)
	return edit != nil && TicketReviewDigest(TicketReviewContent(edit)) != digest
}

// TicketWriteBack reflects each ticket-sourced request's progress on its source ticket: one status comment kept
// current and forward-only stage transitions. Writes are best effort and never change the work they describe.
type TicketWriteBack struct {
	ctx *platform.Context
	mu  sync.Mutex
	// visited is when this process last began writing back each project's tickets.
	visited map[string]int64
}

// NewTicketWriteBack is the write-back of the context's tickets.
func NewTicketWriteBack(c *platform.Context) *TicketWriteBack {
	return &TicketWriteBack{ctx: c, visited: map[string]int64{}}
}

// TicketStatusID is the id of the status record of the ticket of a logical request.
func TicketStatusID(logicalKey string) string {
	return platform.Hash(jsjson.Obj("ticket", logicalKey))[:32]
}

// Unbounded is the bound of a reconciliation that may start every ticket's write.
var Unbounded = math.Inf(1)

// ReconcileAll writes back every active project's tickets, starting no ticket's write at or after until (in
// milliseconds since the epoch; Unbounded for none): the projects visited longest ago come first, and a ticket
// already current needs no write, so what a bounded pass leaves is written by the next. A project's failure is
// its tickets' own; the next pass tries again.
func (w *TicketWriteBack) ReconcileAll(ctx context.Context, until float64) error {
	listed, err := listStored[cstore.Project](ctx, w.ctx, "projects", nil)
	if err != nil {
		return err
	}
	projects := values(listed)
	w.mu.Lock()
	last := func(id string) int64 {
		if at, ok := w.visited[id]; ok {
			return at
		}
		return -(1<<53 - 1)
	}
	slices.SortStableFunc(projects, func(a, b *cstore.Project) int { return cmp.Compare(last(a.ID), last(b.ID)) })
	w.mu.Unlock()
	for _, project := range projects {
		if float64(w.ctx.Now()) >= until {
			break
		}
		if project.Status != cstore.ProjectStatusActive {
			continue
		}
		w.mu.Lock()
		w.visited[project.ID] = w.ctx.Now()
		w.mu.Unlock()
		// Each ticket keeps its own error; the next pass tries again.
		_ = w.Reconcile(ctx, project.ID, until)
	}
	return nil
}

// Reconcile writes back the project's tickets, starting no ticket's write at or after until (Unbounded for
// none). Nothing is written when the factory definition turns write-back off, and only on enabled connections
// that keep it on, of trackers that take it, whose credential's write permission is confirmed (asked again after
// a while). A ticket shows the revision its work goes by; an edit recorded while Milo's label gated it is only
// said to be there.
func (w *TicketWriteBack) Reconcile(ctx context.Context, projectID string, until float64) error {
	c := w.ctx
	project, err := requireStored[cstore.Project](ctx, c, "projects", projectID)
	if err != nil {
		return err
	}
	profile, err := requireStored[cstore.Profile](ctx, c, "profiles", project.value.ProfileID)
	if err != nil {
		return err
	}
	settings := tracker(profile.value)
	if settings != nil && settings.WriteBack != nil && !*settings.WriteBack {
		return nil
	}
	listed, err := listValues[cstore.EventConnection](ctx, c, "eventConnections", projectID)
	if err != nil {
		return err
	}
	var connections []*cstore.EventConnection
	for _, connection := range listed {
		if connection.Enabled && (connection.WriteBack == nil || *connection.WriteBack) && capabilities(c, string(connection.Provider)).WriteBack {
			connections = append(connections, connection)
		}
	}
	if len(connections) == 0 {
		return nil
	}
	requests, err := listValues[cstore.WorkRequest](ctx, c, "requests", projectID)
	if err != nil {
		return err
	}
	runs, err := listValues[cstore.RunsClass](ctx, c, "runs", projectID)
	if err != nil {
		return err
	}
	pulls, err := listValues[cstore.PullsClass](ctx, c, "pulls", projectID)
	if err != nil {
		return err
	}
	var baseline *cstore.Baseline
	if id := project.value.BaselineID; id != nil && *id != "" {
		found, err := getStored[cstore.Baseline](ctx, c, "baselines", *id)
		if err != nil {
			return err
		}
		if found != nil {
			baseline = found.value
		}
	}
	awaitsAdoption := BaselineAwaitsAdoption(baseline, runs)
	awaitsModel, err := AwaitsModel(ctx, c, project.value, baseline, runs)
	if err != nil {
		return err
	}
	redact, err := c.Store.Redactor(ctx, projectID)
	if err != nil {
		return err
	}
	all := make([]cstore.WorkRequest, len(requests))
	for i, request := range requests {
		all[i] = *request
	}
	for _, listed := range connections {
		connection, err := w.access(ctx, listed)
		if err != nil {
			return err
		}
		if access, ok := connection.WriteAccess.Get(); !ok || access.State != cstore.EventConnectionWriteAccessStateConfirmed {
			continue
		}
		for _, entry := range ticketsdomain.TicketGroups(*connection, all) {
			logicalKey := ticketsdomain.TicketKey(connection.ID, entry.ObjectID)
			members := make([]*cstore.WorkRequest, len(entry.Requests))
			for i := range entry.Requests {
				members[i] = &entry.Requests[i]
			}
			// The ticket shows the revision its work goes by: an edit recorded while Milo's label gated the
			// ticket is only said to be there.
			var group []*cstore.WorkRequest
			for _, request := range members {
				if !isTrue(request.Unapplied) {
					group = append(group, request)
				}
			}
			// The progress of the latest revision's split: earlier revisions' subtasks were carried over to it,
			// started afresh as new revisions, or stopped with the split they belonged to. Each subtask counts by
			// its latest revision.
			latest := WorkRevision(members)
			if latest == nil {
				continue
			}
			var children []*cstore.WorkRequest
			for _, request := range requests {
				origin, _ := request.Origin.Get()
				parent, _ := request.ParentID.Get()
				if origin == cstore.Subtask && parent == latest.ID && !slices.ContainsFunc(requests, func(item *cstore.WorkRequest) bool {
					return item.PredecessorID != nil && *item.PredecessorID == request.ID
				}) {
					children = append(children, request)
				}
			}
			needed := NeedsTicketReview(c, latest)
			var review *cstore.TicketReview
			if needed {
				if review, err = TicketReviewOf(ctx, c, latest); err != nil {
					return err
				}
			}
			var payload, seal *string
			if review != nil {
				payload = ticket.Payload(ticket.ShownOf(review))
				value := TicketReviewSeal(c, TicketReviewSealed{Digest: review.Digest, Status: review.Status, Payload: payload,
					ConnectionID: connection.ID, ObjectID: entry.ObjectID, ProjectID: projectID})
				seal = &value
			}
			failed := false
			if needed && review == nil {
				if failed, err = reviewEnded(runs, latest, project.value, baseline, c.Now()); err != nil {
					return err
				}
			}
			var progress *Children
			if len(children) > 0 {
				progress = &Children{Total: len(children)}
				for _, child := range children {
					if requestshandler.RequestFinished(child, runs, pulls) {
						progress.Finished++
					}
				}
			}
			questions := []string{}
			if review != nil && review.Status == cstore.TicketTicketReviewStatusPassed && latest.State == cstore.NeedsClarification &&
				latest.Analysis != nil {
				for _, question := range latest.Analysis.Uncertainties {
					// Milo's own causes are no question for the requester (see ticket.MiloCause).
					if _, own := ticket.MiloCause(question); !own {
						questions = append(questions, redact(question))
					}
				}
			}
			view := ViewTicket(group, runs, pulls, progress, TicketReviewState{Needed: needed, Review: review, Seal: seal,
				Payload: payload, Failed: failed, Labelled: LabelledPass(review),
				Unapplied: review != nil && editedSince(members, review.Digest), Questions: questions, AwaitsModel: awaitsModel}, awaitsAdoption)
			if view == nil {
				continue
			}
			if float64(c.Now()) >= until {
				return nil
			}
			// The failure is recorded on the ticket status.
			_ = w.write(ctx, connection, logicalKey, group, view, profile.value)
		}
	}
	return nil
}

// reviewEnded reports whether a ticket request without a verdict ended when its latest analysis failed for
// good: one the loop analyses again — on the current baseline, or after a model failure, a stopped session, a
// malformed answer or an unrecorded verdict while the request's limits last — still waits.
func reviewEnded(runs []*cstore.RunsClass, latest *cstore.WorkRequest, project *cstore.Project, baseline *cstore.Baseline, now int64) (bool, error) {
	var analysis *cstore.RunsClass
	for _, run := range runs {
		if run.Kind == cstore.RunKindAnalysis && run.RequestID != nil && *run.RequestID == latest.ID &&
			(analysis == nil || run.CreatedAt > analysis.CreatedAt) {
			analysis = run
		}
	}
	if analysis == nil || analysis.Status != cstore.RunStatusFailed || requestshandler.OutdatedAnalysis(analysis, project.BaselineID, baseline) {
		return false, nil
	}
	if !requestshandler.RetriedReview(analysis) {
		return true, nil
	}
	activeMS, rounds, err := budget.Usage(runs, analysis, float64(now))
	if err != nil {
		return false, err
	}
	limits := budget.RunBudget(analysis).Limits
	return activeMS >= limits.ActiveMS || rounds >= limits.Rounds || budget.TokensReached(runs, analysis), nil
}

// sending records the provider state a transition of the stage is about to be sent towards, so the ticket read
// back there is Milo's own write however late the attempt lands or whatever happened to its answer. Bounded: the
// latest few targets of the stage's attempts are kept.
func (w *TicketWriteBack) sending(ctx context.Context, id string, stage Stage, state string) error {
	target := js.PrefixUTF16(state, targetMax)
	return w.ctx.Store.Atomic(ctx, func(ctx context.Context) error {
		persisted, err := getStored[cstore.TicketStatusRecord](ctx, w.ctx, "ticketStatuses", id)
		if err != nil || persisted == nil {
			return err
		}
		writing, ok := persisted.value.Writing.Get()
		if !ok || writing.Stage != stage || slices.Contains(writing.Targets, target) {
			return nil
		}
		object, _ := persisted.object.Object("writing")
		targets := []any{}
		if listed, ok := object.Get("targets"); ok {
			targets, _ = listed.([]any)
		}
		targets = append(slices.Clone(targets), target)
		targets = targets[max(0, len(targets)-targetsMax):]
		next := persisted.object.Clone().Set("writing", object.Clone().Set("targets", targets))
		_, err = w.ctx.Store.Put(ctx, "ticketStatuses", jsjson.MustStringify(next), int64(persisted.value.Revision))
		return err
	})
}

// access confirms the credential may write, again after a while: credentials and grants change. The answer is
// recorded with the connection, which it answers as stored.
func (w *TicketWriteBack) access(ctx context.Context, connection *cstore.EventConnection) (*cstore.EventConnection, error) {
	c := w.ctx
	if known, ok := connection.WriteAccess.Get(); ok && known.CheckedAt > float64(c.Now())-accessRecheckMS[known.State] {
		return connection, nil
	}
	credential, err := c.Store.Secret(ctx, connection.ProjectID, connection.CredentialID)
	if err != nil {
		return nil, err
	}
	observed, err := c.Events.TicketAccess(ctx, *connection, platform.SourceCredential(credential))
	if err != nil {
		return nil, err
	}
	var result *cstore.EventConnection
	err = c.Store.Atomic(ctx, func(ctx context.Context) error {
		current, err := requireStored[cstore.EventConnection](ctx, c, "eventConnections", connection.ID)
		if err != nil {
			return err
		}
		written, err := putStored[cstore.EventConnection](ctx, c, "eventConnections", current.object.Clone().
			Set("writeAccess", jsjson.Obj("state", observed.State, "reason", orNull(observed.Reason), "checkedAt", c.Now())).
			Set("updatedAt", c.Now()), current.value.Revision)
		result = written.value
		return err
	})
	return result, err
}

// write writes the ticket of the logical key as the view shows it, from its record as stored now. One
// write-back writes a ticket at a time, across processes: it takes the ticket by a conditional write on the record
// it worked the write out from before anything is sent, and records the outcome only while it still holds the
// ticket. A ticket another write-back holds, or whose record changed meanwhile, is left to that writer and written
// again from the record it leaves, so a late or concurrent write never adds a second Milo comment or moves a
// ticket backwards.
func (w *TicketWriteBack) write(ctx context.Context, connection *cstore.EventConnection, logicalKey string, group []*cstore.WorkRequest,
	view *TicketView, profile *cstore.Profile) error {
	c := w.ctx
	id := TicketStatusID(logicalKey)
	found, err := getStored[cstore.TicketStatusRecord](ctx, c, "ticketStatuses", id)
	if err != nil {
		return err
	}
	var storedRecord *cstore.TicketStatusRecord
	storedRevision := 0.0
	if found != nil {
		storedRecord, storedRevision = found.value, found.value.Revision
	}
	if held(storedRecord, c.Now()) {
		return nil
	}
	latest := latestRequest(group)
	// A ticket reopened with a new revision after Milo completed it starts a new cycle of stages.
	record := storedRecord
	if record != nil && record.Stage != nil && *record.Stage == cstore.TicketStatusRecordStageDone && record.RequestID != latest.ID {
		copied := *record
		copied.Stage, copied.Transitions = nil, cstore.TicketStatusRecordTransitions{}
		record = &copied
	}
	body := TicketBody(view)
	digest := platform.Hash(body)
	declared := capabilities(c, string(connection.Provider))
	states := cstore.ProfileFactoryTrackerStates{}
	if settings := tracker(profile); settings != nil && settings.States != nil {
		states = *settings.States
	}
	// Forward only: Milo transitions when its stage advances and never re-asserts or reverts a stage. A passed
	// review shows by Milo's label where the tracker takes one, and otherwise only by a state mapped to it.
	var stage *Stage
	if view.Stage != nil {
		reached := 0.0
		if record != nil && record.Stage != nil {
			reached = stageOrder[*record.Stage]
		}
		if stageOrder[*view.Stage] > reached {
			stage = view.Stage
		}
	}
	if stage != nil && *stage == cstore.TicketReviewed && (declared.TicketReviewLabel || states.TicketReviewed == nil || *states.TicketReviewed == "") {
		stage = nil
	}
	marks := ticketReviewMarks(view, record, declared)
	if record != nil && record.Digest != nil && *record.Digest == digest && stage == nil && marks == nil {
		return nil
	}
	if record != nil && record.LastError != nil && *record.LastError != "" && record.AttemptedAt > float64(c.Now()-retryMS) {
		return nil
	}
	credential, err := c.Store.Secret(ctx, connection.ProjectID, connection.CredentialID)
	if err != nil {
		return err
	}
	initial := func() (*jsjson.Object, error) {
		entity, err := c.Entity(connection.ProjectID, id)
		if err != nil {
			return nil, err
		}
		return entity.Object().Set("connectionId", connection.ID).Set("objectId", latest.Source.ObjectID).
			Set("logicalKey", logicalKey).Set("requestId", latest.ID).Set("commentId", nil).Set("digest", nil).
			Set("stage", nil).Set("transitions", jsjson.NewObject()).Set("lastError", nil).Set("attemptedAt", 0), nil
	}
	// The ticket is taken for this write on the record it was worked out from; one another write-back holds, or
	// that changed since it was read, is left as it is. A transition is recorded with it, before it is sent, so
	// a refresh that reads the ticket meanwhile does not take Milo's own state change for a person's. A retry of
	// the same stage keeps the first attempt's time: the refresh waits a bounded while after that attempt,
	// however often the write keeps failing.
	writer, err := platform.RandomUUID()
	if err != nil {
		return err
	}
	earlier := false
	taken := false
	err = c.Store.Atomic(ctx, func(ctx context.Context) error {
		taken, earlier = false, false
		persisted, err := getStored[cstore.TicketStatusRecord](ctx, c, "ticketStatuses", id)
		if err != nil {
			return err
		}
		revision := 0.0
		var current *cstore.TicketStatusRecord
		if persisted != nil {
			current, revision = persisted.value, persisted.value.Revision
		}
		if revision != storedRevision || held(current, c.Now()) {
			return nil
		}
		var intent *jsjson.Object
		var writing any
		if persisted != nil {
			intent = persisted.object.Clone()
			if value, ok := current.Writing.Get(); ok && stage != nil && value.Stage == *stage {
				earlier = true
				writing, _ = persisted.object.Get("writing")
			}
		} else if intent, err = initial(); err != nil {
			return err
		}
		intent.Set("writer", jsjson.Obj("id", writer, "at", c.Now()))
		if stage != nil {
			if !earlier {
				writing = jsjson.Obj("stage", string(*stage), "at", c.Now())
			}
			intent.Set("writing", writing)
		}
		if _, err := c.Store.Put(ctx, "ticketStatuses", jsjson.MustStringify(intent), int64(revision)); err != nil {
			return err
		}
		taken = true
		return nil
	})
	if err != nil || !taken {
		return err
	}
	var commentID *string
	if record != nil {
		commentID = record.CommentID
	}
	var sending events.TicketTransitionSending
	if stage != nil {
		sending = func(ctx context.Context, state string) error { return w.sending(ctx, id, *stage, state) }
	}
	result, writeErr := c.Events.TicketWrite(ctx, *connection, platform.SourceCredential(credential), events.TicketWrite{
		ObjectID: latest.Source.ObjectID, URL: latest.Source.URL, CommentID: commentID, Body: body, Marker: TicketMarker,
		Stage: stage, States: states}, sending)
	var failure *string
	if writeErr != nil {
		failure = new(failureCode(writeErr))
	}
	// Whether the review marks were written, and if not, why: the ticket's content moved on, or a failure.
	marked := ""
	var markError *string
	if writeErr == nil && marks != nil {
		// The body is written only while the ticket, read right before, still holds the reviewed content.
		outcome, err := func() (events.TicketReviewWriteResult, error) {
			redact, err := c.Store.Redactor(ctx, connection.ProjectID)
			if err != nil {
				return events.TicketReviewWriteResult{}, err
			}
			return c.Events.TicketReview(ctx, *connection, platform.SourceCredential(credential), events.TicketReviewWrite{
				ObjectID: latest.Source.ObjectID, URL: latest.Source.URL, Section: marks.section, Label: marks.label,
				Unchanged: func(_ context.Context, title, text string) (bool, error) {
					return TicketReviewDigest(redact(title), redact(ticket.WithoutSection(text))) == marks.digest, nil
				}})
		}()
		if err != nil {
			markError = new(failureCode(err))
		} else {
			marked = outcome.Outcome
		}
	}
	return c.Store.Atomic(ctx, func(ctx context.Context) error {
		persisted, err := getStored[cstore.TicketStatusRecord](ctx, c, "ticketStatuses", id)
		if err != nil {
			return err
		}
		// A write that outlived its hold on the ticket leaves the record to the write-back that took it over.
		if persisted == nil {
			return nil
		}
		if holder, ok := persisted.value.Writer.Get(); !ok || holder.ID != writer {
			return nil
		}
		// The label of this pass is on the ticket: from now on it gates the ticket, and its absence on a later
		// read is a person taking it off.
		if marks != nil && marks.label != nil && *marks.label == "add" && marked == "written" {
			review, err := getStored[cstore.TicketReview](ctx, c, "ticketReviews", TicketReviewID(logicalKey, marks.digest))
			if err != nil {
				return err
			}
			if review != nil && review.value.Status == cstore.TicketTicketReviewStatusPassed && !truthy(review.value.WithdrawnAt) &&
				!truthy(review.value.LabelConfirmedAt) {
				if _, err := c.Store.Put(ctx, "ticketReviews", jsjson.MustStringify(review.object.Clone().
					Set("labelConfirmedAt", c.Now()).Set("updatedAt", c.Now())), int64(review.value.Revision)); err != nil {
					return err
				}
			}
		}
		base := persisted.object.Clone()
		if record != nil && record.Stage == nil && persisted.value.Stage != nil && *persisted.value.Stage == cstore.TicketStatusRecordStageDone {
			base.Set("stage", nil).Set("transitions", jsjson.NewObject())
		}
		// The outcome ends this write's hold on the ticket.
		base.Set("writer", nil)
		// The provider state Milo moved the ticket to. A tracker that shows progress by labels (GitHub) changes
		// its state only by closing; elsewhere a connector that does not report it moved to the configured name.
		var written any = jsjson.Undefined{}
		if writeErr == nil && stage != nil && result.Transitioned {
			switch {
			case result.State.Present:
				written = nil
				if value, ok := result.State.Get(); ok {
					written = value
				}
			case declared.LabelProgress:
				if *stage == cstore.TicketStatusRecordStageDone {
					written = "closed"
				}
			default:
				if name := stageName(&states, *stage); name != nil {
					written = *name
				}
			}
		}
		next := base.Set("requestId", latest.ID)
		if marks != nil && marked == "written" {
			var shown *cstore.TicketStatusRecordTicketReview
			if value, ok := persisted.value.TicketReview.Get(); ok {
				shown = &value
			}
			var section any
			if marks.section != nil {
				section = platform.Hash(*marks.section)
			} else if shown != nil {
				section = orNull(shown.Section)
			}
			labeled := shown != nil && shown.Labeled
			if marks.label != nil {
				labeled = *marks.label == "add"
			}
			next.Set("ticketReview", jsjson.Obj("digest", marks.digest, "status", string(marks.status), "section", section, "labeled", labeled))
		}
		if writeErr == nil {
			if stage != nil {
				next.Set("writing", nil)
			}
			next.Set("commentId", result.CommentID).Set("digest", digest)
			if stage != nil {
				transitions, _ := base.Object("transitions")
				if transitions == nil {
					transitions = jsjson.NewObject()
				}
				next.Set("stage", string(*stage)).Set("transitions", transitions.Clone().Set(string(*stage), c.Now()))
			}
			if _, undefined := written.(jsjson.Undefined); !undefined {
				next.Set("writtenState", written)
			}
			// Marks the ticket's moved content kept from being written wait like a failed write, and are worked
			// out again from the revision that content becomes.
			var lastError any
			switch {
			case markError != nil:
				lastError = *markError
			case marks != nil && marked != "written":
				lastError = string(domain.Conflict)
			}
			next.Set("lastError", lastError)
		} else {
			next.Set("lastError", *failure)
			// A write the provider refused outright left the ticket where it was. Only an unclear answer, to this
			// attempt or to an earlier one of the same stage, may have moved it.
			if stage != nil && !earlier && refused[*failure] {
				next.Set("writing", nil)
			}
		}
		next.Set("attemptedAt", c.Now()).Set("updatedAt", c.Now())
		if _, err := c.Store.Put(ctx, "ticketStatuses", jsjson.MustStringify(next), int64(persisted.value.Revision)); err != nil {
			return err
		}
		// The connection shows why its last write failed, as a bounded category, until a write succeeds.
		listed, err := getStored[cstore.EventConnection](ctx, c, "eventConnections", connection.ID)
		if err != nil || listed == nil {
			return err
		}
		failed := markError
		if writeErr != nil {
			failed = failure
		}
		var writeError any
		if failed != nil {
			writeError = jsjson.Obj("code", *failed, "at", c.Now())
		}
		if writeError != nil || truthyValue(listed.object, "writeError") {
			_, err = c.Store.Put(ctx, "eventConnections", jsjson.MustStringify(listed.object.Clone().
				Set("writeError", writeError).Set("updatedAt", c.Now())), int64(listed.value.Revision))
		}
		return err
	})
}

// stageName is the provider state the factory definition names for the stage; nil when it names none.
func stageName(states *cstore.ProfileFactoryTrackerStates, stage Stage) *string {
	switch stage {
	case cstore.TicketStatusRecordStageStarted:
		return states.Started
	case cstore.TicketStatusRecordStageReview:
		return states.Review
	case cstore.TicketStatusRecordStageDone:
		return states.Done
	case cstore.TicketReviewed:
		return states.TicketReviewed
	}
	return nil
}

// truthyValue reports whether an object's member is set as JavaScript judges it.
func truthyValue(object *jsjson.Object, key string) bool {
	value, _ := object.Get(key)
	return jsjson.Truthy(value)
}
