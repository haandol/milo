package ticket

import (
	"strconv"
	"strings"

	cstore "github.com/haandol/milo/server/internal/contract/store"
	"github.com/haandol/milo/server/internal/domain"
	"github.com/haandol/milo/server/internal/jsjson"
)

// Shown is what a recorded review shows on its ticket and carries in its section's machine-readable line.
type Shown struct {
	Status    cstore.TicketTicketReviewStatus
	Items     cstore.TicketReviewItems
	Scenarios []cstore.TicketReviewScenario
	Missing   []cstore.TicketReviewRequiredItem
	Questions []string
}

// ShownOf is what the review shows.
func ShownOf(review *cstore.TicketReview) Shown {
	return Shown{
		Status:    review.Status,
		Items:     review.Items,
		Scenarios: review.Scenarios,
		Missing:   review.Missing,
		Questions: review.Questions,
	}
}

var statusText = map[cstore.TicketTicketReviewStatus]string{
	cstore.TicketTicketReviewStatusPassed: "통과",
	cstore.TicketTicketReviewStatusFailed: "보완 필요",
}

var sourceText = map[cstore.TicketReviewItemSource]string{
	cstore.TicketReviewItemSourceTicket:       "명시",
	cstore.TicketReviewItemSourceSupplemented: "보완",
}

var scenarioSourceText = map[cstore.SourceEnum]string{cstore.SourceRequest: "명시", cstore.SourceSupplemented: "보완"}

var behaviorText = map[cstore.TicketReviewScenarioBehavior]string{cstore.Changed: "바뀌는 동작", cstore.Preserved: "유지되는 동작"}

// The names of a section's fields.
const (
	fieldStatus   = "판정"
	fieldMissing  = "빠진 항목"
	fieldQuestion = "질문"
	fieldPayload  = "리뷰 기록"
	fieldSeal     = "리뷰한 내용"
)

// PlainLine is a line as it reads once the tracker's Markdown marks, list bullets and spacing are set aside:
// how Milo's review section markers are found again, whichever way a tracker kept the text. Backslashes,
// asterisks, underscores, number signs, greater-than signs, backticks and tildes go, then a leading - or +
// bullet with the white space after it, then white space collapses and the line is trimmed.
func PlainLine(line string) string {
	// The marks are ASCII, so removing their bytes leaves every other character, a lone surrogate included, whole.
	marks := make([]byte, 0, len(line))
	for i := 0; i < len(line); i++ {
		switch c := line[i]; c {
		case '\\', '*', '_', '#', '>', '`', '~':
		default:
			marks = append(marks, c)
		}
	}
	return jsjson.Trim(collapse(unbullet(string(marks))))
}

// unbullet removes a leading list bullet and the white space around it, as `/^\s*[-+]\s+/` matches it.
func unbullet(s string) string {
	i := 0
	for i < len(s) {
		r, size := jsjson.DecodeRune(s, i)
		if !jsjson.IsSpace(r) {
			break
		}
		i += size
	}
	if i >= len(s) || (s[i] != '-' && s[i] != '+') {
		return s
	}
	j := i + 1
	for j < len(s) {
		r, size := jsjson.DecodeRune(s, j)
		if !jsjson.IsSpace(r) {
			break
		}
		j += size
	}
	if j == i+1 {
		return s
	}
	return s[j:]
}

// line is one line of a body with where it starts and ends, its line ending included, by byte offsets.
type line struct {
	text       string
	start, end int
}

// bodyLines splits a body as `/([^\r\n]*)(\r\n|\n|$)/g` matches it: each line runs to a line feed, a carriage
// return and line feed, or the end. Text that runs into a carriage return not followed by a line feed matches
// no line and is skipped up to that carriage return.
func bodyLines(body string) []line {
	var lines []line
	for start := 0; start < len(body); {
		end := strings.IndexAny(body[start:], "\r\n")
		if end < 0 {
			lines = append(lines, line{text: body[start:], start: start, end: len(body)})
			break
		}
		end += start
		switch {
		case strings.HasPrefix(body[end:], "\r\n"):
			lines = append(lines, line{text: body[start:end], start: start, end: end + 2})
			start = end + 2
		case body[end] == '\n':
			lines = append(lines, line{text: body[start:end], start: start, end: end + 1})
			start = end + 1
		default:
			start = end + 1
		}
	}
	return lines
}

// span is where one review section lies in a body, by byte offsets, the end exclusive.
type span struct{ start, end int }

// sectionSpans finds the review sections of a body: each from a line that reads as the start marker through the
// next line that reads as the end marker, its line ending included. Every such block is Milo's section, a copy a
// person pasted too. A start marker with no end of its own opens none — whether nothing ends after it or another
// start marker comes before the next end, as when a person pastes a start line above Milo's section — so the
// text after it stays the person's.
func sectionSpans(body string) []span {
	lines := bodyLines(body)
	var spans []span
	open := -1
	for index, line := range lines {
		plain := PlainLine(line.text)
		if plain == SectionStart {
			open = index
		} else if plain == SectionEnd && open >= 0 {
			spans = append(spans, span{start: lines[open].start, end: line.end})
			open = -1
		}
	}
	return spans
}

