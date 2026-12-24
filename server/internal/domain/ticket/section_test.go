package ticket

import (
	"reflect"
	"slices"
	"strings"
	"testing"

	cstore "github.com/haandol/milo/server/internal/contract/store"
	"github.com/haandol/milo/server/internal/jsjson"
)

func shownFixture() Shown {
	changed := cstore.Changed
	return Shown{
		Status: cstore.TicketTicketReviewStatusPassed,
		Items: cstore.TicketReviewItems{
			Intent: &cstore.TicketReviewItem{Source: cstore.TicketReviewItemSourceTicket, Text: "i"},
			Goal:   &cstore.TicketReviewItem{Source: cstore.TicketReviewItemSourceTicket, Text: "g"},
			Kpi:    &cstore.TicketReviewItem{Source: cstore.TicketReviewItemSourceSupplemented, Text: "k"},
		},
		Scenarios: []cstore.TicketReviewScenario{{
			ID: "s", Criterion: "c", Input: "in", ExpectedOutcome: "out", Behavior: &changed, Source: cstore.SourceRequest,
			Verification: cstore.TicketReviewScenarioVerification{Source: cstore.SourceRequest, Kind: cstore.NewTest, Detail: "src/a.ts"},
		}},
		Missing:   []cstore.TicketReviewRequiredItem{},
		Questions: []string{},
	}
}

func sectionOf(shown Shown, seal string) string { return Section(shown, seal, Payload(shown)) }

var seal = strings.Repeat("b", 32)

// ticket-review.test.ts: keeps the person's text byte for byte, and a rewrite changes nothing.
func TestSectionKeepsPersonTextAndRewritesNothing(t *testing.T) {
	section := sectionOf(shownFixture(), seal)
	body := "Line one\r\nLine two  \r\n"
	written := WithSection(body, section)
	if !strings.HasPrefix(written, body) {
		t.Errorf("the person's text changed: %q", written)
	}
	if again := WithSection(written, section); again != written {
		t.Errorf("a rewrite changed the body: %q", again)
	}
	if got := WithoutSection(written); got != "Line one\nLine two" {
		t.Errorf("WithoutSection = %q", got)
	}
}

// ticket-review.test.ts: carries the exact record it shows, which reads back as the record.
func TestSectionCarriesTheRecordItShows(t *testing.T) {
	shown := shownFixture()
	read := ReadSection(WithSection("Body.", sectionOf(shown, seal)))
	if read == nil || read.Status != cstore.TicketTicketReviewStatusPassed || read.Seal != seal || read.Payload == nil {
		t.Fatalf("ReadSection = %+v", read)
	}
	record := ReadPayload(read.Status, *read.Payload)
	want := &PayloadRecord{Items: shown.Items, Scenarios: shown.Scenarios, Missing: []cstore.TicketReviewRequiredItem{}, Questions: []string{}}
	if !reflect.DeepEqual(record, want) {
		t.Errorf("record %+v, want %+v", record, want)
	}
	// A record that contradicts its verdict is none.
	if record := ReadPayload(cstore.TicketTicketReviewStatusFailed, *read.Payload); record != nil {
		t.Errorf("a contradicting record reads: %+v", record)
	}
	cut := shownFixture()
	cut.Items.Kpi = &cstore.TicketReviewItem{Source: cstore.TicketReviewItemSourceTicket, Text: strings.Repeat("x", 501)}
	if payload := Payload(cut); payload != nil {
		t.Errorf("a cut item carries a record: %q", *payload)
	}
}

// ticket-review.test.ts: takes a start marker with no end after it as the person's text.
func TestStartMarkerWithoutEndIsPersonText(t *testing.T) {
	section := sectionOf(shownFixture(), seal)
	body := "Intro the person wrote.\n\n**Milo 티켓 리뷰 · 자동 작성**\n- 판정: 통과\nThe intent, added after the end line was deleted."
	if got := WithoutSection(body); got != body {
		t.Errorf("WithoutSection = %q", got)
	}
	if !strings.HasPrefix(WithSection(body, section), body) {
		t.Error("the person's text changed")
	}
	if read := ReadSection(body); read != nil {
		t.Errorf("ReadSection = %+v", read)
	}
}

