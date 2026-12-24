package ticket

import (
	"encoding/base64"
	"strings"
	"unicode/utf8"

	cstore "github.com/haandol/milo/server/internal/contract/store"
	"github.com/haandol/milo/server/internal/jsjson"
)

// payloadMax is the longest machine-readable record a section carries, in characters; a longer one is left out.
const payloadMax = 16_000

// reviewTextMax bounds each text a carried record holds, in code points.
const reviewTextMax = 100_000

// PayloadRecord is the machine-readable record of a review a section carries: its exact items, scenarios,
// missing items and questions.
type PayloadRecord struct {
	Items     cstore.TicketReviewItems
	Scenarios []cstore.TicketReviewScenario
	Missing   []cstore.TicketReviewRequiredItem
	Questions []string
}

// Shown is what a review with this record and verdict shows.
func (r *PayloadRecord) Shown(status cstore.TicketTicketReviewStatus) Shown {
	return Shown{Status: status, Items: r.Items, Scenarios: r.Scenarios, Missing: r.Missing, Questions: r.Questions}
}

// Payload is the machine-readable line of a review's section: the record as JSON, in the key order Milo writes
// a review (items intent, goal, kpi, tension, each text then source; each scenario's id, criterion, input,
// expected outcome, behavior, source and check method source, kind and detail), as UTF-8 in unpadded base64url.
// None (nil) when anything the section shows had to be cut, or the record is longer than 16,000 characters:
// such a section is no basis for recovering the review, as what it shows is not all that was reviewed.
func Payload(review Shown) *string {
	if !shownWhole(review) {
		return nil
	}
	items := jsjson.NewObject()
	for _, key := range ItemKeys {
		if item := Item(&review.Items, key); item != nil {
			items.Set(string(key), jsjson.Obj("text", item.Text, "source", string(item.Source)))
		} else {
			items.Set(string(key), nil)
		}
	}
	scenarios := make([]any, 0, len(review.Scenarios))
	for _, scenario := range review.Scenarios {
		var behavior any
		if scenario.Behavior != nil {
			behavior = string(*scenario.Behavior)
		}
		scenarios = append(scenarios, jsjson.Obj(
			"id", scenario.ID,
			"criterion", scenario.Criterion,
			"input", scenario.Input,
			"expectedOutcome", scenario.ExpectedOutcome,
			"behavior", behavior,
			"source", string(scenario.Source),
			"verification", jsjson.Obj(
				"source", string(scenario.Verification.Source),
				"kind", string(scenario.Verification.Kind),
				"detail", scenario.Verification.Detail,
			),
		))
	}
	missing := make([]any, len(review.Missing))
	for i, key := range review.Missing {
		missing[i] = string(key)
	}
	questions := make([]any, len(review.Questions))
	for i, question := range review.Questions {
		questions[i] = question
	}
	text := jsjson.MustStringify(jsjson.Obj("items", items, "scenarios", scenarios, "missing", missing, "questions", questions))
	encoded := base64.RawURLEncoding.EncodeToString(text)
	if len(encoded) > payloadMax {
		return nil
	}
	return &encoded
}

// ReadPayload returns the record a section's machine-readable line holds, or nil when it does not read as one or
// contradicts the verdict: a pass states the intent and goal and asks nothing, a failure asks and names as
// missing only items it lacks. The line is read as base64 (base64url characters, padding and white space
// allowed as a browser's atob allows them), then strict UTF-8 without a leading byte order mark, then JSON
// holding exactly the record's fields within their bounds.
func ReadPayload(status cstore.TicketTicketReviewStatus, payload string) *PayloadRecord {
	if jsjson.Length(payload) > payloadMax {
		return nil
	}
	decoded, ok := fromBase64URL(payload)
	if !ok {
		return nil
	}
	value, err := jsjson.Parse(decoded)
	if err != nil {
		return nil
	}
	record, ok := readRecord(value)
	if !ok {
		return nil
	}
	var lacking []cstore.TicketReviewRequiredItem
	for _, key := range requiredItems {
		if Item(&record.Items, ItemKey(key)) == nil {
			lacking = append(lacking, key)
		}
	}
	consistent := false
	switch status {
	case cstore.TicketTicketReviewStatusPassed:
		consistent = len(lacking) == 0 && len(record.Missing) == 0 && len(record.Questions) == 0
	case cstore.TicketTicketReviewStatusFailed:
		consistent = len(record.Questions) > 0
		for _, key := range record.Missing {
			found := false
			for _, lack := range lacking {
				found = found || lack == key
			}
			consistent = consistent && found
		}
	}
	if !consistent {
		return nil
	}
	return record
}

