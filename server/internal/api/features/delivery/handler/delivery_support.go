package deliveryhandler

import (
	"slices"
	"strings"

	factoryloopdomain "github.com/haandol/milo/server/internal/api/features/factory-loop/domain"
	"github.com/haandol/milo/server/internal/api/platform/ports"
	"github.com/haandol/milo/server/internal/contract/runtime"
	cstore "github.com/haandol/milo/server/internal/contract/store"
	"github.com/haandol/milo/server/internal/domain"
	"github.com/haandol/milo/server/internal/domain/baseline"
	"github.com/haandol/milo/server/internal/js"
	"github.com/haandol/milo/server/internal/jsjson"
)

// PublicationContinues are what pauses Milo's other work on a pull request but not a publication of finished
// code work: a ticket hold, and a newer input revision, whose own work updates the same pull request
// afterwards. A hold because a person took Milo's ticket review label off (reviewing) stops the publication
// too: the earlier review no longer stands for the change.
var PublicationContinues = []PullWorkStop{StopHeld, StopSuperseded}

// EvidenceLine is the longest evidence line, in UTF-16 code units, so many checks and scenarios still fit a
// provider's description limit.
const EvidenceLine = 500

// LaterCommitKind is what a commit Milo adds after a publication carries.
type LaterCommitKind string

// The kinds of later commit: the target integrated as is, a conflict resolution, or a CI repair.
const (
	Integration        LaterCommitKind = "integration"
	ConflictResolution LaterCommitKind = "conflict_resolution"
	CIRepair           LaterCommitKind = "ci_repair"
)

// LaterCommitNames are how a pull request description names each kind of later commit.
var LaterCommitNames = map[LaterCommitKind]string{
	Integration:        "대상 브랜치 통합",
	ConflictResolution: "충돌 해결",
	CIRepair:           "CI 수정",
}

// LaterCommit is a commit Milo adds to a pull request after the delivered run's publication, as its
// description states it.
type LaterCommit struct {
	Kind LaterCommitKind
	// Label is the commit's task label, which its commit message carries as `Milo task <label>`.
	Label string
	// EvidenceHead is the head the delivered run's own checks and scenarios belong to; nil when none is
	// recorded.
	EvidenceHead *string
	// TargetSHA is the target commit an integration brought in; empty for none.
	TargetSHA string
	// Round is the round whose changes the commit carries, with the development checks of its own workspace;
	// nil for none.
	Round *cstore.RunsClass
}

// The texts of a publication that waits for people.
const (
	// ManualReview is why a draft publication waits: its change needs a person's review.
	ManualReview = "수동 검토가 필요한 변경입니다."
	// BootstrapReview is what a bootstrap change's draft says, on the run and at the top of its pull request
	// (see domain.BootstrapChange).
	BootstrapReview = "부트스트랩 변경입니다. 이 프로젝트의 활성 프로파일에 등록 개발 검사가 없어 Draft PR로만 게시했습니다. 리뷰 등급과 Milo 병합 대상이 아니며 사람이 검토·병합합니다. 이 PR이 들여온 검사는 병합 뒤 기준선과 프로파일 활성화를 거쳐야 등록 검사가 됩니다."
	// BootstrapTitle is the title mark of a bootstrap change's pull request.
	BootstrapTitle = "[부트스트랩] "
)

// bootstrap reports whether the run is a bootstrap change.
func bootstrap(run *cstore.RunsClass) bool {
	return domain.BootstrapChange(run.Kind, run.Profile.Checks)
}

// PublicationTitle is the pull request title of code work on a request titled title: a bootstrap change says
// it is one.
func PublicationTitle(title string, run *cstore.RunsClass) string {
	if bootstrap(run) {
		return BootstrapTitle + title
	}
	return title
}

// WithTemplateError is reason with the template error a delivered run ended on in front, joined by a space, so
// a failed change run delivered as a draft still says that its work template failed; a run without one (or
// with an empty one) keeps reason as it is. An empty reason is left out; nil is no reason.
func WithTemplateError(run *cstore.RunsClass, reason *string) *string {
	templateError, _ := run.TemplateError.Get()
	if templateError == "" {
		return reason
	}
	if reason == nil || *reason == "" {
		return &templateError
	}
	joined := templateError + " " + *reason
	return &joined
}