// ticket-review.test.ts: keeps a start line a person pasted above Milo's section as the person's text.
func TestPastedStartLineStaysPersonText(t *testing.T) {
	section := sectionOf(shownFixture(), seal)
	person := "Intro.\n\n**Milo 티켓 리뷰 · 자동 작성**\nPerson text after a pasted start line."
	written := WithSection(person, section)
	if !strings.HasPrefix(written, person) {
		t.Errorf("the person's text changed: %q", written)
	}
	// The person's block is reviewed and taken in as work, and a later write keeps it.
	if got := WithoutSection(written); got != person {
		t.Errorf("WithoutSection = %q", got)
	}
	if again := WithSection(written, section); again != written {
		t.Errorf("a rewrite changed the body: %q", again)
	}
	if read := ReadSection(written); read == nil || read.Status != cstore.TicketTicketReviewStatusPassed || read.Seal != seal {
		t.Errorf("ReadSection = %+v", read)
	}
}

const person = "Show the shipping cost on the cart page.\n\nCustomers abandon checkout otherwise."

func connectorReviews() (passed, failed string, passedRead, failedRead *cstore.TicketReviewSection) {
	changed := cstore.Changed
	passedShown := Shown{
		Status: cstore.TicketTicketReviewStatusPassed,
		Items: cstore.TicketReviewItems{
			Intent: &cstore.TicketReviewItem{Text: "Customers abandon checkout when shipping costs surprise them.", Source: cstore.TicketReviewItemSourceTicket},
			Goal:   &cstore.TicketReviewItem{Text: "Show the shipping cost on the cart page.", Source: cstore.TicketReviewItemSourceTicket},
			Kpi:    &cstore.TicketReviewItem{Text: "Checkout completion +3%p in 4 weeks.", Source: cstore.TicketReviewItemSourceSupplemented},
		},
		Scenarios: []cstore.TicketReviewScenario{{
			ID: "cart-shipping-cost", Criterion: "The cart shows the shipping cost before checkout.",
			Input: "Open the cart with one item to a domestic address.", ExpectedOutcome: "The cart page lists the shipping cost.",
			Behavior: &changed, Source: cstore.SourceSupplemented,
			Verification: cstore.TicketReviewScenarioVerification{Source: cstore.SourceSupplemented, Kind: cstore.NewTest, Detail: "src/cart.ts cartSummary()"},
		}},
		Missing:   []cstore.TicketReviewRequiredItem{},
		Questions: []string{},
	}
	failedShown := Shown{
		Status:    cstore.TicketTicketReviewStatusFailed,
		Items:     cstore.TicketReviewItems{Goal: &cstore.TicketReviewItem{Text: "Show the shipping cost on the cart page.", Source: cstore.TicketReviewItemSourceTicket}},
		Scenarios: []cstore.TicketReviewScenario{},
		Missing:   []cstore.TicketReviewRequiredItem{cstore.Intent},
		Questions: []string{MissingQuestions[cstore.Intent]},
	}
	passedPayload, failedPayload := Payload(passedShown), Payload(failedShown)
	passed = Section(passedShown, "0123456789abcdef0123", passedPayload)
	failed = Section(failedShown, "fedcba9876543210fedc", failedPayload)
	passedRead = &cstore.TicketReviewSection{Status: passedShown.Status, Seal: "0123456789abcdef0123", Payload: passedPayload}
	failedRead = &cstore.TicketReviewSection{Status: failedShown.Status, Seal: "fedcba9876543210fedc", Payload: failedPayload}
	return
}

// ticket-review-connectors.test.ts (GitHub): keeps the person text, puts one section at the end; a new verdict
// replaces the section. The tracker writes what WithSection makes.
func TestSectionGoesAtTheEndAndReplacesTheEarlierOne(t *testing.T) {
	passed, failed, passedRead, failedRead := connectorReviews()
	if passedRead.Payload == nil || failedRead.Payload == nil {
		t.Fatal("a section carries no record")
	}
	body := WithSection(person, passed)
	if body != person+"\n\n"+passed {
		t.Errorf("body = %q", body)
	}
	if got := WithoutSection(body); got != person {
		t.Errorf("WithoutSection = %q", got)
	}
	if got := ReadSection(body); !reflect.DeepEqual(got, passedRead) {
		t.Errorf("ReadSection = %+v", got)
	}
	body = WithSection(body, failed)
	if body != person+"\n\n"+failed {
		t.Errorf("replaced body = %q", body)
	}
	if n := strings.Count(body, SectionStart); n != 1 {
		t.Errorf("%d sections", n)
	}
	if got := ReadSection(body); !reflect.DeepEqual(got, failedRead) {
		t.Errorf("ReadSection = %+v", got)
	}
}