// fromBase64URL decodes the text as `atob` does after `-` and `_` become `+` and `/` (ASCII white space
// dropped, one or two `=` allowed to pad a length that is a multiple of four, spare bits ignored), then the
// bytes as a fatal UTF-8 TextDecoder does, which drops a leading byte order mark.
func fromBase64URL(text string) (string, bool) {
	text = strings.Map(func(r rune) rune {
		switch r {
		case '\t', '\n', '\f', '\r', ' ':
			return -1
		case '-':
			return '+'
		case '_':
			return '/'
		}
		return r
	}, text)
	if len(text)%4 == 0 {
		if strings.HasSuffix(text, "==") {
			text = text[:len(text)-2]
		} else if strings.HasSuffix(text, "=") {
			text = text[:len(text)-1]
		}
	}
	if len(text)%4 == 1 {
		return "", false
	}
	for i := 0; i < len(text); i++ {
		c := text[i]
		if !(c >= 'A' && c <= 'Z' || c >= 'a' && c <= 'z' || c >= '0' && c <= '9' || c == '+' || c == '/') {
			return "", false
		}
	}
	data, err := base64.RawStdEncoding.DecodeString(text)
	if err != nil || !utf8.Valid(data) {
		return "", false
	}
	return strings.TrimPrefix(string(data), "\uFEFF"), true
}

// readRecord reads a parsed record, refusing anything the record's schema refuses: another shape, a missing or
// unknown key, a value of another kind, or one out of its bounds (string lengths in code points).
func readRecord(value any) (*PayloadRecord, bool) {
	object, ok := exactly(value, "items", "scenarios", "missing", "questions")
	if !ok {
		return nil, false
	}
	record := &PayloadRecord{}
	items, _ := object.Get("items")
	if record.Items, ok = readItems(items); !ok {
		return nil, false
	}
	scenarios, _ := object.Get("scenarios")
	list, ok := scenarios.([]any)
	if !ok || len(list) > scenariosMax {
		return nil, false
	}
	record.Scenarios = make([]cstore.TicketReviewScenario, 0, len(list))
	for _, entry := range list {
		scenario, ok := readScenario(entry)
		if !ok {
			return nil, false
		}
		record.Scenarios = append(record.Scenarios, scenario)
	}
	missing, _ := object.Get("missing")
	list, ok = missing.([]any)
	if !ok || len(list) > 2 {
		return nil, false
	}
	record.Missing = make([]cstore.TicketReviewRequiredItem, 0, len(list))
	for _, entry := range list {
		key, ok := oneOf(entry, string(cstore.Intent), string(cstore.Goal))
		if !ok {
			return nil, false
		}
		record.Missing = append(record.Missing, cstore.TicketReviewRequiredItem(key))
	}
	questions, _ := object.Get("questions")
	list, ok = questions.([]any)
	if !ok || len(list) > QuestionsMax {
		return nil, false
	}
	record.Questions = make([]string, 0, len(list))
	for _, entry := range list {
		question, ok := text(entry, 1, reviewTextMax)
		if !ok {
			return nil, false
		}
		record.Questions = append(record.Questions, question)
	}
	return record, true
}

