package profilehandler

import (
	"context"

	profiledomain "github.com/haandol/milo/server/internal/api/features/profile/domain"
	"github.com/haandol/milo/server/internal/api/platform"
	rt "github.com/haandol/milo/server/internal/contract/runtime"
	cstore "github.com/haandol/milo/server/internal/contract/store"
	"github.com/haandol/milo/server/internal/domain"
	"github.com/haandol/milo/server/internal/domain/factory"
	"github.com/haandol/milo/server/internal/jsjson"
)

// DraftUnverified is why a draft project's candidate cannot be adopted as complete: its definition candidate is
// missing.
const DraftUnverified = "팩토리 정의 초안을 기준선 커밋에서 검증하지 못해 팩토리 정의 후보가 없습니다. 기준선을 다시 준비해야 합니다."

// RepositoryUnverified is why a candidate of a commit with its own definition lacks the evidence it needs.
const RepositoryUnverified = "기준선 커밋의 MILO.md 검사를 확인한 결과가 없습니다. 기준선을 다시 준비해야 합니다."

// draftRevisionGone is why a draft revision a baseline run fixed cannot be verified.
const draftRevisionGone = "이 실행이 고정한 초안 개정을 찾을 수 없습니다."

// PlanKind is what a baseline run does with its factory definition.
type PlanKind string

// The plan kinds: Verify runs the definition's checks; Invalid is a definition with errors, or a draft
// revision that is no longer kept, which nothing runs for.
const (
	Verify  PlanKind = "verify"
	Invalid PlanKind = "invalid"
)

// VerificationPlan is what a baseline run verifies, fixed by the run alone so its dispatch and its acceptance
// agree: the commit's own MILO.md, or, when the commit has none, the draft revision the run fixed when it was
// admitted. A Verify plan carries the text and what the runner receives (Input): the checks the definition
// would register over the run's profile, and the language tools and after_create hook that prepare them. An
// Invalid plan carries the source, the digest and the problems.
type VerificationPlan struct {
	Kind     PlanKind
	Text     string
	Input    rt.FactoryVerificationInput
	Source   cstore.BaselineFactoryVerificationSource
	Digest   string
	Problems []string
}

// InputObject is the runner's verification input as the TypeScript server sends it: source, digest, checks,
// then afterCreate, hookTimeoutMs and tools when set.
func (p *VerificationPlan) InputObject() *jsjson.Object {
	checks := make([]any, len(p.Input.Checks))
	for i, check := range p.Input.Checks {
		object := checkObject(check.Name, check.Command)
		if check.TimeoutMS != nil {
			object.Set("timeoutMs", float64(*check.TimeoutMS))
		}
		checks[i] = object
	}
	object := jsjson.Obj("source", string(p.Input.Source), "digest", p.Input.Digest, "checks", checks)
	if p.Input.AfterCreate != nil {
		object.Set("afterCreate", *p.Input.AfterCreate)
	}
	if p.Input.HookTimeoutMS != nil {
		object.Set("hookTimeoutMs", float64(*p.Input.HookTimeoutMS))
	}
	if len(p.Input.Tools) > 0 {
		tools := jsjson.NewObject()
		for _, entry := range p.Input.Tools {
			tools.Set(entry.Key, entry.Value)
		}
		object.Set("tools", tools)
	}
	return object
}

func checkObject(name string, command []string) *jsjson.Object {
	items := make([]any, len(command))
	for i, part := range command {
		items[i] = part
	}
	return jsjson.Obj("name", name, "command", items)
}

