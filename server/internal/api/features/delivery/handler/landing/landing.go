// Package landing holds the delivery feature's work on an open Milo pull request that goes through the runs
// feature: landing (the single CI re-run, CI repair rounds, integrating a moved target directly or through a
// conflict-resolution round) and the executor of the pull request tasks the run scheduler admits. It is a
// package of its own because the runs feature already reads the delivery service's rules.
package landing

import (
	"cmp"
	"context"
	"encoding/json"
	"slices"
	"strings"

	deliveryhandler "github.com/haandol/milo/server/internal/api/features/delivery/handler"
	"github.com/haandol/milo/server/internal/api/features/delivery/records"
	runshandler "github.com/haandol/milo/server/internal/api/features/runs/handler"
	"github.com/haandol/milo/server/internal/api/platform"
	sourceport "github.com/haandol/milo/server/internal/connectors/source"
	rt "github.com/haandol/milo/server/internal/contract/runtime"
	cstore "github.com/haandol/milo/server/internal/contract/store"
	"github.com/haandol/milo/server/internal/domain"
	"github.com/haandol/milo/server/internal/domain/budget"
	"github.com/haandol/milo/server/internal/domain/reviewtier"
	"github.com/haandol/milo/server/internal/js"
	"github.com/haandol/milo/server/internal/jsjson"
)

// The reasons a person reads for what landing leaves undone.
const (
	// commitUnclear is why Milo waits while the outcome of its own commit on the pull request is read back.
	commitUnclear = "Milo 커밋의 결과를 확인하고 있어"
	// ciExhausted is why Milo leaves failing required CI to people once the request's allowance is used up.
	ciExhausted = "요청 한도를 모두 써서 실패한 필수 CI를 사람에게 남깁니다."
	// isolationLeft is why Milo leaves a head to people after one of its modifying rounds crossed its isolation.
	isolationLeft = "수정 라운드에서 실행 격리를 벗어난 쓰기가 감지되어 이 head의 통합과 CI 수정을 사람에게 남깁니다. 수동 검토가 필요합니다."
	// templateLeftRepair and templateLeftLanding are why Milo leaves a head's CI repair or integration to people
	// after the task's work instructions failed to render: the round never started and used none of the
	// request's rounds, and the same pinned template would fail again on the next pass.
	templateLeftRepair  = "작업 지침 템플릿 오류로 CI 수정 라운드를 시작하지 않아 사람에게 남깁니다."
	templateLeftLanding = "작업 지침 템플릿 오류로 충돌 해결 라운드를 시작하지 않아 대상 브랜치 통합을 사람에게 남깁니다."
	// flakyLeft is why Milo leaves failing required CI to people when every failing check is flaky on the head:
	// its results disagreed there, so a repair round would have no failure of the change to fix.
	flakyLeft = "같은 head에서 결과가 엇갈린 흔들리는 필수 CI가 실패해 수정 라운드를 열지 않고 사람에게 남깁니다. 다시 실행하거나 고쳐야 합니다."
)

// field is what landing records why it leaves the head undone on: its integration of a moved target
// ("landing") or its failing required CI ("ciRepair").
type field string

const (
	landingField  field = "landing"
	ciRepairField field = "ciRepair"
)

// Commits are the delivery service's commits on an open pull request landing makes (deliveryhandler.Delivery).
type Commits interface {
	Integrate(ctx context.Context, actor *cstore.User, projectID, pullID string, input deliveryhandler.IntegrateInput) (*Pull, error)
	Repair(ctx context.Context, actor *cstore.User, projectID, pullID string, input deliveryhandler.RepairInput) (*Pull, error)
}

// PullTaskQueue admits pull request tasks (runshandler.Runs).
type PullTaskQueue interface {
	EnqueuePullTask(ctx context.Context, actor *cstore.User, projectID string, task runshandler.PullTask) (json.RawMessage, error)
}

// Landing lands Milo pull requests in apply mode: it re-runs failed required CI once per head, repairs required
// CI that still fails in a counted round, and integrates a target that moved, directly when the changes do not
// overlap and through a counted conflict-resolution round when they do. Everything stays inside the request's
// allowance; nothing is force-pushed or overwritten. None of it happens while the request does not stand
// behind the pull request's change (see deliveryhandler.PullWorkStops); a hold only pauses it until the ticket
// is back.
type Landing struct {
	ctx      *platform.Context
	delivery Commits
	runs     PullTaskQueue
	tickets  deliveryhandler.TicketWaits
}

// NewLanding is landing over the context, publishing its commits through delivery, admitting its rounds through
// runs and reading the tickets feature's ticket waits.
func NewLanding(c *platform.Context, delivery Commits, runs PullTaskQueue, tickets deliveryhandler.TicketWaits) *Landing {
	return &Landing{ctx: c, delivery: delivery, runs: runs, tickets: tickets}
}

// activeStatus reports whether a run is still queued or under way.
func activeStatus(status cstore.RunStatus) bool {
	switch status {
	case cstore.RunStatusQueued, cstore.RunStatusRunning, cstore.AwaitingExternal, cstore.AwaitingUser:
		return true
	}
	return false
}

// crossedIsolation reports whether the trusted runner saw a round of the pull request task cross an isolation
// boundary.
func crossedIsolation(run *cstore.RunsClass) bool {
	return slices.ContainsFunc(run.Attempts, func(attempt cstore.RunAttempt) bool {
		return attempt.IsolationViolated != nil && *attempt.IsolationViolated
	})
}

// failingRequired are the required CI of profile that failed on the pull request's current head.
func failingRequired(profile *cstore.Profile, remote *cstore.RemotePull) []string {
	failed := []string{}
	for _, name := range profile.RequiredCi {
		if slices.ContainsFunc(remote.Checks, func(check cstore.CiCheck) bool {
			return check.Name == name && check.HeadSHA == remote.HeadSHA && check.Status == cstore.CiCheckStatusFailed
		}) {
			failed = append(failed, name)
		}
	}
	return failed
}