// cut returns the body with the spans cut out, and whether the last span ran to its end, white space aside.
func cut(body string, spans []span) (string, bool) {
	var kept strings.Builder
	from := 0
	for _, span := range spans {
		kept.WriteString(body[from:span.start])
		from = span.end
	}
	rest := body[from:]
	kept.WriteString(rest)
	return kept.String(), len(spans) > 0 && jsjson.Trim(rest) == ""
}

// WithoutSection is a ticket body without Milo's review sections, its line endings unified to line feeds and its
// trailing white space dropped: the person's text that is reviewed and taken in as work. A body with no section
// is the same text.
func WithoutSection(body string) string {
	kept, _ := cut(body, sectionSpans(body))
	return jsjson.TrimEnd(strings.ReplaceAll(kept, "\r\n", "\n"))
}

// WithSection returns the body with `section` as its one ticket review section at the end. The person's text is
// kept as it is, its line endings and spacing included; only every earlier section and the blank line Milo put
// before its own go. The section takes the body's line ending: CRLF when the body has one anywhere.
func WithSection(body, section string) string {
	eol := "\n"
	if strings.Contains(body, "\r\n") {
		eol = "\r\n"
	}
	separator := eol + eol
	kept, trailing := cut(body, sectionSpans(body))
	if trailing {
		kept = strings.TrimRight(kept, " \t")
		kept = strings.TrimSuffix(kept, separator)
	}
	out := ""
	if jsjson.Trim(kept) != "" {
		out = kept + separator
	}
	return out + strings.ReplaceAll(section, "\n", eol)
}

// shownWhole reports whether every text the review shows fits as it is: nothing cut for length or count.
func shownWhole(review Shown) bool {
	if len(review.Scenarios) > scenariosMax || len(review.Questions) > QuestionsMax {
		return false
	}
	fits := func(text string) bool { return jsjson.Length(jsjson.Trim(collapse(text))) <= itemMax }
	for _, key := range ItemKeys {
		if item := Item(&review.Items, key); item != nil && !fits(item.Text) {
			return false
		}
	}
	for _, scenario := range review.Scenarios {
		for _, text := range []string{scenario.Criterion, scenario.Input, scenario.ExpectedOutcome, scenario.Verification.Detail} {
			if !fits(text) {
				return false
			}
		}
	}
	for _, question := range review.Questions {
		if !fits(question) {
			return false
		}
	}
	return true
}

// ReviewLines are the lines a review shows, on the ticket's comment and in its section: the verdict, what is
// missing, each item as stated or supplemented, each required scenario (up to ten) with its check method, and
// the questions (up to ten). Every text is one bounded line.
func ReviewLines(review Shown) []string {
	lines := []string{"- " + fieldStatus + ": " + statusText[review.Status]}
	if len(review.Missing) > 0 {
		names := make([]string, len(review.Missing))
		for i, key := range review.Missing {
			names[i] = itemNames[ItemKey(key)]
		}
		lines = append(lines, "- "+fieldMissing+": "+strings.Join(names, ", "))
	}
	for _, key := range ItemKeys {
		if item := Item(&review.Items, key); item != nil {
			lines = append(lines, itemLine(key, item))
		}
	}
	for index, scenario := range review.Scenarios[:min(len(review.Scenarios), scenariosMax)] {
		marks := scenarioSourceText[scenario.Source]
		if scenario.Behavior != nil {
			marks += " · " + behaviorText[*scenario.Behavior]
		}
		lines = append(lines,
			"- 필수 시나리오 "+strconv.Itoa(index+1)+" ("+marks+"): "+ReviewText(scenario.Criterion),
			"  - 입력: "+ReviewText(scenario.Input),
			"  - 기대 결과: "+ReviewText(scenario.ExpectedOutcome),
			"  - 검사 방법 ("+scenarioSourceText[scenario.Verification.Source]+"): "+
				domain.ScenarioVerificationLabels[scenario.Verification.Kind]+" — "+ReviewText(scenario.Verification.Detail),
		)
	}
	if len(review.Scenarios) > scenariosMax {
		lines = append(lines, "- 나머지 필수 시나리오 "+strconv.Itoa(len(review.Scenarios)-scenariosMax)+"개는 생략했습니다.")
	}
	for _, question := range review.Questions[:min(len(review.Questions), QuestionsMax)] {
		lines = append(lines, "- "+fieldQuestion+": "+ReviewText(question))
	}
	if len(review.Questions) > QuestionsMax {
		lines = append(lines, "- 나머지 질문 "+strconv.Itoa(len(review.Questions)-QuestionsMax)+"개는 생략했습니다.")
	}
	return lines
}

// Section is the ticket review section Milo keeps at the end of a ticket's body, Markdown that reads as plain
// lines too: the markers in bold, the note, the review's lines, its machine-readable record when there is one,
// and its seal.
func Section(review Shown, seal string, payload *string) string {
	lines := []string{"**" + SectionStart + "**", "", sectionNote, ""}
	lines = append(lines, ReviewLines(review)...)
	if payload != nil && *payload != "" {
		lines = append(lines, "- "+fieldPayload+": "+*payload)
	}
	lines = append(lines, "- "+fieldSeal+": "+seal, "", "**"+SectionEnd+"**")
	return strings.Join(lines, "\n")
}