// FactoryVerificationPlan is the verification plan of a baseline run over the snapshot of its commit; nil for
// a run of another kind, and for a commit without MILO.md when the run fixed no draft.
func FactoryVerificationPlan(ctx context.Context, s platform.StateStore, run *cstore.RunsClass, snapshot rt.RuntimeSnapshot) (*VerificationPlan, error) {
	if run.Kind != cstore.RunKindBaseline {
		return nil, nil
	}
	var file *rt.RuntimeSnapshotFile
	for i := range snapshot.Files {
		if snapshot.Files[i].Path == domain.FactoryPath {
			file = &snapshot.Files[i]
			break
		}
	}
	var source cstore.BaselineFactoryVerificationSource
	var text string
	switch fixed, drafted := run.FactoryDraft.Get(); {
	case file != nil:
		source = cstore.Repository
		read, ok := profiledomain.DefinitionText(*file)
		if !ok {
			return &VerificationPlan{Kind: Invalid, Source: source, Digest: file.Digest,
				Problems: []string{profiledomain.UnreadableDefinition}}, nil
		}
		text = read
	case drafted:
		source = cstore.BaselineFactoryVerificationSourceDraft
		draft, err := FactoryDraftAt(ctx, s, run.ProjectID, int64(fixed.Revision))
		if err != nil {
			return nil, err
		}
		if draft == nil || draft.Digest != fixed.Digest {
			return &VerificationPlan{Kind: Invalid, Source: source, Digest: fixed.Digest,
				Problems: []string{draftRevisionGone}}, nil
		}
		text = draft.Text
	default:
		return nil, nil
	}
	digest := platform.Hash(text)
	parsed, problems := profiledomain.ParseFactoryDefinition(text, cstore.Product)
	if problems != nil {
		return &VerificationPlan{Kind: Invalid, Source: source, Digest: digest, Problems: problems}, nil
	}
	definition := parsed.Definition
	// What the definition would register over the run's profile: a key it leaves out keeps the profile's value.
	var checks []rt.Check
	if definition.Checks.Present {
		checks = definition.Checks.Value
	} else {
		for _, check := range run.Profile.Checks {
			checks = append(checks, domain.RegisteredCheck(check))
		}
	}
	var inherited cstore.ProfileFactory
	if run.Profile.Factory != nil {
		inherited = *run.Profile.Factory
	}
	_, settings := factory.FactoryDefinitionParts(definition, inherited)
	input := rt.FactoryVerificationInput{Source: rt.FactoryVerificationInputSource(source), Digest: digest, Checks: []rt.Check{}}
	for _, check := range checks {
		// The runner is sent each check's name, command and time limit (InputObject); its kind stays here for the
		// checks that pass to keep.
		input.Checks = append(input.Checks, rt.Check{Name: check.Name, Command: append([]string{}, check.Command...), Kind: check.Kind, TimeoutMS: check.TimeoutMS})
	}
	if hooks := settings.Hooks; hooks != nil {
		if hooks.AfterCreate != nil && *hooks.AfterCreate != "" {
			after := *hooks.AfterCreate
			input.AfterCreate = &after
		}
		if hooks.TimeoutMS != nil && *hooks.TimeoutMS != 0 {
			timeout := int64(*hooks.TimeoutMS)
			input.HookTimeoutMS = &timeout
		}
	}
	if len(settings.Tools) > 0 {
		input.Tools = append(rt.Record[string]{}, settings.Tools...)
	}
	return &VerificationPlan{Kind: Verify, Text: text, Input: input, Source: source, Digest: digest}, nil
}

// SameCheck reports whether two checks are the same registered check: the same name and the same command.
func SameCheck(a, b rt.Check) bool {
	return domain.CheckIdentity(a.Name, a.Command) == domain.CheckIdentity(b.Name, b.Command)
}

// answers reports whether a runner answer verified exactly the plan's definition and checks, in order, each
// passed without a reason or excluded with one.
func answers(input rt.FactoryVerificationInput, output *rt.FactoryVerificationOutput) bool {
	if output == nil || output.Digest != input.Digest || len(output.Checks) != len(input.Checks) {
		return false
	}
	for i, check := range output.Checks {
		if !SameCheck(rt.Check{Name: check.Name, Command: check.Command}, input.Checks[i]) ||
			(check.Status == rt.FactoryVerificationOutputCheckStatusPassed) != (check.Reason == nil) {
			return false
		}
	}
	return true
}

// HookKeeper is what a run keeps of one reported preparation step (the runs feature's StoredHook over the
// store's redaction): redacted against the project's secrets and truncated, or nil for one it does not keep.
type HookKeeper func(ctx context.Context, projectID string, hook *rt.HookResult) (*cstore.HookResult, error)

// AcceptedVerification is what a baseline candidate records of its definition's verification: the
// verification (nil for none) and the MILO.md change (nil for none), each as the baseline record keeps it, the
// checks the harness guidance must then state, and the conflicts that keep the candidate from being complete.
type AcceptedVerification struct {
	Verification *jsjson.Object
	Change       *jsjson.Object
	Registered   []cstore.DevelopmentCheck
	Conflicts    []string
}

// verificationObject is a verification record in the key order the TypeScript server writes it (candidate
// before noChecks unless candidateLast).
func verificationObject(source cstore.BaselineFactoryVerificationSource, digest string, status cstore.BaselineFactoryVerificationStatus,
	problems []string, preparation, checks []any, candidate, noChecks, candidateLast bool) *jsjson.Object {
	listed := make([]any, len(problems))
	for i, problem := range problems {
		listed[i] = problem
	}
	object := jsjson.Obj("source", string(source), "digest", digest, "status", string(status), "problems", listed,
		"preparation", preparation, "checks", checks)
	if candidateLast {
		return object.Set("noChecks", noChecks).Set("candidate", candidate)
	}
	return object.Set("candidate", candidate).Set("noChecks", noChecks)
}