// headCheck is the head's check name in remote, nil when it shows none.
func headCheck(remote *cstore.RemotePull, name string) *cstore.CiCheck {
	for i := range remote.Checks {
		if remote.Checks[i].Name == name && remote.Checks[i].HeadSHA == remote.HeadSHA {
			return &remote.Checks[i]
		}
	}
	return nil
}

// executionOf is the provider's execution identity of the head's check name, nil when it names none.
func executionOf(remote *cstore.RemotePull, name string) *string {
	check := headCheck(remote, name)
	if check == nil {
		return nil
	}
	if execution, ok := check.Execution.Get(); ok {
		return &execution
	}
	return nil
}

// restarted reports whether the head's check name shows a re-run in remote: it runs again, or reports a
// different execution than the one the re-run replaced.
func restarted(remote *cstore.RemotePull, name string, replaced *string) bool {
	check := headCheck(remote, name)
	if check == nil {
		return false
	}
	if check.Status == cstore.CiCheckStatusPending {
		return true
	}
	execution, ok := check.Execution.Get()
	return replaced != nil && ok && execution != "" && execution != *replaced
}

func externalPassed(profile *cstore.Profile, remote *cstore.RemotePull) bool {
	return domain.ExternalChecksPassed(profile.RequiredCi, remote)
}

// behind reports whether the provider shows the head not containing the target tip (upToDate false).
func behind(remote *cstore.RemotePull) bool {
	upToDate, known := remote.UpToDate.Get()
	return known && !upToDate
}

func published(pull *cstore.PullsClass) bool {
	return pull.PublishedHeadSHA != nil && *pull.PublishedHeadSHA == pull.Remote.HeadSHA
}

func (l *Landing) credential(ctx context.Context, project *cstore.Project) (sourceport.Credential, error) {
	credential, err := l.ctx.Store.Secret(ctx, project.ID, project.Connection.CredentialID)
	if err != nil {
		return sourceport.Credential{}, err
	}
	return platform.SourceCredential(credential), nil
}

// Consider is one landing pass over an open Milo pull request (see Landing). A head on which one of Milo's
// modifying rounds crossed its isolation is left to people for manual review: nothing is re-run, repaired,
// integrated or resolved for it, also when that round's own follow-up was lost.
func (l *Landing) Consider(ctx context.Context, admin *cstore.User, project *cstore.Project, pull *Pull) error {
	c := l.ctx
	profile, err := deliveryrecords.RequireValue[cstore.Profile](ctx, c, "profiles", project.ProfileID)
	if err != nil {
		return err
	}
	gate, err := l.gate(ctx, project, profile, pull)
	if err != nil {
		return err
	}
	switch gate.state {
	case gateOff:
		return nil
	case gateCrossed:
		at := ciRepairField
		if gate.round.Kind == cstore.PullLand {
			at = landingField
		}
		return l.mark(ctx, pull, at, cstore.Unresolved, isolationLeft)
	case gateStopped:
		return l.pause(ctx, pull, profile, deliveryhandler.PullWorkReason(gate.stops))
	}
	if pull, err = l.unpause(ctx, pull); err != nil {
		return err
	}
	sent, err := l.rerun(ctx, admin, project, pull, profile)
	if err != nil {
		return err
	}
	current, err := deliveryrecords.Require[cstore.PullsClass](ctx, c, "pulls", pull.Value.ID)
	if err != nil {
		return err
	}
	repairing, err := l.repairCI(ctx, admin, project, current, profile, sent)
	if err != nil || repairing {
		return err
	}
	value := pull.Value
	if !behind(&value.Remote) {
		return nil
	}
	head := value.Remote.HeadSHA
	// A head Milo does not record may be its own commit whose answer was lost: it waits for the read-back.
	if !published(value) {
		unclear, err := l.unclearCommit(ctx, value)
		if err != nil {
			return err
		}
		if unclear {
			return l.mark(ctx, pull, landingField, cstore.PullStateOutcomeUnknown, commitUnclear+" 대상 브랜치 통합을 기다립니다.")
		}
		// A person's commit after Milo's last publication is theirs: Milo never rewrites or merges over it.
		return l.mark(ctx, pull, landingField, cstore.HumanCommits, "사람 커밋이 있어 대상 브랜치 통합을 사람에게 남깁니다.")
	}
	runs, err := deliveryrecords.ListValues[cstore.RunsClass](ctx, c, "runs", &project.ID)
	if err != nil {
		return err
	}
	if slices.ContainsFunc(runs, func(run *cstore.RunsClass) bool {
		return run.Kind == cstore.PullLand && run.PullTask != nil && run.PullTask.PullID == value.ID && activeStatus(run.Status)
	}) {
		return nil
	}
	allowed, err := l.allowed(ctx, value, runs)
	if err != nil {
		return err
	}
	if !allowed {
		return l.mark(ctx, pull, landingField, cstore.Exhausted, "요청 한도를 모두 써서 대상 브랜치 통합을 기다립니다.")
	}
	delivered, err := deliveryrecords.RequireValue[cstore.RunsClass](ctx, c, "runs", value.RunID)
	if err != nil {
		return err
	}
	source, err := c.CurrentSource(ctx, admin.ID, project.ID)
	if err != nil {
		return err
	}
	tip := source.BranchSHA
	credential, err := l.credential(ctx, project)
	if err != nil {
		return err
	}
	base := delivered.SourceSHA
	if integrated, ok := value.IntegratedBase.Get(); ok {
		base = integrated
	}
	snapshots, err := l.read(ctx, project, credential, base, head, tip)
	if err != nil {
		return err
	}
	merged := deliveryhandler.IntegrateTarget(snapshots[0], snapshots[1], snapshots[2])
	if merged == nil {
		return l.mark(ctx, pull, landingField, cstore.Unresolved, "읽을 수 없는 파일 변경이 있어 대상 브랜치 통합을 사람에게 남깁니다.")
	}
	// A head without changes of its own has nothing to carry onto the tip: people decide what becomes of it.
	if len(merged.Changes) == 0 {
		return l.mark(ctx, pull, landingField, cstore.Unresolved, "PR에 옮길 변경이 없어 대상 브랜치 통합을 사람에게 남깁니다.")
	}
	if merged.Binary {
		return l.mark(ctx, pull, landingField, cstore.Unresolved, "바이너리 파일이 충돌해 대상 브랜치 통합을 사람에게 남깁니다.")
	}
	// A head whose conflict round did not resolve waits for people instead of repeating the same round.
	if recorded, ok := value.Landing.Get(); ok && recorded.HeadSHA == head && recorded.State == cstore.Unresolved {
		return nil
	}
	if len(merged.Conflicts) == 0 {
		_, err := l.delivery.Integrate(ctx, admin, project.ID, value.ID, deliveryhandler.IntegrateInput{TargetSHA: tip, Changes: merged.Changes})
		return err
	}
	// Overlapping changes are resolved by a counted, isolated round on the tip, then integrated the same way.
	_, err = l.runs.EnqueuePullTask(ctx, admin, project.ID, runshandler.PullTask{PullID: value.ID, Kind: cstore.PullLand, HeadSHA: head,
		BaseSHA: tip, Fingerprint: platform.Hash(jsjson.Obj("land", value.ID, "head", head, "tip", tip))})
	return err
}