// ticket-review-connectors.test.ts (GitHub): keeps text a person wrote after the section, and writes a body that
// had none.
func TestSectionKeepsTextAfterItAndFillsAnEmptyBody(t *testing.T) {
	passed, failed, passedRead, _ := connectorReviews()
	original := person + "\n\n" + failed + "\n\nAdded later by a person."
	body := WithSection(original, passed)
	if WithoutSection(body) != WithoutSection(original) || !strings.Contains(WithoutSection(original), "Added later by a person.") {
		t.Errorf("the person's text changed: %q", body)
	}
	if !strings.HasSuffix(body, "\n\n"+passed) {
		t.Errorf("the section is not last: %q", body)
	}
	if got := ReadSection(body); !reflect.DeepEqual(got, passedRead) {
		t.Errorf("ReadSection = %+v", got)
	}
	if got := WithSection("", passed); got != passed {
		t.Errorf("empty body = %q", got)
	}
}

// ticket-review.test.ts (keeps one section and no review loop when a person pastes a section-shaped block below
// Milo's): the person's line between the two blocks is their text, and writing the section again leaves one.
func TestPastedSectionBelowLeavesOneSection(t *testing.T) {
	passed, _, _, _ := connectorReviews()
	milo := WithSection(person, passed)[len(person):]
	body := person + milo + "\n\nMore detail from the person." + milo
	without := WithoutSection(body)
	if strings.Contains(without, "Milo 티켓 리뷰") || !strings.Contains(without, "More detail from the person.") {
		t.Errorf("WithoutSection = %q", without)
	}
	written := WithSection(body, passed)
	if strings.Count(written, SectionStart) != 1 || !strings.Contains(written, "More detail from the person.") {
		t.Errorf("WithSection = %q", written)
	}
	if again := WithSection(written, passed); again != written || WithoutSection(written) != without {
		t.Errorf("a rewrite changed the body: %q", again)
	}
}

// ticket-review.test.ts (reviews a section whose record or shown items were edited): a shown item edited, the
// record left as it was, keeps the verdict and seal but no record to recover the review from.
func TestEditedShownItemDropsTheRecord(t *testing.T) {
	passed, _, _, _ := connectorReviews()
	edited := strings.Replace(passed, "Customers abandon checkout when shipping costs surprise them.", "Grow refunds.", 1)
	got := ReadSection(WithSection(person, edited))
	if got == nil || got.Status != cstore.TicketTicketReviewStatusPassed || got.Payload != nil {
		t.Errorf("ReadSection = %+v", got)
	}
}

// ticket-review.test.ts (takes no section with an item cut to fit as a basis): a long intent is cut on the
// ticket, so its section carries no record.
func TestCutItemCarriesNoRecord(t *testing.T) {
	shown := shownFixture()
	shown.Items.Intent = &cstore.TicketReviewItem{Text: strings.TrimSpace(strings.Repeat("Customers abandon checkout. ", 30)), Source: cstore.TicketReviewItemSourceTicket}
	payload := Payload(shown)
	section := Section(shown, seal, payload)
	if payload != nil || strings.Contains(section, "리뷰 기록:") || !strings.Contains(section, SectionStart) {
		t.Errorf("section = %q", section)
	}
	if got := ReadSection(WithSection(person, section)); got == nil || got.Status != cstore.TicketTicketReviewStatusPassed || got.Payload != nil {
		t.Errorf("ReadSection = %+v", got)
	}
}

// Every review shows the lines, carries the record and writes the section the TypeScript does, byte for byte,
// and the section reads back as the TypeScript reads it.
func TestShownAsJavaScript(t *testing.T) {
	for index, entry := range list(t, vectors(t), "shown") {
		object := entry.(*jsjson.Object)
		shown := shownOfVector(t, get(object, "review"))
		if got, want := ReviewLines(shown), stringList(get(object, "lines")); !slices.Equal(got, want) {
			t.Errorf("%d: lines\n%q\nwant\n%q", index, got, want)
		}
		payload := Payload(shown)
		if want, _ := get(object, "payload").(string); !samePointer(payload, get(object, "payload")) {
			t.Errorf("%d: payload %v, want %q", index, deref(payload), want)
		}
		sealed := get(object, "seal").(string)
		section := Section(shown, sealed, payload)
		if want := get(object, "section").(string); section != want {
			t.Errorf("%d: section\n%q\nwant\n%q", index, section, want)
		}
		if got := ReadSection(WithSection("Body.", section)); !sameSection(t, got, get(object, "read")) {
			t.Errorf("%d: read %+v", index, got)
		}
		if payload == nil {
			continue
		}
		for _, c := range []struct {
			status cstore.TicketTicketReviewStatus
			key    string
		}{{shown.Status, "record"}, {opposite(shown.Status), "contradicted"}} {
			if got := ReadPayload(c.status, *payload); !sameRecord(t, got, get(object, c.key)) {
				t.Errorf("%d: %s %+v", index, c.key, got)
			}
		}
	}
}

