package runner

import (
	contract "github.com/haandol/milo/server/internal/contract/runtime"
	"github.com/haandol/milo/server/internal/runtime/sandbox"
)

// Only the stage decides the reasoning effort of a model process (docs/adr/platform/runtime 0001). High: the
// answer steers or gates later work directly. Medium: the runner or a person checks it before it takes effect.
const (
	planEffort        = sandbox.EffortHigh
	probeWriterEffort = sandbox.EffortMedium
	judgeEffort       = sandbox.EffortHigh
	// assessEffort is the effort of a pull request review and of a verification of tier criteria.
	assessEffort = sandbox.EffortHigh
)

// stageEffort is the effort of a run's own stage, with every step of its workflow.
func stageEffort(kind contract.RuntimeReviewEvidenceSessionProfileStage) sandbox.Effort {
	switch kind {
	case contract.RuntimeReviewEvidenceSessionProfileStageDecision,
		contract.RuntimeReviewEvidenceSessionProfileStageBaseline,
		contract.RuntimeReviewEvidenceSessionProfileStageOntology,
		contract.RuntimeReviewEvidenceSessionProfileStageReview:
		return sandbox.EffortMedium
	}
	return sandbox.EffortHigh
}
