package ticket

import (
	"strings"

	"github.com/haandol/milo/server/internal/contract/runtime"
	cstore "github.com/haandol/milo/server/internal/contract/store"
	"github.com/haandol/milo/server/internal/js"
	"github.com/haandol/milo/server/internal/jsjson"
)

// ReviewLabel is the label Milo puts on a ticket whose current content passed its review. It is what a person
// sees and filters by, and with the ticket review section it is what a lost review record is recovered from;
// it never decides alone.
const ReviewLabel = "milo-ticket-reviewed"

// The first and last lines of the one ticket review section Milo keeps at the end of a ticket's body.
const (
	SectionStart = "Milo 티켓 리뷰 · 자동 작성"
	SectionEnd   = "Milo 티켓 리뷰 끝"
)

const sectionNote = "이 구역은 Milo가 관리합니다. 고칠 내용은 구역 밖 본문에 적어 주세요."

// How long one shown text may be, in UTF-16 code units, on the ticket's comment and in its section.
const itemMax = 500

// How many scenarios and questions a ticket shows; the rest is cut.
const (
	scenariosMax = 10
	QuestionsMax = 10
)

// ItemKey names an item of a review: what a ticket must state, intent and goal, and what the review may
// supplement from them, KPI and tension metric.
type ItemKey string

// The items of a review, in their order.
const (
	Intent  ItemKey = "intent"
	Goal    ItemKey = "goal"
	KPI     ItemKey = "kpi"
	Tension ItemKey = "tension"
)

// ItemKeys are the items of a review in the order a ticket shows them.
var ItemKeys = [...]ItemKey{Intent, Goal, KPI, Tension}

// requiredItems are the items only the requester can give: a review never invents them, and a ticket without
// them does not pass.
var requiredItems = [...]cstore.TicketReviewRequiredItem{cstore.Intent, cstore.Goal}

// itemNames are the names an item goes by on the ticket and in the request input.
var itemNames = map[ItemKey]string{Intent: "비즈니스 의도", Goal: "목표", KPI: "KPI", Tension: "Tension metric"}

// MissingQuestions is the question a failed review asks for each required item the ticket does not state.
var MissingQuestions = map[cstore.TicketReviewRequiredItem]string{
	cstore.Intent: "티켓에 비즈니스 의도(이 변경이 왜 필요한지)가 없습니다. 티켓 본문에 적어 주세요.",
	cstore.Goal:   "티켓에 목표(이 변경으로 무엇을 이루는지)가 없습니다. 티켓 본문에 적어 주세요.",
}

// Item returns the review's item under the key.
func Item(items *cstore.TicketReviewItems, key ItemKey) *cstore.TicketReviewItem {
	switch key {
	case Intent:
		return items.Intent
	case Goal:
		return items.Goal
	case KPI:
		return items.Kpi
	case Tension:
		return items.Tension
	}
	return nil
}

// ReviewText is one line of a text, bounded: its white space collapsed to single spaces, trimmed and cut to
// 500 UTF-16 code units; empty when it says nothing.
func ReviewText(text string) string { return js.PrefixUTF16(jsjson.Trim(collapse(text)), itemMax) }

// ReportReadable reports whether an analysis's ticket review report can decide a verdict: there is one, and
// every item it claims is there says something. A report that is missing or contradicts itself is a malformed
// model answer, never a verdict, and is tried again within the request's limits.
func ReportReadable(output *runtime.TicketReviewOutput) bool {
	if output == nil {
		return false
	}
	stated := func(present bool, text string) bool { return !present || !blank(text) }
	derived := func(source runtime.TicketReviewOutputSource, text string) bool {
		return source == runtime.TicketReviewOutputSourceNone || !blank(text)
	}
	return stated(output.Intent.Present, output.Intent.Text) && stated(output.Goal.Present, output.Goal.Text) &&
		derived(output.Kpi.Source, output.Kpi.Text) && derived(output.Tension.Source, output.Tension.Text)
}

