package automation

import (
	"context"

	"github.com/haandol/milo/server/internal/api/features/delivery/records"
	reviewdomain "github.com/haandol/milo/server/internal/api/features/review/domain"
	cstore "github.com/haandol/milo/server/internal/contract/store"
	"github.com/haandol/milo/server/internal/jsjson"
)

// ActiveRubric is the project's active rubric revision: its id and revision, and its rubric and validated
// review as the policy record stores them (JSON values in the stored key order; ValidatedReview nil for none).
type ActiveRubric struct {
	ID              string
	Revision        float64
	Rubric          any
	ValidatedReview any
}

// Object is the active rubric as core's ActiveRubric: id, revision, rubric, validatedReview.
func (r *ActiveRubric) Object() *jsjson.Object {
	if r == nil {
		return nil
	}
	return jsjson.Obj("id", r.ID, "revision", r.Revision, "rubric", r.Rubric, "validatedReview", orNull(r.ValidatedReview))
}

// Value is the active rubric as its contract value.
func (r *ActiveRubric) Value() (*cstore.ActiveRubric, error) {
	if r == nil {
		return nil, nil
	}
	var value cstore.ActiveRubric
	if err := deliveryrecords.DecodeJSON(r.Object(), &value); err != nil {
		return nil, err
	}
	return &value, nil
}

// Ineligibility is why a pull request gets no tier processing now; Stopped for a cancelled run or request,
// whose pull request stays high with the reason instead of losing its judgment.
type Ineligibility struct {
	Reason  string
	Stopped bool
}

// taskState is where the review or re-check of one exact state stands.
type taskState string

const (
	taskPending taskState = "pending"
	taskDone    taskState = "done"
	taskStopped taskState = "stopped"
)

// taskOutcome is the review or re-check for exactly one state: finished, still pending, or unable to start or
// finish (with why; run nil when none was admitted).
type taskOutcome struct {
	state  taskState
	run    *Run
	reason string
}

// requestBasis is the judgment a review request or approval rule is written for, or (At nil) the hold of a
// head that is not judged yet; Announce false sets the CodeCommit rule alone and names nobody (nil is true).
type requestBasis struct {
	Tier        cstore.PullTierLabel
	Fingerprint string
	At          *float64
	Announce    *bool
}

// rule is the basis as the judgment a rule write of Milo's was made for.
func (b requestBasis) rule() reviewdomain.RuleBasis {
	return reviewdomain.RuleBasis{Tier: b.Tier, Fingerprint: b.Fingerprint, At: b.At}
}

// announces reports whether the request names its reviewers.
func (b requestBasis) announces() bool { return b.Announce == nil || *b.Announce }

// judgmentBasis is the basis of a judgment's own request.
func judgmentBasis(judgment *cstore.PullTierJudgment) requestBasis {
	at := judgment.At
	return requestBasis{Tier: judgment.Tier, Fingerprint: judgment.Fingerprint, At: &at}
}

// reviewerName is a reviewer a request names, as the project registered them.
type reviewerName struct {
	Identity    string
	DisplayName string
}

// holdRuleResult is the rule a hold of a head sets: the approvals, the pool, and whether the pool is the
// head's qualified reviewers.
type holdRuleResult struct {
	required  float64
	reviewers []reviewerName
	qualified bool
}

// ValidationProgress is what a validation recorded on its control job so a later dispatcher pass continues
// where it stopped: the cases judged so far, the review revision they used, the case review under way (its
// execution and when it started) and the executions whose outcomes are recorded.
type ValidationProgress struct {
	Rows     []cstore.TierValidationRow
	Used     *cstore.ReviewRevision
	WorkID   *string
	Since    *float64
	Consumed []string
}

// Object is the progress as a control job keeps it: rows, used, workId, since, consumed.
func (p ValidationProgress) Object() *jsjson.Object {
	rows := make([]any, len(p.Rows))
	for i := range p.Rows {
		rows[i] = rowObject(&p.Rows[i])
	}
	var used any
	if p.Used != nil {
		used = revisionObject(p.Used)
	}
	var since any
	if p.Since != nil {
		since = *p.Since
	}
	return jsjson.Obj("rows", rows, "used", used, "workId", nullText(p.WorkID), "since", since,
		"consumed", deliveryrecords.StringValues(p.Consumed))
}

// ValidationStep is the control job a validation runs in: the progress an earlier pass recorded (nil for
// none), the end of the job's step (nil never ends) and how progress is recorded on the job.
type ValidationStep struct {
	Progress *ValidationProgress
	Detach   context.Context
	Record   func(ctx context.Context, progress ValidationProgress) error
}

// rowObject is a validation row as a policy keeps it: exampleId, expected, judged, outcome, reasons.
func rowObject(row *cstore.TierValidationRow) *jsjson.Object {
	return jsjson.Obj("exampleId", row.ExampleID, "expected", string(row.Expected), "judged", string(row.Judged),
		"outcome", string(row.Outcome), "reasons", deliveryrecords.StringValues(row.Reasons))
}

// revisionObject is a review revision as Milo writes one: profileId, profileRevision, model.
func revisionObject(revision *cstore.ReviewRevision) *jsjson.Object {
	return jsjson.Obj("profileId", revision.ProfileID, "profileRevision", revision.ProfileRevision, "model", revision.Model)
}

// ontologyState is the adopted model for a pull request's target: the adopted ontology's concepts and business
// model (nil while none is adopted), the review's ontology input (nil unless ready), whether the model confirms
// every touched element, and whether a pending re-evaluation or an unconfirmed touched concept leaves its
// meaning unconfirmed.
type ontologyState struct {
	ontology    *jsjson.Object
	input       *jsjson.Object
	ready       bool
	unconfirmed bool
}