// splitLines splits a text at each line feed and the carriage return before it, as `split(/\r?\n/)` does.
func splitLines(text string) []string {
	parts := strings.Split(text, "\n")
	for i := range len(parts) - 1 {
		parts[i] = strings.TrimSuffix(parts[i], "\r")
	}
	return parts
}

// plainLines are a section's lines as they read whichever way a tracker kept its Markdown, blank lines left out.
func plainLines(text string) string {
	var out []string
	for _, line := range splitLines(text) {
		if plain := PlainLine(line); plain != "" {
			out = append(out, plain)
		}
	}
	return strings.Join(out, "\n")
}

// ReadSection returns the review a ticket body's section records, or nil when it has none or it does not read as
// one: Milo keeps its section last, so the last section is read, and it needs a verdict and a seal of 16 to 64
// lowercase hex digits; a later field line overrides an earlier one. Its machine-readable record is kept only
// when it reads as one and the section shows exactly what Milo writes for it: a section whose shown items or
// scenarios a person edited is no basis for recovering a review.
func ReadSection(body string) *cstore.TicketReviewSection {
	spans := sectionSpans(body)
	if len(spans) == 0 {
		return nil
	}
	last := spans[len(spans)-1]
	lines := splitLines(body[last.start:last.end])
	var status cstore.TicketTicketReviewStatus
	var seal, payload string
	for _, raw := range lines[1:] {
		name, value, ok := field(PlainLine(raw))
		if !ok {
			continue
		}
		switch name {
		case fieldStatus:
			switch value {
			case statusText[cstore.TicketTicketReviewStatusPassed]:
				status = cstore.TicketTicketReviewStatusPassed
			case statusText[cstore.TicketTicketReviewStatusFailed]:
				status = cstore.TicketTicketReviewStatusFailed
			default:
				status = ""
			}
		case fieldSeal:
			seal = ""
			if validSeal(value) {
				seal = value
			}
		case fieldPayload:
			// The record is read from the line as written: Markdown marks set aside elsewhere are part of its
			// alphabet. A tracker that escaped them added backslashes only.
			payload = payloadToken(strings.ReplaceAll(raw, "\\", ""))
		}
	}
	if status == "" || seal == "" {
		return nil
	}
	if payload != "" {
		record := ReadPayload(status, payload)
		if record == nil || plainLines(Section(record.Shown(status), seal, &payload)) != plainLines(strings.Join(lines, "\n")) {
			payload = ""
		}
	}
	section := &cstore.TicketReviewSection{Status: status, Seal: seal}
	if payload != "" {
		section.Payload = &payload
	}
	return section
}

// field splits a plain line as `/^(.+?): (.*)$/` does: the name up to the first ": " after at least one
// character, and the rest.
func field(plain string) (string, string, bool) {
	if plain == "" {
		return "", "", false
	}
	_, size := jsjson.DecodeRune(plain, 0)
	index := strings.Index(plain[size:], ": ")
	if index < 0 {
		return "", "", false
	}
	index += size
	return plain[:index], plain[index+2:], true
}

func validSeal(value string) bool {
	if len(value) < 16 || len(value) > 64 {
		return false
	}
	for i := 0; i < len(value); i++ {
		if c := value[i]; !(c >= '0' && c <= '9' || c >= 'a' && c <= 'f') {
			return false
		}
	}
	return true
}

func tokenChar(c byte) bool {
	return c >= 'A' && c <= 'Z' || c >= 'a' && c <= 'z' || c >= '0' && c <= '9' || c == '_' || c == '-'
}

// payloadToken finds the record in a section line as `/리뷰 기록:\s*`?([A-Za-z0-9_-]+)`?\s*$/` does: at the first
// "리뷰 기록:" after which only white space, an optional backtick, the record's characters, an optional backtick
// and white space follow to the end. Empty when no occurrence reads so.
func payloadToken(line string) string {
	prefix := fieldPayload + ":"
	for from := 0; ; {
		index := strings.Index(line[from:], prefix)
		if index < 0 {
			return ""
		}
		at := from + index + len(prefix)
		if token, ok := tokenAfter(line[at:]); ok {
			return token
		}
		from = from + index + 1
	}
}

func tokenAfter(s string) (string, bool) {
	i := skipSpace(s, 0)
	if i < len(s) && s[i] == '`' {
		i++
	}
	start := i
	for i < len(s) && tokenChar(s[i]) {
		i++
	}
	if i == start {
		return "", false
	}
	token := s[start:i]
	if i < len(s) && s[i] == '`' {
		i++
	}
	return token, skipSpace(s, i) == len(s)
}

func skipSpace(s string, i int) int {
	for i < len(s) {
		r, size := jsjson.DecodeRune(s, i)
		if !jsjson.IsSpace(r) {
			break
		}
		i += size
	}
	return i
}