// PublicationRequest is what a publication's description reads of its request.
type PublicationRequest struct {
	ID, Title, Body string
}

// line is an evidence line cut to EvidenceLine UTF-16 code units with an ellipsis.
func line(text string) string {
	if jsjson.Length(text) > EvidenceLine {
		return js.PrefixUTF16(text, EvidenceLine-1) + "…"
	}
	return text
}

func checkLines(checks []cstore.CheckResult) []string {
	if len(checks) == 0 {
		return []string{"- 없음"}
	}
	lines := make([]string, len(checks))
	for i, check := range checks {
		exit := "unknown"
		if check.ExitCode != nil {
			exit = jsjson.FormatNumber(*check.ExitCode)
		}
		lines[i] = line("- " + check.Name + ": " + string(check.Status) + " (exit " + exit + ")")
	}
	return lines
}

func orUnknown(value *string) string {
	if value == nil {
		return "미확인"
	}
	return *value
}

// PublicationBody is the PR description of code work. The evidence that lets a reviewer match the remote PR
// with the checked code comes first: the request and its purpose, every fixed approved decision revision with
// the prerequisite decisions it was approved with, the source and baseline, the actual development checks and
// business scenarios, and what is still unconfirmed. The copied request text follows, so a provider that
// shortens long descriptions cuts the request text and never the evidence. Each evidence line is cut to
// EvidenceLine. With later, Milo added its own commit after the run's publication: the run's checks and
// scenarios are shown as the evidence of the head that publication produced, the new head is named by its
// commit and listed as not yet confirmed, and a round that made the commit shows its own checks, so no earlier
// pass is read as the new head's. Preview screens stay in Milo: the description says how many there are and
// where to see them. UI test reports stay in Milo: the description gives their round, counts or why they did not
// run, and where to see them (see UITestLine).
func PublicationBody(request PublicationRequest, run *cstore.RunsClass, later *LaterCommit) string {
	revision := func(decision cstore.FrozenDecision) string {
		return "- " + decision.ID + "@" + jsjson.FormatNumber(decision.Revision) + " (" + decision.Digest + ")"
	}
	var approved, prerequisites []string
	for _, decision := range run.DecisionRevisions {
		if slices.Contains(run.DecisionIDS, decision.ID) {
			approved = append(approved, revision(decision))
		} else {
			prerequisites = append(prerequisites, revision(decision))
		}
	}
	verification := run.BusinessVerification
	commit, of := "", ""
	if later != nil {
		commit, of = `"Milo task `+later.Label+`"`, " (근거 head)"
	}
	var unconfirmed []string
	if later != nil {
		unconfirmed = append(unconfirmed, "현재 head의 개발 검사와 업무 시나리오 ("+LaterCommitNames[later.Kind]+" 커밋 "+commit+")")
	}
	unconfirmed = append(unconfirmed, "외부 CI와 저장소 승인은 이 PR에서 따로 확인해야 합니다.")
	for _, check := range run.Checks {
		if check.Status == cstore.BenchmarkArmResultStatusUnknown {
			unconfirmed = append(unconfirmed, "개발 검사 "+check.Name)
		}
	}
	if verification != nil {
		for _, scenario := range verification.Scenarios {
			if scenario.Status == cstore.BenchmarkArmResultStatusUnknown {
				unconfirmed = append(unconfirmed, "업무 시나리오 "+scenario.ID)
			}
		}
	} else {
		unconfirmed = append(unconfirmed, "업무 시나리오 검증 결과")
	}

	lines := []string{"## Milo 전달 근거", ""}
	if bootstrap(run) {
		lines = append(lines, BootstrapReview, "")
	}
	lines = append(lines,
		"요청: "+request.ID,
		"변경 목적: "+line(request.Title),
		"작업: "+run.ID,
		"기준: "+run.SourceSHA,
		"기준선: "+orUnknown(run.BaselineID),
	)
	if later != nil {
		name := LaterCommitNames[later.Kind]
		lines = append(lines,
			"근거 head: "+orUnknown(later.EvidenceHead)+" — 아래 개발 검사와 업무 시나리오는 작업 "+run.ID+"가 게시한 이 head(커밋 \"Milo task "+run.ID+"\")의 것입니다.",
			"현재 head: Milo가 더한 "+name+" 커밋 "+commit+" — 개발 검사와 업무 시나리오로 아직 확인되지 않았습니다.",
		)
		if later.TargetSHA != "" {
			lines = append(lines, "통합한 대상: "+later.TargetSHA)
		}
	}
	lines = append(lines, "", "승인 결정 개정:")
	if len(approved) > 0 {
		lines = append(lines, approved...)
	} else {
		lines = append(lines, "- 없음 (기존 계약의 수정)")
	}
	lines = append(lines, "", "선행 결정 개정:")
	if len(prerequisites) > 0 {
		lines = append(lines, prerequisites...)
	} else {
		lines = append(lines, "- 없음")
	}
	lines = append(lines, "", "개발 검사"+of+":")
	lines = append(lines, checkLines(run.Checks)...)
	if later != nil && later.Round != nil {
		lines = append(lines, "", LaterCommitNames[later.Kind]+" 라운드 "+later.Round.ID+"의 개발 검사 (이 커밋의 변경을 만든 작업 공간):")
		lines = append(lines, checkLines(later.Round.Checks)...)
	}
	lines = append(lines, "", "업무 시나리오"+of+":")
	if verification != nil && len(verification.Scenarios) > 0 {
		for _, scenario := range verification.Scenarios {
			lines = append(lines, line("- "+scenario.ID+": "+string(scenario.Status)+" · "+scenario.Criterion+" · "+scenario.ExpectedOutcome))
		}
	} else {
		lines = append(lines, "- 미확인")
	}
	if len(run.Screens) > 0 {
		captured, failed := 0, 0
		for _, screen := range run.Screens {
			switch screen.Status {
			case cstore.RunScreenStatusCaptured:
				captured++
			case cstore.RunScreenStatusFailed:
				failed++
			}
		}
		lines = append(lines, "", "화면 증거: 변경 전·후 캡처 "+jsjson.FormatNumber(float64(captured))+"장, 미확인 "+
			jsjson.FormatNumber(float64(failed))+"장 · Milo 콘솔의 실행 "+run.ID+" 상세에서 확인")
	}
	if run.UITestReport != nil {
		lines = append(lines, "", UITestLine(run.ID, run.UITestReport, of))
	}
	lines = append(lines, "", "미확인:")
	for _, item := range unconfirmed {
		lines = append(lines, line("- "+item))
	}
	lines = append(lines, "", "## 원본 요청", "", request.Body)
	return strings.Join(lines, "\n")
}