// read reads the snapshots of the commits at once, as Promise.all does: every read is made, and the first
// failure fails them.
func (l *Landing) read(ctx context.Context, project *cstore.Project, credential sourceport.Credential, shas ...string) ([]*rt.RuntimeSnapshot, error) {
	snapshots := make([]*rt.RuntimeSnapshot, len(shas))
	var first error
	for i, sha := range shas {
		snapshot, err := l.ctx.Source.Snapshot(ctx, project.Connection, credential, sha)
		if err != nil && first == nil {
			first = err
		}
		snapshots[i] = snapshot
	}
	return snapshots, first
}

// Integrates reports whether landing integrates the target into the open pull request itself, or is doing so:
// in apply mode under an enabled administrator, with landing on, the head behind its target is the one Milo last
// published, its request stands behind the change, and nothing left that head's integration to people or
// waiting — no round crossed its isolation on it, no integration commit of it was refused or stays unclear, no
// pass recorded why it is not integrated, and a conflict round runs or the allowance has room for one.
// Meanwhile tier processing spends no re-check or review on the head that is to be replaced; once this no
// longer holds, that head is checked and reviewed as it is.
func (l *Landing) Integrates(ctx context.Context, project *cstore.Project, pull *Pull) (bool, error) {
	c := l.ctx
	value := pull.Value
	head := value.Remote.HeadSHA
	if recorded, ok := value.Landing.Get(); reviewtier.ReviewMode(project) != cstore.Apply || !behind(&value.Remote) ||
		!published(value) || (ok && recorded.HeadSHA == head && recorded.State != cstore.PullStatePaused) {
		return false, nil
	}
	profile, err := deliveryrecords.RequireValue[cstore.Profile](ctx, c, "profiles", project.ProfileID)
	if err != nil {
		return false, err
	}
	gate, err := l.gate(ctx, project, profile, pull)
	if err != nil || gate.state != gateOpen {
		return false, err
	}
	admin, err := c.Administrator(ctx, project.ID)
	if err != nil || admin == nil {
		return false, err
	}
	// An integration commit of this head that was refused, or whose outcome is still read back, is not left to
	// wait on: the head is reviewed as it is.
	operations, err := deliveryrecords.ListValues[cstore.Operation](ctx, c, "operations", &project.ID)
	if err != nil {
		return false, err
	}
	prefix := deliveryhandler.HeadKeyPrefix(value.ID, head)
	for _, operation := range operations {
		if operation.Kind == cstore.Integrate && operation.TargetID == value.ID && len(operation.Key) >= len(prefix) &&
			operation.Key[:len(prefix)] == prefix && operation.State != cstore.OperationStateConfirmed {
			return false, nil
		}
	}
	if slices.ContainsFunc(gate.rounds, func(run *cstore.RunsClass) bool {
		return run.Kind == cstore.PullLand && activeStatus(run.Status)
	}) {
		return true, nil
	}
	return l.allowed(ctx, value, gate.runs)
}

type gateState int

const (
	gateOff gateState = iota
	gateCrossed
	gateStopped
	gateOpen
)

// gated is what decides first whether landing may act on the open pull request's current head (see gate).
type gated struct {
	state gateState
	// round is the round that crossed its isolation.
	round *cstore.RunsClass
	stops []deliveryhandler.PullWorkStop
	// runs are the project's runs, rounds Milo's pull_land and pull_repair rounds on the head.
	runs   []*cstore.RunsClass
	rounds []*cstore.RunsClass
}

