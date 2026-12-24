package baseline

import (
	cstore "github.com/haandol/milo/server/internal/contract/store"

	"github.com/haandol/milo/server/internal/domain"
)

// JudgedUnknown is the judged tier of a case without an evidence-backed judgment: the review stopped, or an
// unknown perspective alone made it high.
const JudgedUnknown cstore.PullTierLabel = "unknown"

// ClassificationObservation is one product-evaluation case: the review tier its assignee confirmed before the
// evaluation and the judged tier, low, medium, high or JudgedUnknown. No contract states this case; it exists
// only for the evaluation.
type ClassificationObservation struct {
	ID              string               `json:"id"`
	Expected        cstore.PullTierLabel `json:"expected"`
	Judged          cstore.PullTierLabel `json:"judged"`
	UsedForTraining bool                 `json:"usedForTraining"`
	HumanConfirmed  bool                 `json:"humanConfirmed"`
}

// ClassificationEvaluation is the product evaluation's measurement of a population of cases.
type ClassificationEvaluation struct {
	Population           int     `json:"population"`
	Low                  int     `json:"low"`
	Medium               int     `json:"medium"`
	High                 int     `json:"high"`
	Under                int     `json:"under"`
	Over                 int     `json:"over"`
	Unknown              int     `json:"unknown"`
	Valid                bool    `json:"valid"`
	LowRecall            float64 `json:"lowRecall"`
	OverRate             float64 `json:"overRate"`
	RequiredMet          bool    `json:"requiredMet"`
	ImprovementTargetMet bool    `json:"improvementTargetMet"`
}

// EvaluateClassification measures review tiers on the product evaluation's 40 human-confirmed cases kept apart
// from derivation: 20 low and 20 medium or high with at least one of each, every id distinct. It passes only
// with no under-tier and at least one low case judged low, so judging everything high fails. Low recall is
// measured over the 20 low cases and the over-tier ratio over all 40, with unknown judgments kept in both
// denominators; the improvement target is a low recall of at least 0.6.
func EvaluateClassification(observations []ClassificationObservation) ClassificationEvaluation {
	result := ClassificationEvaluation{Population: len(observations)}
	ids := map[string]bool{}
	confirmed := true
	lowJudgedLow := 0
	for _, row := range observations {
		switch row.Expected {
		case cstore.PullTierLabelLow:
			result.Low++
		case cstore.PullTierLabelMedium:
			result.Medium++
		case cstore.PullTierLabelHigh:
			result.High++
		}
		ids[row.ID] = true
		confirmed = confirmed && row.HumanConfirmed && !row.UsedForTraining
		if row.Judged == JudgedUnknown {
			result.Unknown++
			continue
		}
		if domain.TierAbove(row.Expected, row.Judged) {
			result.Under++
		}
		if domain.TierAbove(row.Judged, row.Expected) {
			result.Over++
		}
		if row.Expected == cstore.PullTierLabelLow && row.Judged == cstore.PullTierLabelLow {
			lowJudgedLow++
		}
	}
	result.Valid = len(observations) == 40 && result.Low == 20 && result.Medium+result.High == 20 &&
		result.Medium >= 1 && result.High >= 1 && len(ids) == 40 && confirmed
	result.LowRecall = float64(lowJudgedLow) / 20
	result.OverRate = float64(result.Over) / 40
	result.RequiredMet = result.Valid && result.Under == 0 && lowJudgedLow >= 1
	result.ImprovementTargetMet = result.Valid && result.LowRecall >= 0.6
	return result
}