// UITestSkipTexts are why the run's latest evaluation ran no UI tests, as a pull request description says it.
var UITestSkipTexts = map[cstore.UITestReportSkipReason]string{
	"no_tests":        "화면 단계 없음",
	"scenario_failed": "시나리오 실패",
	"unproven":        "실행 근거 없는 시나리오",
	"not_run":         "평가 미완료",
	"time_exhausted":  "시간 부족",
}

// UITestLine is the pull request description's line of the run's UI test report (with of naming the evidence
// head after a later commit): the round it judged and, when its tests ran, how many scenarios it tested, how many
// passed, failed and did not run after and before the change, and how many screenshots it kept; otherwise why it
// did not run. Either way it says where to see the report, and that the report decides nothing. No step, page
// text, image or account value reaches the description.
func UITestLine(runID string, report *cstore.RunUITestReport, of string) string {
	head := "UI 테스트" + of + ": 라운드 " + jsjson.FormatNumber(report.Round)
	where := "Milo 콘솔의 실행 " + runID + " 상세에서 확인"
	if report.Status != "ran" {
		reason := ""
		if report.SkipReason != nil {
			reason = UITestSkipTexts[*report.SkipReason]
		}
		return head + " · 실행하지 않음(" + reason + ") · " + where
	}
	count := func(n int) string { return jsjson.FormatNumber(float64(n)) }
	tally := func(side func(cstore.RunUITestReportScenario) cstore.RunUITestReportScenarioBase) string {
		passed, failed, notRun := 0, 0, 0
		for _, scenario := range report.Scenarios {
			switch side(scenario) {
			case "passed":
				passed++
			case "failed":
				failed++
			default:
				notRun++
			}
		}
		return "통과 " + count(passed) + ", 실패 " + count(failed) + ", 미실행 " + count(notRun)
	}
	screenshots := 0.0
	for _, scenario := range report.Scenarios {
		screenshots += scenario.Screenshots
	}
	return head + " · 시나리오 " + count(len(report.Scenarios)) + "개 · 변경 후 " +
		tally(func(s cstore.RunUITestReportScenario) cstore.RunUITestReportScenarioBase { return s.Candidate }) + " · 변경 전 " +
		tally(func(s cstore.RunUITestReportScenario) cstore.RunUITestReportScenarioBase { return s.Base }) + " · 스크린샷 " +
		jsjson.FormatNumber(screenshots) + "장 · 판정에 쓰지 않는 리뷰 근거 · " + where
}