// gate is what decides first whether landing may act on the open pull request's current head, for Consider and
// Integrates alike: landing is off for it (disabled, the pull request closed, a draft or a bootstrap change),
// one of Milo's rounds on the head crossed its isolation, the request no longer stands behind the change, or it
// is open, with the project's runs and Milo's rounds on the head.
func (l *Landing) gate(ctx context.Context, project *cstore.Project, profile *cstore.Profile, pull *Pull) (gated, error) {
	c := l.ctx
	value := pull.Value
	if factory := profile.Factory; factory != nil && factory.Landing != nil && factory.Landing.Enabled != nil && !*factory.Landing.Enabled {
		return gated{state: gateOff}, nil
	}
	if value.Remote.State != cstore.Open || value.Remote.Draft {
		return gated{state: gateOff}, nil
	}
	delivered, err := deliveryrecords.RequireValue[cstore.RunsClass](ctx, c, "runs", value.RunID)
	if err != nil {
		return gated{}, err
	}
	// People land a bootstrap change, also once they took it out of draft.
	if domain.BootstrapChange(delivered.Kind, delivered.Profile.Checks) {
		return gated{state: gateOff}, nil
	}
	runs, err := deliveryrecords.ListValues[cstore.RunsClass](ctx, c, "runs", &project.ID)
	if err != nil {
		return gated{}, err
	}
	var rounds []*cstore.RunsClass
	for _, run := range runs {
		if (run.Kind == cstore.PullLand || run.Kind == cstore.PullRepair) && run.PullTask != nil && run.PullTask.PullID == value.ID &&
			run.PullTask.HeadSHA == value.Remote.HeadSHA {
			rounds = append(rounds, run)
		}
	}
	for _, round := range rounds {
		if crossedIsolation(round) {
			return gated{state: gateCrossed, round: round}, nil
		}
	}
	stops, err := deliveryhandler.PullWorkStops(ctx, c.Store, l.tickets, delivered, false)
	if err != nil {
		return gated{}, err
	}
	if len(stops) > 0 {
		return gated{state: gateStopped, stops: stops}, nil
	}
	return gated{state: gateOpen, runs: runs, rounds: rounds}, nil
}

// rerunnable reports whether the profile allows the single CI re-run. Every Go source port can be asked for
// it: a provider without re-runs answers that it re-ran nothing.
func rerunnable(profile *cstore.Profile) bool {
	retries := 1.0
	if profile.Factory != nil && profile.Factory.Landing != nil && profile.Factory.Landing.CiRetries != nil {
		retries = *profile.Factory.Landing.CiRetries
	}
	return retries >= 1
}

// rerun re-runs failed required CI of the current head once, where the profile allows it and the request has
// allowance left; without allowance the failure is left to people and nothing is re-run. The attempt and the
// executions it replaces are recorded before anything is sent, so a lost answer never becomes a second
// re-run; the provider's answer names the checks it re-ran. A refused or unclear request is settled by reading
// the checks back, and what that read shows is recorded. Answers whether this call sent it.
func (l *Landing) rerun(ctx context.Context, admin *cstore.User, project *cstore.Project, pull *Pull, profile *cstore.Profile) (bool, error) {
	c := l.ctx
	value := pull.Value
	if !rerunnable(profile) {
		return false, nil
	}
	head := value.Remote.HeadSHA
	if slices.Contains(value.CiReruns, head) {
		return false, nil
	}
	failed := failingRequired(profile, &value.Remote)
	if len(failed) == 0 || externalPassed(profile, &value.Remote) {
		return false, nil
	}
	allowed, err := l.allowed(ctx, value, nil)
	if err != nil {
		return false, err
	}
	if !allowed {
		return false, l.mark(ctx, pull, ciRepairField, cstore.Exhausted, ciExhausted)
	}
	replaced := jsjson.NewObject()
	for _, name := range failed {
		replaced.Set(name, nullText(executionOf(&value.Remote, name)))
	}
	// The credential is read first, so a failed read never records a re-run that was not sent.
	credential, err := l.credential(ctx, project)
	if err != nil {
		return false, err
	}
	record := func(rerun any) *jsjson.Object {
		return jsjson.Obj("headSha", head, "names", deliveryrecords.StringValues(failed), "replaced", replaced, "rerun", rerun)
	}
	if err := l.recordRerun(ctx, value.ID, head, record(nil), nil); err != nil {
		return false, err
	}
	var rerun []string
	answered, err := c.Source.RerunChecks(ctx, project.Connection, credential, &value.Remote, failed, func(ctx context.Context) error {
		_, err := c.Project(ctx, admin.ID, project.ID, cstore.Contributor)
		return err
	})
	if err == nil {
		rerun = []string{}
		for _, name := range failed {
			if slices.Contains(answered, name) {
				rerun = append(rerun, name)
			}
		}
	} else {
		// A refused request re-ran only what a read shows running again; an unclear one stays unclear until a
		// read shows every check restarted, or a later pass still shows the replaced executions.
		code := codeOf(err)
		refused := code != "" && code != domain.OutcomeUnknown
		read, readErr := c.Source.Pull(ctx, sourceport.Target{SourceConnection: project.Connection}, credential, value.Remote.RemoteID)
		var shown []string
		if readErr == nil && read != nil && read.HeadSHA == head {
			shown = []string{}
			for _, name := range failed {
				if restarted(read, name, executionOf(&value.Remote, name)) {
					shown = append(shown, name)
				}
			}
		}
		switch {
		case refused && shown == nil:
			rerun = []string{}
		case refused, len(shown) == len(failed):
			rerun = shown
		}
	}
	var recorded any
	if rerun != nil {
		recorded = deliveryrecords.StringValues(rerun)
	}
	return true, l.recordRerun(ctx, value.ID, head, record(recorded), admin)
}

func nullText(value *string) any {
	if value == nil {
		return nil
	}
	return *value
}