// ReviewItems returns the items an analysis's report gives and the required ones the ticket does not state,
// in item order. An intent or goal the report says is not there counts as missing whatever text came with it,
// so nothing a model made up passes. No report gives no items and misses nothing.
func ReviewItems(output *runtime.TicketReviewOutput) (cstore.TicketReviewItems, []cstore.TicketReviewRequiredItem) {
	missing := []cstore.TicketReviewRequiredItem{}
	if output == nil {
		return cstore.TicketReviewItems{}, missing
	}
	stated := func(present bool, text string) *cstore.TicketReviewItem {
		if !present || blank(text) {
			return nil
		}
		return &cstore.TicketReviewItem{Text: jsjson.Trim(text), Source: cstore.TicketReviewItemSourceTicket}
	}
	derived := func(source runtime.TicketReviewOutputSource, text string) *cstore.TicketReviewItem {
		if source == runtime.TicketReviewOutputSourceNone || blank(text) {
			return nil
		}
		return &cstore.TicketReviewItem{Text: jsjson.Trim(text), Source: cstore.TicketReviewItemSource(source)}
	}
	items := cstore.TicketReviewItems{
		Intent:  stated(output.Intent.Present, output.Intent.Text),
		Goal:    stated(output.Goal.Present, output.Goal.Text),
		Kpi:     derived(output.Kpi.Source, output.Kpi.Text),
		Tension: derived(output.Tension.Source, output.Tension.Text),
	}
	for _, key := range requiredItems {
		if Item(&items, ItemKey(key)) == nil {
			missing = append(missing, key)
		}
	}
	return items, missing
}

// Verdict decides a ticket content's review from its analysis: it fails when the ticket lacks an item only the
// requester can give, or when the analysis needs clarification, and its questions are then the analysis's
// uncertainties without repeats, in their first order; otherwise it passes and asks nothing. The analysis's
// classification decides where a pass goes next.
func Verdict(missing []cstore.TicketReviewRequiredItem, kind cstore.RequestKind, uncertainties []string) (cstore.TicketTicketReviewStatus, []string) {
	questions := []string{}
	if len(missing) == 0 && kind != cstore.Clarification {
		return cstore.TicketTicketReviewStatusPassed, questions
	}
	seen := map[string]bool{}
	for _, question := range uncertainties {
		if !seen[question] {
			seen[question] = true
			questions = append(questions, question)
		}
	}
	return cstore.TicketTicketReviewStatusFailed, questions
}

// ReviewScenarios are the required scenarios of an accepted analysis as a review keeps them: the success
// condition, its behavior marking (null when unmarked) and its pre-merge check method, without the evidence.
func ReviewScenarios(scenarios []cstore.BusinessScenario) []cstore.TicketReviewScenario {
	out := make([]cstore.TicketReviewScenario, 0, len(scenarios))
	for _, scenario := range scenarios {
		out = append(out, cstore.TicketReviewScenario{
			ID:              scenario.ID,
			Criterion:       scenario.Criterion,
			Input:           scenario.Input,
			ExpectedOutcome: scenario.ExpectedOutcome,
			Behavior:        scenario.Behavior,
			Source:          scenario.Source,
			Verification: cstore.TicketReviewScenarioVerification{
				Source: scenario.Verification.Source,
				Kind:   scenario.Verification.Kind,
				Detail: scenario.Verification.Detail,
			},
		})
	}
	return out
}

// ScenariosKept reports whether the scenarios of a later analysis keep the ones a recorded review fixed: as
// many, and each fixed one with the same success condition and check method among them. A re-analysis cannot
// move the success conditions a ticket shows.
func ScenariosKept(fixed, scenarios []cstore.TicketReviewScenario) bool {
	if len(scenarios) != len(fixed) {
		return false
	}
	for _, scenario := range fixed {
		found := false
		for _, next := range scenarios {
			if sameScenario(scenario, next) {
				found = true
				break
			}
		}
		if !found {
			return false
		}
	}
	return true
}

func sameScenario(a, b cstore.TicketReviewScenario) bool {
	return a.ID == b.ID && a.Criterion == b.Criterion && a.Input == b.Input &&
		a.ExpectedOutcome == b.ExpectedOutcome && sameBehavior(a.Behavior, b.Behavior) && a.Source == b.Source &&
		a.Verification == b.Verification
}

func sameBehavior(a, b *cstore.TicketReviewScenarioBehavior) bool {
	if a == nil || b == nil {
		return a == b
	}
	return *a == *b
}

// RequestWithReview appends a review's items to a request's text for its code work: business meaning the
// requester stated or the review supplemented, marked as such, never authority. Without a review the text is
// unchanged. The success conditions travel with the analysis.
func RequestWithReview(body string, items *cstore.TicketReviewItems) string {
	if items == nil {
		return body
	}
	lines := []string{jsjson.TrimEnd(body), "", "## 티켓 리뷰 (Milo)"}
	for _, key := range ItemKeys {
		if item := Item(items, key); item != nil {
			lines = append(lines, itemLine(key, item))
		}
	}
	return strings.Join(lines, "\n")
}

func itemLine(key ItemKey, item *cstore.TicketReviewItem) string {
	return "- " + itemNames[key] + " (" + sourceText[item.Source] + "): " + ReviewText(item.Text)
}