// Settleable reports whether an administrator may settle the write: one that carries a commit (see
// domain.SettleableWrites) whose outcome is unclear, still sent or unknown.
func Settleable(operation *cstore.Operation) bool {
	return slices.Contains(domain.SettleableWrites, operation.Kind) &&
		(operation.State == cstore.OperationStateSent || operation.State == cstore.OperationStateUnknown)
}

// SettleableMerge reports whether an administrator may settle the write as a merge Milo sent whose outcome is
// unclear, still sent or unknown. Such a merge keeps every other merge of its head from being sent until a read
// shows its outcome or an administrator settles it as not applied.
func SettleableMerge(operation *cstore.Operation) bool {
	return operation.Kind == cstore.Merge &&
		(operation.State == cstore.OperationStateSent || operation.State == cstore.OperationStateUnknown)
}

// MaySettle reports whether an administrator may settle the write whose outcome is unclear: a write that
// carries a commit (see Settleable) and records its intent, or a merge Milo sent (see SettleableMerge).
func MaySettle(operation *cstore.Operation) bool {
	_, intended := operation.Intent.Get()
	return (Settleable(operation) && intended) || SettleableMerge(operation)
}

// UnsettledWrites are the project's writes whose outcome is unclear and that an administrator may settle, as
// the console shows them: what was written to which target, its state and revision, never its content. Each
// is id, kind, targetId, state, revision, updatedAt.
func UnsettledWrites(operations []*cstore.Operation) []*jsjson.Object {
	return unsettled(operations, Settleable)
}

// UnsettledMerges are the project's merges whose outcome is unclear (see SettleableMerge), in the form of
// UnsettledWrites; the target is the pull request.
func UnsettledMerges(operations []*cstore.Operation) []*jsjson.Object {
	return unsettled(operations, SettleableMerge)
}

func unsettled(operations []*cstore.Operation, settleable func(*cstore.Operation) bool) []*jsjson.Object {
	writes := []*jsjson.Object{}
	for _, operation := range operations {
		if settleable(operation) {
			writes = append(writes, jsjson.Obj("id", operation.ID, "kind", string(operation.Kind),
				"targetId", operation.TargetID, "state", string(operation.State), "revision", operation.Revision,
				"updatedAt", operation.UpdatedAt))
		}
	}
	return writes
}

// The settlements that record a write as applied, with what the audit and the run that published say.
var (
	AppliedRewritten = Applied{
		Action: "external.settled_rewritten",
		Reason: "관리자가 사람이 다시 쓴 PR로 확정했습니다. Milo가 게시하거나 검사한 head가 없습니다.",
	}
	AppliedUnidentified = Applied{
		Action: "external.settled_unidentified",
		Reason: "관리자가 반영(커밋 특정 불가)으로 확정했습니다. 이 전달의 변경은 PR에 있지만 Milo가 기록한 head가 없습니다.",
	}
)

// Applied is the audit action and the run's reason of a settlement that records a write as applied.
type Applied struct {
	Action, Reason string
}

// The beginnings of the reason a batch run waits to publish.
const (
	// PersonsPullOpen: the pull request of a publication that ended with its batch, which stays a person's,
	// is open.
	PersonsPullOpen = "사람의 PR로 남은 개선 묶음 PR이 열려 있어 게시를 기다립니다"
	// EndedPullOpen: an ended batch's own pull request is open.
	EndedPullOpen = "끝난 개선 묶음의 PR이 열려 있어 게시를 기다립니다"
)

// Waits are the beginnings of the reasons a batch run waits to publish.
var Waits = []string{PersonsPullOpen, EndedPullOpen}