// repairable reports whether the failing required check name of the head is ready for its repair round: the
// profile cannot re-run it, the head's single re-run did not cover it or the provider did not re-run it, or it
// failed again in another execution than the one the re-run replaced. A head that returned after a later
// head's re-run replaced its record already had its single re-run. An unclear re-run that a later pass still
// shows unrestarted re-ran nothing.
func repairable(pull *Pull, name string, rerunnable, sent bool) bool {
	if !rerunnable {
		return true
	}
	value := pull.Value
	head := value.Remote.HeadSHA
	// The head's single re-run goes first.
	if !slices.Contains(value.CiReruns, head) {
		return false
	}
	record, ok := value.CiRerun.Get()
	if !ok || record.HeadSHA != head {
		return true
	}
	// The record's rerun as stored: null while it is unclear, a list (possibly empty) once known.
	rerun, known := deliveryrecords.Member(pull.Object, "ciRerun", "rerun").([]any)
	if !slices.Contains(record.Names, name) || (known && !slices.Contains(deliveryrecords.Texts(rerun), name)) {
		return true
	}
	// The provider may still show the replaced failure right after the re-run: that is not the re-run's result.
	replaced, _ := deliveryrecords.Member(pull.Object, "ciRerun", "replaced", name).(string)
	var replacedValue *string
	if !deliveryrecords.Nullish(deliveryrecords.Member(pull.Object, "ciRerun", "replaced", name)) {
		replacedValue = &replaced
	}
	execution := executionOf(&value.Remote, name)
	if (execution == nil) != (replacedValue == nil) || (execution != nil && *execution != *replacedValue) {
		return true
	}
	return deliveryrecords.Nullish(deliveryrecords.Member(pull.Object, "ciRerun", "rerun")) && !sent
}

// repairCI opens one CI repair round for the current head once every failing required CI is ready for it: it
// still fails after the single re-run, or the profile cannot or the provider did not re-run it. A check flaky on
// the head (see deliveryhandler.ObservedFlaky) is neither a reason for the round nor its input; while every
// failing check is flaky the failure is left to people. The round starts from the verified head, receives each
// other failing required CI with the provider's redacted, bounded failure text, and counts as a round of the
// request; one head and failure open one round. A round that ended without a result leaves the failure to
// people, and a finished round whose follow-up was lost is published by the next pass. An admission that was
// refused opened no round and is tried again on the next pass, unless the allowance is used up. Answers whether
// a repair is open, so the pull request is not integrated meanwhile.
func (l *Landing) repairCI(ctx context.Context, admin *cstore.User, project *cstore.Project, pull *Pull, profile *cstore.Profile, sent bool) (bool, error) {
	c := l.ctx
	value := pull.Value
	head := value.Remote.HeadSHA
	failed := failingRequired(profile, &value.Remote)
	again := rerunnable(profile)
	if len(failed) == 0 || externalPassed(profile, &value.Remote) {
		return false, l.unmarkFlaky(ctx, pull)
	}
	flaky := deliveryhandler.FlakyOn(value, head)
	failed = slices.DeleteFunc(failed, func(name string) bool { return slices.Contains(flaky, name) })
	if len(failed) == 0 {
		return false, l.mark(ctx, pull, ciRepairField, cstore.Unresolved, flakyLeft)
	}
	if err := l.unmarkFlaky(ctx, pull); err != nil {
		return false, err
	}
	for _, name := range failed {
		if !repairable(pull, name, again, sent) {
			return false, nil
		}
	}
	// A pull request behind its target is integrated first; its new head then gets its own CI.
	if behind(&value.Remote) {
		return false, nil
	}
	runs, err := deliveryrecords.ListValues[cstore.RunsClass](ctx, c, "runs", &project.ID)
	if err != nil {
		return false, err
	}
	var rounds []*cstore.RunsClass
	for _, run := range runs {
		if run.Kind == cstore.PullRepair && run.PullTask != nil && run.PullTask.PullID == value.ID {
			rounds = append(rounds, run)
		}
	}
	if slices.ContainsFunc(rounds, func(run *cstore.RunsClass) bool { return activeStatus(run.Status) }) {
		return true, nil
	}
	if !published(value) {
		unclear, err := l.unclearCommit(ctx, value)
		if err != nil {
			return false, err
		}
		if unclear {
			return false, l.mark(ctx, pull, ciRepairField, cstore.PullStateOutcomeUnknown, commitUnclear+" 실패한 필수 CI의 수정을 기다립니다.")
		}
		// A person's commit after Milo's last publication is theirs: Milo neither repairs that head nor counts a
		// round it could never publish.
		return false, l.mark(ctx, pull, ciRepairField, cstore.HumanCommits, "사람 커밋이 있어 실패한 필수 CI의 수정을 사람에게 남깁니다.")
	}
	// The head's round is followed again, never opened twice: one that ended without a result stays with
	// people, and a finished one whose follow-up was lost (a lost end hook, a restart) is published now, at
	// most once, since its publication is receipted per head. A round its request's hold stopped did not end
	// the head's repair: once the ticket is back the head gets its round again, and a finished round left
	// unpublished while its request paused it is published now.
	var own []*cstore.RunsClass
	for _, run := range rounds {
		if run.PullTask.HeadSHA == head && run.Stage != "held" {
			own = append(own, run)
		}
	}
	slices.SortStableFunc(own, func(a, b *cstore.RunsClass) int { return cmp.Compare(a.CreatedAt, b.CreatedAt) })
	if len(own) > 0 {
		if recorded, ok := value.CiRepair.Get(); !ok || recorded.HeadSHA != head {
			return false, l.Repaired(ctx, admin, own[len(own)-1])
		}
		return false, nil
	}
	allowed, err := l.allowed(ctx, value, runs)
	if err != nil {
		return false, err
	}
	if !allowed {
		return false, l.mark(ctx, pull, ciRepairField, cstore.Exhausted, ciExhausted)
	}
	credential, err := l.credential(ctx, project)
	if err != nil {
		return false, err
	}
	// Without the provider's text the repair still gets the failing names and their result.
	reported, err := c.Source.CIFailures(ctx, project.Connection, credential, &value.Remote, failed)
	if err != nil {
		reported = nil
	}
	failures := make([]any, 0, len(failed))
	for _, name := range failed {
		text := ""
		first := true
		for _, entry := range reported {
			if entry.Name != name {
				continue
			}
			if !first {
				text += "\n"
			}
			text, first = text+entry.Text, false
		}
		var excerpt any
		if text != "" {
			redacted, err := c.Store.Redact(ctx, project.ID, text)
			if err != nil {
				return false, err
			}
			if redacted = js.PrefixUTF16(redacted, domain.CIFailureExcerptChars); redacted != "" {
				excerpt = redacted
			}
		}
		failures = append(failures, jsjson.Obj("name", name, "status", "failed", "excerpt", excerpt))
	}
	_, err = l.runs.EnqueuePullTask(ctx, admin, project.ID, runshandler.PullTask{PullID: value.ID, Kind: cstore.PullRepair, HeadSHA: head,
		BaseSHA: head, Fingerprint: platform.Hash(jsjson.Obj("repair", value.ID, "head", head, "failed", deliveryrecords.StringValues(failed))), Failures: failures})
	if err != nil {
		// A refused admission wrote nothing; only a used-up allowance ends it, every other refusal is retried.
		if codeOf(err) != domain.BudgetExhausted {
			return false, err
		}
		return false, l.mark(ctx, pull, ciRepairField, cstore.Exhausted, ciExhausted)
	}
	return true, l.recordRepairHead(ctx, value.ID, head)
}

