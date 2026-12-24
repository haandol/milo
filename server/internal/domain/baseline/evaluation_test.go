package baseline

import (
	"strconv"
	"testing"

	cstore "github.com/haandol/milo/server/internal/contract/store"
)

// Ported from tests/evaluation.test.ts: bounded evaluation claims.

const (
	low    = cstore.PullTierLabelLow
	medium = cstore.PullTierLabelMedium
	high   = cstore.PullTierLabelHigh
)

// population is the fixed forty-case population: 20 low, then 10 medium and 10 high, every one judged as
// confirmed.
func population() []ClassificationObservation {
	rows := make([]ClassificationObservation, 40)
	for i := range rows {
		expected := high
		if i < 20 {
			expected = low
		} else if i < 30 {
			expected = medium
		}
		rows[i] = ClassificationObservation{ID: strconv.Itoa(i), Expected: expected, Judged: expected, HumanConfirmed: true}
	}
	return rows
}

func TestLowRecallAndOverRateKeepUnknownInTheDenominators(t *testing.T) {
	// 'measures low recall over 20 and the over-tier ratio over 40, keeping unknown in the denominators'
	rows := population()
	for i := 12; i < 20; i++ {
		rows[i].Judged = medium
	}
	rows[20].Judged = high
	rows[0].Judged = JudgedUnknown
	got := EvaluateClassification(rows)
	want := ClassificationEvaluation{
		Population: 40, Low: 20, Medium: 10, High: 10, Under: 0, Over: 9, Unknown: 1, Valid: true,
		LowRecall: 11.0 / 20, OverRate: 9.0 / 40, RequiredMet: true, ImprovementTargetMet: false,
	}
	if got != want {
		t.Errorf("%+v", got)
	}
	rows[0].Judged = low
	if got := EvaluateClassification(rows); got.LowRecall != 0.6 || !got.ImprovementTargetMet {
		t.Errorf("%+v", got)
	}
}

func TestAnyUnderTierFails(t *testing.T) {
	// 'fails on any under-tier, including a high case judged medium'
	rows := population()
	rows[35].Judged = medium
	if got := EvaluateClassification(rows); got.Under != 1 || got.RequiredMet {
		t.Errorf("%+v", got)
	}
	rows[35].Judged = high
	rows[25].Judged = low
	if got := EvaluateClassification(rows); got.Under != 1 || got.RequiredMet {
		t.Errorf("%+v", got)
	}
}

func TestAllHighShortcutFails(t *testing.T) {
	// 'rejects the all-high shortcut: a low case must be judged low'
	rows := population()
	for i := range rows {
		rows[i].Judged = high
	}
	got := EvaluateClassification(rows)
	if got.Under != 0 || got.Over != 30 || got.LowRecall != 0 || got.OverRate != 30.0/40 || got.RequiredMet {
		t.Errorf("%+v", got)
	}
	rows[0].Judged = low
	if !EvaluateClassification(rows).RequiredMet {
		t.Error("one low case judged low does not pass")
	}
}

func TestInvalidSamples(t *testing.T) {
	// 'is no valid sample without a medium or a high case, or with reused or unconfirmed cases'
	noHigh := population()
	for i := range noHigh {
		if noHigh[i].Expected == high {
			noHigh[i].Expected, noHigh[i].Judged = medium, medium
		}
	}
	if got := EvaluateClassification(noHigh); got.High != 0 || got.Valid || got.RequiredMet {
		t.Errorf("no high: %+v", got)
	}
	noMedium := population()
	for i := range noMedium {
		if noMedium[i].Expected == medium {
			noMedium[i].Expected, noMedium[i].Judged = high, high
		}
	}
	if got := EvaluateClassification(noMedium); got.Medium != 0 || got.Valid || got.RequiredMet {
		t.Errorf("no medium: %+v", got)
	}
	reused := population()
	reused[0].UsedForTraining = true
	if got := EvaluateClassification(reused); got.Valid || got.RequiredMet {
		t.Errorf("reused: %+v", got)
	}
	unconfirmed := population()
	unconfirmed[39].HumanConfirmed = false
	if EvaluateClassification(unconfirmed).RequiredMet {
		t.Error("an unconfirmed case passes")
	}
	duplicated := population()
	duplicated[1].ID = "0"
	if EvaluateClassification(duplicated).RequiredMet {
		t.Error("a repeated case passes")
	}
	if got := EvaluateClassification(population()[1:]); got.Population != 39 || got.Valid || got.RequiredMet {
		t.Errorf("short: %+v", got)
	}
	if got := EvaluateClassification(nil); got.RequiredMet || got.LowRecall != 0 || got.OverRate != 0 {
		t.Errorf("empty: %+v", got)
	}
}