// RecordedHeads are every head Milo itself published on the pull request's branch: its published heads, or
// its one published head when it records no list.
func RecordedHeads(pull *cstore.PullsClass) []string {
	if pull.PublishedHeads != nil {
		return pull.PublishedHeads
	}
	if pull.PublishedHeadSHA != nil && *pull.PublishedHeadSHA != "" {
		return []string{*pull.PublishedHeadSHA}
	}
	return []string{}
}

// endedInvocation reports whether a sent write was sent by an invocation that has surely ended at now.
func endedInvocation(operation *cstore.Operation, now float64) bool {
	return operation.TransmissionStarted && now-operation.UpdatedAt >= ports.StoppedAdmissionMS
}

// UnsettledCommit reports whether reading the operation back may still record a Milo commit on its pull
// request pull (nil for none): an integration or CI repair commit no administrator settled whose outcome is
// unknown, one still sent by an invocation that has surely ended (at now), or one confirmed whose head (its
// result's headSha) is neither the head it was written onto nor one the pull request records yet. A result
// that is not JSON names no head.
func UnsettledCommit(operation *cstore.Operation, pull *cstore.PullsClass, now float64) bool {
	if operation.Kind != cstore.Integrate && operation.Kind != cstore.CiRepair {
		return false
	}
	if _, settled := operation.Settlement.Get(); settled {
		return false
	}
	switch operation.State {
	case cstore.OperationStateUnknown:
		return true
	case cstore.OperationStateSent:
		return endedInvocation(operation, now)
	case cstore.OperationStateConfirmed:
	default:
		return false
	}
	if operation.Result == nil || *operation.Result == "" || pull == nil {
		return false
	}
	parsed, err := jsjson.Parse(*operation.Result)
	result, _ := parsed.(*jsjson.Object)
	if err != nil || result == nil {
		return false
	}
	value, _ := result.Get("headSha")
	if !jsjson.Truthy(value) {
		return false
	}
	head, isText := value.(string)
	if intent, ok := operation.Intent.Get(); ok && isText && intent.Head != nil && *intent.Head == head {
		return false
	}
	return !isText || !slices.Contains(RecordedHeads(pull), head)
}

// StoppedWrite reports whether no invocation can still be sending the admitted write receipt at now, so a read
// of it settles a stopped write rather than racing a live one: its answer was lost (unknown), or it started
// transmission at least ports.StoppedAdmissionMS ago and is still sent.
func StoppedWrite(receipt *cstore.Operation, now float64) bool {
	return receipt.State == cstore.OperationStateUnknown ||
		(receipt.State == cstore.OperationStateSent && endedInvocation(receipt, now))
}

// EndedMerge is the merge state and reasons of Milo's record of a pull request the provider shows ended as
// state, as every read records it: mergeState merged whoever merged it, or not_requested once closed without a
// merge, each with no mergeReasons. An ended pull request shows no reason Milo waits for, stops on or resumes it
// any more, as Milo's own merge records it; who merged it and against which approvals stays in its merge record
// (mergedBy). Nil while the pull request is open.
func EndedMerge(state cstore.RemotePullState) *jsjson.Object {
	switch state {
	case cstore.RemotePullStateMerged:
		return jsjson.Obj("mergeState", string(cstore.PullMergeStateMerged), "mergeReasons", []any{})
	case cstore.RemotePullStateClosed:
		return jsjson.Obj("mergeState", string(cstore.NotRequested), "mergeReasons", []any{})
	}
	return nil
}

func member(object *jsjson.Object, key string) any {
	if value, ok := object.Get(key); ok {
		return value
	}
	return jsjson.Undefined{}
}

// orNull is a value with undefined and null as null, as `value ?? null` gives.
func orNull(value any) any {
	if _, ok := value.(jsjson.Undefined); ok {
		return nil
	}
	return value
}