// AcceptedFactoryVerification is the verification a baseline candidate records from its run's answer (nil for
// none), inside the acceptance transaction. A draft's verification adds the MILO.md candidate of the checks
// that passed to the changes, whose checks the harness guidance must then state as well (Registered); a
// commit's own definition is only evidence and its file stays as it is. Preparation output is redacted against
// the project's secrets and truncated before it is stored (keep); check output never reached the control
// service. A draft that could not be verified, or a commit definition the run returned no result for, is a
// conflict, so the candidate is never adopted as complete without its evidence; a commit definition with
// errors is shown with them, as nothing could run.
func AcceptedFactoryVerification(ctx context.Context, s platform.StateStore, run *cstore.RunsClass, snapshot rt.RuntimeSnapshot,
	output *rt.FactoryVerificationOutput, keep HookKeeper) (AcceptedVerification, error) {
	none := AcceptedVerification{Registered: []cstore.DevelopmentCheck{}, Conflicts: []string{}}
	plan, err := FactoryVerificationPlan(ctx, s, run, snapshot)
	if err != nil || plan == nil {
		return none, err
	}
	if plan.Kind == Invalid {
		accepted := none
		accepted.Verification = verificationObject(plan.Source, plan.Digest, cstore.BaselineFactoryVerificationStatusInvalid,
			plan.Problems, []any{}, []any{}, false, true, false)
		if plan.Source == cstore.BaselineFactoryVerificationSourceDraft {
			accepted.Conflicts = []string{DraftUnverified}
		}
		return accepted, nil
	}
	input := plan.Input
	unverified := RepositoryUnverified
	if plan.Source == cstore.BaselineFactoryVerificationSourceDraft {
		unverified = DraftUnverified
	}
	if !answers(input, output) {
		missing := none
		missing.Verification = verificationObject(plan.Source, input.Digest, cstore.BaselineFactoryVerificationStatusMissing, []string{}, []any{}, []any{}, false, true, false)
		missing.Conflicts = []string{unverified}
		return missing, nil
	}
	preparation := []any{}
	for i := range output.Preparation {
		kept, err := keep(ctx, run.ProjectID, &output.Preparation[i])
		if err != nil {
			return none, err
		}
		if kept != nil && (kept.Hook == cstore.HookResultHookInstallTools || kept.Hook == cstore.HookResultHookAfterCreate) {
			preparation = append(preparation, jsjson.Obj("hook", string(kept.Hook), "status", string(kept.Status),
				"durationMs", kept.DurationMS, "output", kept.Output))
		}
	}
	checks := make([]any, len(output.Checks))
	passed := []cstore.DevelopmentCheck{}
	var excluded []cstore.FactoryCheckVerification
	for i, check := range output.Checks {
		var reason, exitCode any
		if check.Reason != nil {
			reason = string(*check.Reason)
		}
		if check.ExitCode != nil {
			exitCode = float64(*check.ExitCode)
		}
		object := checkObject(check.Name, check.Command)
		checks[i] = object.Set("status", string(check.Status)).Set("reason", reason).Set("step", string(check.Step)).
			Set("exitCode", exitCode).Set("durationMs", float64(check.DurationMS))
		switch check.Status {
		case rt.FactoryVerificationOutputCheckStatusPassed:
			registered := domain.StoredCheck(input.Checks[i])
			registered.Command = append([]string{}, check.Command...)
			passed = append(passed, registered)
		case rt.FactoryVerificationOutputCheckStatusExcluded:
			verification := cstore.FactoryCheckVerification{Name: check.Name, Command: check.Command,
				Status: cstore.FactoryCheckVerificationStatusExcluded}
			if check.Reason != nil {
				r := cstore.FactoryCheckVerificationReason(*check.Reason)
				verification.Reason = &r
			}
			excluded = append(excluded, verification)
		}
	}
	verified := func(candidate bool) *jsjson.Object {
		return verificationObject(plan.Source, input.Digest, cstore.BaselineFactoryVerificationStatusVerified, []string{}, preparation, checks, candidate, len(passed) == 0, true)
	}
	if plan.Source == cstore.Repository {
		accepted := none
		accepted.Verification = verified(false)
		return accepted, nil
	}
	definition, ok := VerifiedDefinition(plan.Text, passed, excluded)
	if !ok {
		accepted := none
		accepted.Verification = verified(false)
		accepted.Conflicts = []string{DraftUnverified}
		return accepted, nil
	}
	return AcceptedVerification{
		Verification: verified(true),
		Change:       jsjson.Obj("path", domain.FactoryPath, "content", definition, "encoding", "utf8", "artifact", "preparation"),
		Registered:   passed,
		Conflicts:    []string{},
	}, nil
}