// Repaired publishes a finished CI repair round as a new commit on the head it was admitted for, while the
// request still stands behind the pull request's change; otherwise the result waits, paused, for a later pass.
// Any other round leaves the head's failure to people: one that crossed its isolation for manual review, one
// the request's used-up allowance stopped as exhausted, and one that ended without a result or a passing
// change as unresolved, naming a template error when the round never started for one. A round its request's
// hold stopped leaves the head to a new round once the ticket is back.
func (l *Landing) Repaired(ctx context.Context, admin *cstore.User, run *cstore.RunsClass) error {
	c := l.ctx
	task := run.PullTask
	if run.Kind != cstore.PullRepair || task == nil {
		return nil
	}
	pull, err := deliveryrecords.Get[cstore.PullsClass](ctx, c, "pulls", task.PullID)
	if err != nil || pull == nil || pull.Value.Remote.State != cstore.Open || pull.Value.Remote.HeadSHA != task.HeadSHA {
		return err
	}
	if crossedIsolation(run) {
		return l.mark(ctx, pull, ciRepairField, cstore.Unresolved, isolationLeft)
	}
	if run.Stage == "budget_exhausted" {
		return l.mark(ctx, pull, ciRepairField, cstore.Exhausted, ciExhausted)
	}
	if run.Stage == "held" {
		return nil
	}
	if paused, err := l.paused(ctx, pull); err != nil || paused {
		return err
	}
	if run.Stage == "template_error" {
		return l.mark(ctx, pull, ciRepairField, cstore.Unresolved, templateLeftRepair)
	}
	// A round that ended without a result does not open again for the same head and failure: people decide.
	if run.Status != cstore.RunStatusCompleted {
		return l.mark(ctx, pull, ciRepairField, cstore.Unresolved, "CI 수정 라운드를 마치지 못해 사람에게 남깁니다.")
	}
	if !domain.RecordedChecksPassed(run.Profile.Checks, run.Checks) || len(run.Changes) == 0 {
		reason := "CI 수정 라운드가 바꾼 것이 없어 사람에게 남깁니다."
		if len(run.Changes) > 0 {
			reason = "CI 수정 결과가 등록 검사를 통과하지 못해 사람에게 남깁니다."
		}
		return l.mark(ctx, pull, ciRepairField, cstore.Unresolved, reason)
	}
	if _, err := l.delivery.Repair(ctx, admin, pull.Value.ProjectID, pull.Value.ID, deliveryhandler.RepairInput{Changes: run.Changes, Round: run}); err != nil {
		// A commit whose answer was lost may be on the branch: it is read back, never published again.
		if codeOf(err) == domain.OutcomeUnknown {
			return l.mark(ctx, pull, ciRepairField, cstore.PullStateOutcomeUnknown, commitUnclear+" 다시 보내지 않습니다.")
		}
		// A stop that arrived right before sending pauses the publication instead of leaving it to people.
		current, err := deliveryrecords.Require[cstore.PullsClass](ctx, c, "pulls", pull.Value.ID)
		if err != nil {
			return err
		}
		if paused, err := l.paused(ctx, current); err != nil || paused {
			return err
		}
		return l.mark(ctx, pull, ciRepairField, cstore.Unresolved, "CI 수정 결과를 PR에 게시하지 못해 사람에게 남깁니다.")
	}
	return nil
}

// unclearCommit reports whether a Milo commit on the pull request — an integration or CI repair commit that
// started sending — still waits for its outcome; its head is then not taken for a person's (see
// deliveryhandler.Delivery.SettleCommit).
func (l *Landing) unclearCommit(ctx context.Context, pull *cstore.PullsClass) (bool, error) {
	operations, err := deliveryrecords.ListValues[cstore.Operation](ctx, l.ctx, "operations", &pull.ProjectID)
	if err != nil {
		return false, err
	}
	return slices.ContainsFunc(operations, func(operation *cstore.Operation) bool {
		return (operation.Kind == cstore.Integrate || operation.Kind == cstore.CiRepair) && operation.TargetID == pull.ID &&
			(operation.State == cstore.OperationStateUnknown || (operation.State == cstore.OperationStateSent && operation.TransmissionStarted))
	}), nil
}