// ObservedPull is the pull request record current (as stored, in its key order) once the provider shows its
// pull request as remote (the remote as the record keeps it), as a refresh records it: a tier judgment and its
// basis belong to one head and target, development checks to the head they ran on, and the merge state follows
// what the provider shows; an ended pull request keeps no reason Milo waited or did not merge (see EndedMerge)
// — one read closed again keeps what its record shows, as tier processing recorded it — and one a person
// reopened starts again without the reason it was not open, as a pull request Milo just published does, until
// its tier processing records anew. Keys current has keep their place; tierJudgment, tierBasis and the merge
// keys it lacks follow its own.
func ObservedPull(current, remote *jsjson.Object) *jsjson.Object {
	recorded, _ := current.Object("remote")
	same := js.StrictEqual(member(remote, "headSha"), member(recorded, "headSha")) &&
		js.StrictEqual(member(remote, "baseSha"), member(recorded, "baseSha"))
	was := member(recorded, "state")
	state, _ := remote.String("state")
	queued := jsjson.Truthy(member(remote, "mergeQueued"))
	var merge *jsjson.Object
	switch {
	case was == "closed" && state == "closed":
		merge = jsjson.NewObject()
	case EndedMerge(cstore.RemotePullState(state)) != nil:
		merge = EndedMerge(cstore.RemotePullState(state))
	case was == "closed" && !queued:
		merge = jsjson.Obj("mergeState", string(cstore.NotRequested), "mergeReasons", []any{})
	case queued:
		merge = jsjson.Obj("mergeState", string(cstore.PullMergeStateQueued))
	case same && member(current, "mergeState") != string(cstore.PullMergeStateQueued):
		merge = jsjson.Obj("mergeState", member(current, "mergeState"))
	default:
		merge = jsjson.Obj("mergeState", string(cstore.Blocked))
	}
	var judgment, basis any
	if same {
		judgment, basis = orNull(member(current, "tierJudgment")), orNull(member(current, "tierBasis"))
	}
	passed := js.StrictEqual(member(current, "testedHeadSha"), member(remote, "headSha"))
	var developmentPassed any = false
	if passed {
		developmentPassed = member(current, "developmentPassed")
	}
	next := current.Clone().
		Set("remote", remote).
		Set("tierJudgment", judgment).
		Set("tierBasis", basis).
		Set("developmentPassed", developmentPassed)
	for _, key := range merge.Keys() {
		value, _ := merge.Get(key)
		next.Set(key, value)
	}
	return next
}

// RepairedFromTip are the changes that turn the target tip into the head with a repair applied, in path order
// by UTF-16 code units: the repair's own changes (the last for a repeated path; a deletion of a path the tip
// lacks is none) and every other difference from the tip to the head. A file the head has exactly as the tip
// does is no change, even when its content cannot be read; any other file that is not a readable regular file
// cannot be published and stops the repair (not_ready), as does an incomplete tree.
func RepairedFromTip(tip, head runtime.RuntimeSnapshot, repair []cstore.FileChange) ([]cstore.FileChange, error) {
	var order []string
	repaired := map[string]cstore.FileChange{}
	for _, change := range repair {
		if _, ok := repaired[change.Path]; !ok {
			order = append(order, change.Path)
		}
		repaired[change.Path] = change
	}
	leave := make(map[string]bool, len(order))
	for _, path := range order {
		leave[path] = true
	}
	changes, ok := baseline.ChangesBetween(tip, head, leave)
	if !ok {
		return nil, domain.NewError(domain.NotReady)
	}
	present := map[string]bool{}
	for _, file := range tip.Files {
		present[file.Path] = true
	}
	for _, path := range order {
		if change := repaired[path]; change.Content != nil || present[path] {
			changes = append(changes, change)
		}
	}
	slices.SortStableFunc(changes, func(a, b cstore.FileChange) int { return js.CompareUTF16(a.Path, b.Path) })
	return changes, nil
}

// ImprovementBody is the improvement request's pull request body: each point with its cause, evidence requests
// and enforcement, how many points only guidance enforces, the files the change wrote, and why it stays a draft
// when it does.
func ImprovementBody(run *cstore.RunsClass) string {
	improvement := run.Improvement
	lines := []string{"Milo 팩토리 마일로 루프의 개선 요청입니다.", "", "개선점:"}
	lines = append(lines, factoryloopdomain.EnforcementLines(improvement.Points)...)
	lines = append(lines, "", "바뀐 파일:")
	for _, change := range run.Changes {
		lines = append(lines, "- "+change.Path)
	}
	if reason, _ := improvement.DraftReason.Get(); reason != "" {
		lines = append(lines, "", "Draft인 이유: "+reason)
	}
	lines = append(lines, "", "Milo는 이 PR을 병합하지 않습니다. 관리자가 검토해 병합하고 활성화합니다.")
	return strings.Join(lines, "\n")
}