// Every body loses, takes and reads its sections as the TypeScript does.
func TestBodiesAsJavaScript(t *testing.T) {
	v := vectors(t)
	shown := list(t, v, "shown")
	passed := get(shown[0].(*jsjson.Object), "section").(string)
	failed := get(shown[1].(*jsjson.Object), "section").(string)
	for index, entry := range list(t, v, "bodies") {
		object := entry.(*jsjson.Object)
		body := get(object, "body").(string)
		if got, want := WithoutSection(body), get(object, "without").(string); got != want {
			t.Errorf("%d: without %q, want %q", index, got, want)
		}
		if got, want := WithSection(body, passed), get(object, "withPassed").(string); got != want {
			t.Errorf("%d: with passed %q, want %q", index, got, want)
		}
		if got, want := WithSection(body, failed), get(object, "withFailed").(string); got != want {
			t.Errorf("%d: with failed %q, want %q", index, got, want)
		}
		if got := ReadSection(body); !sameSection(t, got, get(object, "read")) {
			t.Errorf("%d: read %+v, want %v", index, got, get(object, "read"))
		}
	}
}

// Every machine-readable line reads as the TypeScript reads it, or not at all.
func TestPayloadsAsJavaScript(t *testing.T) {
	for index, entry := range list(t, vectors(t), "payloads") {
		object := entry.(*jsjson.Object)
		status := cstore.TicketTicketReviewStatus(get(object, "status").(string))
		if got := ReadPayload(status, get(object, "payload").(string)); !sameRecord(t, got, get(object, "record")) {
			t.Errorf("%d: record %+v, want %v", index, got, get(object, "record"))
		}
	}
}

// Every line reads plain as the TypeScript reads it.
func TestPlainLineAsJavaScript(t *testing.T) {
	for _, entry := range list(t, vectors(t), "plain") {
		pair := entry.([]any)
		if got := PlainLine(pair[0].(string)); got != pair[1].(string) {
			t.Errorf("PlainLine(%q) = %q, want %q", pair[0], got, pair[1])
		}
	}
}

func opposite(status cstore.TicketTicketReviewStatus) cstore.TicketTicketReviewStatus {
	if status == cstore.TicketTicketReviewStatusPassed {
		return cstore.TicketTicketReviewStatusFailed
	}
	return cstore.TicketTicketReviewStatusPassed
}

func shownOfVector(t *testing.T, value any) Shown {
	t.Helper()
	object := value.(*jsjson.Object)
	shown := Shown{Status: cstore.TicketTicketReviewStatus(get(object, "status").(string))}
	var ok bool
	if shown.Items, ok = readItems(get(object, "items")); !ok {
		t.Fatal("the items do not read")
	}
	for _, entry := range get(object, "scenarios").([]any) {
		scenario, ok := readScenario(entry)
		if !ok {
			t.Fatal("a scenario does not read")
		}
		shown.Scenarios = append(shown.Scenarios, scenario)
	}
	for _, key := range stringList(get(object, "missing")) {
		shown.Missing = append(shown.Missing, cstore.TicketReviewRequiredItem(key))
	}
	shown.Questions = stringList(get(object, "questions"))
	return shown
}

func sameRecord(t *testing.T, got *PayloadRecord, want any) bool {
	t.Helper()
	if want == nil || got == nil {
		return want == nil && got == nil
	}
	expected, ok := readRecord(want)
	if !ok {
		t.Fatal("the expected record does not read")
	}
	return reflect.DeepEqual(got, expected)
}

func sameSection(t *testing.T, got *cstore.TicketReviewSection, want any) bool {
	t.Helper()
	if want == nil || got == nil {
		return want == nil && got == nil
	}
	object := want.(*jsjson.Object)
	return string(got.Status) == get(object, "status").(string) && got.Seal == get(object, "seal").(string) &&
		samePointer(got.Payload, get(object, "payload"))
}

func samePointer(got *string, want any) bool {
	if want == nil {
		return got == nil
	}
	return got != nil && *got == want.(string)
}

func deref(s *string) any {
	if s == nil {
		return nil
	}
	return *s
}