// Resolved integrates a finished conflict-resolution round: only when every registered check passed and no
// conflict marker is left, onto the exact tip and head the round was admitted for, and while the request still
// stands behind the pull request's change. A round that crossed its isolation leaves the head to people for
// manual review, and so does a task whose work instructions failed to render, which the same pinned template
// would fail again on every pass.
func (l *Landing) Resolved(ctx context.Context, admin *cstore.User, run *cstore.RunsClass) error {
	task := run.PullTask
	if run.Kind != cstore.PullLand || task == nil {
		return nil
	}
	pull, err := deliveryrecords.Get[cstore.PullsClass](ctx, l.ctx, "pulls", task.PullID)
	if err != nil || pull == nil || pull.Value.Remote.State != cstore.Open || pull.Value.Remote.HeadSHA != task.HeadSHA {
		return err
	}
	if crossedIsolation(run) {
		return l.mark(ctx, pull, landingField, cstore.Unresolved, isolationLeft)
	}
	if paused, err := l.paused(ctx, pull); err != nil || paused {
		return err
	}
	if run.Stage == "template_error" {
		return l.mark(ctx, pull, landingField, cstore.Unresolved, templateLeftLanding)
	}
	markers := slices.ContainsFunc(run.Changes, func(change cstore.FileChange) bool {
		return change.Content != nil && change.Encoding == cstore.Utf8 &&
			(strings.Contains(*change.Content, deliveryhandler.ConflictStart) || strings.Contains(*change.Content, deliveryhandler.ConflictEnd))
	})
	// A round that did not finish (cancelled, unknown, a missing tool) proves nothing about the conflict: the
	// next pass considers the pull request again within the remaining allowance.
	if run.Status != cstore.RunStatusCompleted {
		return nil
	}
	if !domain.RecordedChecksPassed(run.Profile.Checks, run.Checks) || markers || len(run.Changes) == 0 {
		reason := "충돌 해결 결과가 등록 검사를 통과하지 못했습니다."
		if markers {
			reason = "충돌 표시가 남아 통합하지 않았습니다."
		}
		return l.mark(ctx, pull, landingField, cstore.Unresolved, reason)
	}
	_, err = l.delivery.Integrate(ctx, admin, pull.Value.ProjectID, pull.Value.ID,
		deliveryhandler.IntegrateInput{TargetSHA: task.BaseSHA, Changes: run.Changes, Round: run})
	return err
}

// paused reports whether the pull request's request does not stand behind its change now (see
// deliveryhandler.PullWorkStops); the reason is then recorded as paused on what Milo leaves undone for the
// head: its failing required CI and its integration of a moved target.
func (l *Landing) paused(ctx context.Context, pull *Pull) (bool, error) {
	c := l.ctx
	delivered, err := deliveryrecords.RequireValue[cstore.RunsClass](ctx, c, "runs", pull.Value.RunID)
	if err != nil {
		return false, err
	}
	stops, err := deliveryhandler.PullWorkStops(ctx, c.Store, l.tickets, delivered, false)
	if err != nil || len(stops) == 0 {
		return false, err
	}
	project, err := deliveryrecords.RequireValue[cstore.Project](ctx, c, "projects", pull.Value.ProjectID)
	if err != nil {
		return false, err
	}
	profile, err := deliveryrecords.RequireValue[cstore.Profile](ctx, c, "profiles", project.ProfileID)
	if err != nil {
		return false, err
	}
	return true, l.pause(ctx, pull, profile, deliveryhandler.PullWorkReason(stops))
}

// pause records reason as paused for the head's failing required CI and its integration of a moved target. A
// Milo commit whose outcome is still unclear keeps showing that: it is read back whether paused or not.
func (l *Landing) pause(ctx context.Context, pull *Pull, profile *cstore.Profile, reason string) error {
	value := pull.Value
	head := value.Remote.HeadSHA
	repair, repairRecorded := value.CiRepair.Get()
	landing, landingRecorded := value.Landing.Get()
	if len(failingRequired(profile, &value.Remote)) > 0 && !externalPassed(profile, &value.Remote) &&
		!(repairRecorded && repair.HeadSHA == head && repair.State == cstore.PullStateOutcomeUnknown) {
		if err := l.mark(ctx, pull, ciRepairField, cstore.PullStatePaused, reason); err != nil {
			return err
		}
	}
	if behind(&value.Remote) && !(landingRecorded && landing.HeadSHA == head && landing.State == cstore.PullStateOutcomeUnknown) {
		return l.mark(ctx, pull, landingField, cstore.PullStatePaused, reason)
	}
	return nil
}

// unpause clears what an earlier pass paused once the request stands behind the change again; answers the
// pull request as it is then.
func (l *Landing) unpause(ctx context.Context, pull *Pull) (*Pull, error) {
	repair, repairRecorded := pull.Value.CiRepair.Get()
	landing, landingRecorded := pull.Value.Landing.Get()
	if !(repairRecorded && repair.State == cstore.PullStatePaused) && !(landingRecorded && landing.State == cstore.PullStatePaused) {
		return pull, nil
	}
	c := l.ctx
	var stored *Pull
	err := c.Store.Atomic(ctx, func(ctx context.Context) error {
		current, err := deliveryrecords.Require[cstore.PullsClass](ctx, c, "pulls", pull.Value.ID)
		if err != nil {
			return err
		}
		kept := func(key string) any {
			value := deliveryrecords.Member(current.Object, key)
			if deliveryrecords.Nullish(value) || deliveryrecords.Member(value, "state") == string(cstore.PullStatePaused) {
				return nil
			}
			return value
		}
		stored, err = deliveryrecords.Put[cstore.PullsClass](ctx, c, "pulls", current.Object.Clone().Set("ciRepair", kept("ciRepair")).
			Set("landing", kept("landing")).Set("updatedAt", c.Now()), current.Value.Revision)
		return err
	})
	return stored, err
}