func readItems(value any) (cstore.TicketReviewItems, bool) {
	object, ok := exactly(value, "intent", "goal", "kpi", "tension")
	if !ok {
		return cstore.TicketReviewItems{}, false
	}
	var items cstore.TicketReviewItems
	for _, key := range ItemKeys {
		entry, _ := object.Get(string(key))
		if entry == nil {
			continue
		}
		fields, ok := exactly(entry, "text", "source")
		if !ok {
			return items, false
		}
		raw, _ := fields.Get("text")
		itemText, ok := text(raw, 1, reviewTextMax)
		if !ok {
			return items, false
		}
		raw, _ = fields.Get("source")
		source, ok := oneOf(raw, string(cstore.TicketReviewItemSourceTicket), string(cstore.TicketReviewItemSourceSupplemented))
		if !ok {
			return items, false
		}
		item := &cstore.TicketReviewItem{Text: itemText, Source: cstore.TicketReviewItemSource(source)}
		switch key {
		case Intent:
			items.Intent = item
		case Goal:
			items.Goal = item
		case KPI:
			items.Kpi = item
		case Tension:
			items.Tension = item
		}
	}
	return items, true
}

func readScenario(value any) (cstore.TicketReviewScenario, bool) {
	var scenario cstore.TicketReviewScenario
	object, ok := exactly(value, "id", "criterion", "input", "expectedOutcome", "behavior", "source", "verification")
	if !ok {
		return scenario, false
	}
	get := func(key string) any { value, _ := object.Get(key); return value }
	sources := []string{string(cstore.SourceRequest), string(cstore.SourceSupplemented)}
	var id, criterion, input, outcome, source string
	if id, ok = text(get("id"), 1, 200); !ok {
		return scenario, false
	}
	if criterion, ok = text(get("criterion"), 0, reviewTextMax); !ok {
		return scenario, false
	}
	if input, ok = text(get("input"), 0, reviewTextMax); !ok {
		return scenario, false
	}
	if outcome, ok = text(get("expectedOutcome"), 0, reviewTextMax); !ok {
		return scenario, false
	}
	var behavior *cstore.TicketReviewScenarioBehavior
	if raw := get("behavior"); raw != nil {
		value, ok := oneOf(raw, string(cstore.Changed), string(cstore.Preserved))
		if !ok {
			return scenario, false
		}
		marked := cstore.TicketReviewScenarioBehavior(value)
		behavior = &marked
	}
	if source, ok = oneOf(get("source"), sources...); !ok {
		return scenario, false
	}
	verification, ok := exactly(get("verification"), "source", "kind", "detail")
	if !ok {
		return scenario, false
	}
	check := func(key string) any { value, _ := verification.Get(key); return value }
	checkSource, ok := oneOf(check("source"), sources...)
	if !ok {
		return scenario, false
	}
	kind, ok := oneOf(check("kind"), string(cstore.RegisteredCheck), string(cstore.NewTest), string(cstore.RequiredCi), string(cstore.NotCheckable))
	if !ok {
		return scenario, false
	}
	detail, ok := text(check("detail"), 0, reviewTextMax)
	if !ok {
		return scenario, false
	}
	return cstore.TicketReviewScenario{
		ID:              id,
		Criterion:       criterion,
		Input:           input,
		ExpectedOutcome: outcome,
		Behavior:        behavior,
		Source:          cstore.SourceEnum(source),
		Verification: cstore.TicketReviewScenarioVerification{
			Source: cstore.SourceEnum(checkSource),
			Kind:   cstore.ScenarioVerificationKind(kind),
			Detail: detail,
		},
	}, true
}

// exactly returns the value as an object when it has exactly these keys.
func exactly(value any, keys ...string) (*jsjson.Object, bool) {
	object, ok := value.(*jsjson.Object)
	if !ok || object.Len() != len(keys) {
		return nil, false
	}
	for _, key := range keys {
		if !object.Has(key) {
			return nil, false
		}
	}
	return object, true
}

// text returns the value as a string of minLength to maxLength characters, counted as the record's schema
// counts them: in code points, a lone surrogate as one.
func text(value any, minLength, maxLength int) (string, bool) {
	s, ok := value.(string)
	if !ok {
		return "", false
	}
	n := 0
	for i := 0; i < len(s); n++ {
		_, size := jsjson.DecodeRune(s, i)
		i += size
	}
	return s, n >= minLength && n <= maxLength
}

func oneOf(value any, allowed ...string) (string, bool) {
	s, ok := value.(string)
	if !ok {
		return "", false
	}
	for _, option := range allowed {
		if s == option {
			return s, true
		}
	}
	return "", false
}