// mark records why the integration (landing) or CI repair (ciRepair) of the head pull was judged on is left to
// a person, while that head is still the recorded one. A head that moved meanwhile (a person's push a refused
// publication read back) is not the one judged: nothing is recorded for it, and the next pass judges it by its
// own state.
func (l *Landing) mark(ctx context.Context, pull *Pull, at field, state cstore.PullState, reason string) error {
	recorded := deliveryrecords.Member(pull.Object, string(at))
	if deliveryrecords.Member(recorded, "headSha") == pull.Value.Remote.HeadSHA && deliveryrecords.Member(recorded, "state") == string(state) &&
		(state != cstore.PullStatePaused || deliveryrecords.Member(recorded, "reason") == reason) {
		return nil
	}
	c := l.ctx
	return c.Store.Atomic(ctx, func(ctx context.Context) error {
		current, err := deliveryrecords.Require[cstore.PullsClass](ctx, c, "pulls", pull.Value.ID)
		if err != nil {
			return err
		}
		if current.Value.Remote.HeadSHA != pull.Value.Remote.HeadSHA {
			return nil
		}
		_, err = deliveryrecords.Put[cstore.PullsClass](ctx, c, "pulls", current.Object.Clone().
			Set(string(at), jsjson.Obj("headSha", current.Value.Remote.HeadSHA, "state", string(state), "reason", reason)).
			Set("updatedAt", c.Now()), current.Value.Revision)
		return err
	})
}

// unmarkFlaky clears what a pass recorded when every failing required CI of the head was flaky, once that no
// longer holds; any other record stays.
func (l *Landing) unmarkFlaky(ctx context.Context, pull *Pull) error {
	if recorded, ok := pull.Value.CiRepair.Get(); !ok || recorded.HeadSHA != pull.Value.Remote.HeadSHA || recorded.Reason != flakyLeft {
		return nil
	}
	c := l.ctx
	return c.Store.Atomic(ctx, func(ctx context.Context) error {
		current, err := deliveryrecords.Require[cstore.PullsClass](ctx, c, "pulls", pull.Value.ID)
		if err != nil {
			return err
		}
		recorded, ok := current.Value.CiRepair.Get()
		if !ok || recorded.HeadSHA != current.Value.Remote.HeadSHA || recorded.Reason != flakyLeft {
			return nil
		}
		_, err = deliveryrecords.Put[cstore.PullsClass](ctx, c, "pulls", current.Object.Clone().Set("ciRepair", nil).Set("updatedAt", c.Now()),
			current.Value.Revision)
		return err
	})
}

// recordRerun records the head's single CI re-run, and the head once among the re-run heads (the latest 20
// kept). With actor, the outcome of a sent re-run is audited in the same transaction when the provider re-ran
// anything.
func (l *Landing) recordRerun(ctx context.Context, pullID, head string, rerun *jsjson.Object, actor *cstore.User) error {
	c := l.ctx
	return c.Store.Atomic(ctx, func(ctx context.Context) error {
		current, err := deliveryrecords.Require[cstore.PullsClass](ctx, c, "pulls", pullID)
		if err != nil {
			return err
		}
		heads := current.Value.CiReruns
		if !slices.Contains(heads, head) {
			heads = append(slices.Clone(heads), head)
		}
		if _, err := deliveryrecords.Put[cstore.PullsClass](ctx, c, "pulls", current.Object.Clone().Set("ciReruns", deliveryrecords.StringValues(lastOf(heads, 20))).
			Set("ciRerun", rerun).Set("updatedAt", c.Now()), current.Value.Revision); err != nil {
			return err
		}
		if names, _ := deliveryrecords.Member(rerun, "rerun").([]any); actor != nil && len(names) > 0 {
			return c.Store.Audit(ctx, current.Value.ProjectID, actor.ID, "pull.ci_rerun", pullID, c.Now())
		}
		return nil
	})
}

// recordRepairHead records head once among the heads Milo opened a CI repair round for (the latest 20 kept).
func (l *Landing) recordRepairHead(ctx context.Context, pullID, head string) error {
	c := l.ctx
	return c.Store.Atomic(ctx, func(ctx context.Context) error {
		current, err := deliveryrecords.Require[cstore.PullsClass](ctx, c, "pulls", pullID)
		if err != nil || slices.Contains(current.Value.CiRepairs, head) {
			return err
		}
		heads := append(slices.Clone(current.Value.CiRepairs), head)
		_, err = deliveryrecords.Put[cstore.PullsClass](ctx, c, "pulls", current.Object.Clone().Set("ciRepairs", deliveryrecords.StringValues(lastOf(heads, 20))).
			Set("updatedAt", c.Now()), current.Value.Revision)
		return err
	})
}

// allowed reports whether the request that delivered the pull request has allowance left for its landing:
// active time and rounds, counted over the project's runs (read when nil).
func (l *Landing) allowed(ctx context.Context, pull *cstore.PullsClass, runs []*cstore.RunsClass) (bool, error) {
	c := l.ctx
	delivered, err := deliveryrecords.RequireValue[cstore.RunsClass](ctx, c, "runs", pull.RunID)
	if err != nil {
		return false, err
	}
	if runs == nil {
		if runs, err = deliveryrecords.ListValues[cstore.RunsClass](ctx, c, "runs", &pull.ProjectID); err != nil {
			return false, err
		}
	}
	allowance := budget.RunBudget(delivered)
	activeMS, rounds, err := budget.Usage(runs, delivered, float64(c.Now()))
	if err != nil {
		return false, err
	}
	return activeMS < allowance.Limits.ActiveMS && rounds < allowance.Limits.Rounds, nil
}
