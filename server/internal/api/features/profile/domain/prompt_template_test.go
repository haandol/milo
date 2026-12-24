package profiledomain

import (
	"crypto/sha256"
	"encoding/hex"
	"encoding/json"
	"errors"
	"os"
	"strings"
	"testing"
	"time"

	cstore "github.com/haandol/milo/server/internal/contract/store"
)

func ptr[T any](v T) *T { return &v }

func utc(year int, month time.Month, day int) float64 {
	return float64(time.Date(year, month, day, 0, 0, 0, 0, time.UTC).UnixMilli())
}

// The request of tests/prompt-template.test.ts.
func testRequest() TemplateRequest {
	created := utc(2026, 11, 19)
	return TemplateRequest{
		ID:    "request-1",
		Title: "Fix the order lookup",
		Body:  "Orders of other users are visible.",
		Source: cstore.WorkRequestSource{Provider: "linear", ObjectID: "lin_1", Revision: "r1",
			URL: ptr("https://linear.app/x/ABC-7")},
		CreatedAt: utc(2026, 11, 20),
		UpdatedAt: utc(2026, 11, 21),
		Ticket: &cstore.TicketSnapshot{Identifier: ptr("ABC-7"), State: ptr("In Progress"), Labels: []string{"agent"},
			Priority: ptr(2.0), CreatedAt: &created, ObservedAt: utc(2026, 11, 21)},
	}
}

func issueOf(t *testing.T, request TemplateRequest) TemplateIssue {
	t.Helper()
	issue, err := TemplateIssueOf(request)
	if err != nil {
		t.Fatal(err)
	}
	return issue
}

// The same body is judged under each of these: a ticket with labels, and a request without a ticket.
func testInputs(t *testing.T) []TemplateInput {
	ticketed := issueOf(t, testRequest())
	ticketlessRequest := testRequest()
	ticketlessRequest.Ticket = nil
	ticketlessRequest.Source = cstore.WorkRequestSource{Provider: cstore.Direct}
	ticketless := issueOf(t, ticketlessRequest)
	return []TemplateInput{
		{Issue: ticketed},
		{Issue: ticketed, Attempt: ptr(2.0)},
		{Issue: ticketless},
		{Issue: ticketless, Attempt: ptr(1.0)},
	}
}

func outcomeOf(body string, input TemplateInput) string {
	text, err := RenderWorkTemplate(body, input)
	if err != nil {
		var templateErr *TemplateError
		if errors.As(err, &templateErr) {
			return "TemplateError:" + string(templateErr.Phase)
		}
		return err.Error()
	}
	return text
}

func TestRendersTheIssueAndAttemptVariablesAndABodyWithoutTemplateSyntaxAsItself(t *testing.T) {
	issue := issueOf(t, testRequest())
	body := "{{ issue.identifier }} {{ issue.title }} [{% for l in issue.labels %}{{ l }}{% endfor %}]{% if attempt %} retry {{ attempt }}{% endif %}"
	if got := outcomeOf(body, TemplateInput{Issue: issue}); got != "ABC-7 Fix the order lookup [agent]" {
		t.Fatalf("first round: %q", got)
	}
	if got := outcomeOf(body, TemplateInput{Issue: issue, Attempt: ptr(2.0)}); got != "ABC-7 Fix the order lookup [agent] retry 2" {
		t.Fatalf("second round: %q", got)
	}
	if got := outcomeOf("Keep the contract.", TemplateInput{Issue: issue}); got != "Keep the contract." {
		t.Fatalf("plain body: %q", got)
	}
	if issue.ID != "lin_1" || *issue.State != "In Progress" || *issue.Priority != 2 ||
		*issue.CreatedAt != "2026-11-19T00:00:00.000Z" {
		t.Fatalf("issue: %+v", issue)
	}
}

func TestUsesTheRequestItselfWhenThereIsNoTicket(t *testing.T) {
	request := testRequest()
	request.Ticket = nil
	request.Source = cstore.WorkRequestSource{Provider: cstore.Direct}
	issue := issueOf(t, request)
	if issue.ID != "request-1" || issue.Identifier != "request-1" || issue.State != nil || len(issue.Labels) != 0 ||
		issue.URL != nil {
		t.Fatalf("issue: %+v", issue)
	}
}

func TestFailsStrictly(t *testing.T) {
	issue := issueOf(t, testRequest())
	for _, c := range []struct{ label, body, phase string }{
		{"an unknown variable", "{{ issue.secret }}", "render"},
		{"a prototype property", "{{ issue.title.constructor }}", "render"},
		{"an unknown filter", "{{ issue.title | upcase_all }}", "parse"},
		{"a file include", "{% include '/etc/passwd' %}", "parse"},
		{"a render of another template", "{% render 'x' %}", "parse"},
	} {
		t.Run(c.label, func(t *testing.T) {
			_, err := RenderWorkTemplate(c.body, TemplateInput{Issue: issue})
			var templateErr *TemplateError
			if !errors.As(err, &templateErr) || string(templateErr.Phase) != c.phase {
				t.Fatalf("got %v", err)
			}
		})
	}
}

func TestReportsAParseProblemWithoutEchoingTheBody(t *testing.T) {
	if problem := TemplateProblem("{% if %}secret-value"); problem == "" || strings.Contains(problem, "secret-value") {
		t.Fatalf("problem: %q", problem)
	}
	if problem := TemplateProblem("plain text"); problem != "" {
		t.Fatalf("plain text: %q", problem)
	}
}

// expectEverywhere checks a body's outcome under every input and its problem.
func expectEverywhere(t *testing.T, inputs []TemplateInput, body, outcome, problem string) {
	t.Helper()
	for i, input := range inputs {
		if got := outcomeOf(body, input); got != outcome {
			t.Fatalf("input %d: %q", i, got)
		}
	}
	if got := TemplateProblem(body); !strings.Contains(got, problem) || got == "" {
		t.Fatalf("problem: %q", got)
	}
}

func TestFailsABodyThatReadsAnUndefinedPathWhateverTheValues(t *testing.T) {
	inputs := testInputs(t)
	for _, c := range [][2]string{
		{"a property of a field that is always null", "{{ issue.branch_name.unknown_field }}"},
		{"a property of the attempt", "Work{{ attempt.unknown_field }}."},
		{"a property of the state", "In {{ issue.state.unknown_field }}."},
		{"a property of a number", "{{ issue.priority.size }}"},
		{"a property of a text other than its size", "{{ issue.title.first }}"},
		{"an unknown property of a list", "{{ issue.labels.unknown_field }}"},
		{"an unknown field of a blocker", "{{ issue.blocked_by.first.unknown_field }}"},
		{"an unknown field of a blocker in a loop", "{% for b in issue.blocked_by %}{{ b.unknown_field }}{% endfor %}"},
		{"a property of a label in a loop", "{% for l in issue.labels %}{{ l.unknown_field }}{% endfor %}"},
		{"a branch never taken", "{% if false %}{{ issue.unknown_field }}{% endif %}Go."},
		{"a branch taken only for some tickets", "{% if issue.labels.size > 0 %}{{ issue.unknown_field }}{% endif %}Go."},
		{"a property of an assigned field", "{% assign b = issue.branch_name %}{{ b.unknown_field }}"},
		{"a name assigned only on later rounds", "{% if attempt %}{% assign note = 'Retry' %}{% endif %}{{ note }}"},
		{"a loop variable after its loop", "{% for l in issue.labels %}{% endfor %}{{ l }}"},
		{"the loop record outside a loop", "{{ forloop.index }}"},
		{"an unknown property of the loop record", "{% for l in issue.labels %}{{ forloop.parentloop }}{% endfor %}"},
		{"a field named by a value", "{{ issue[issue.title] }}"},
		{"a list indexed by text", "{{ issue.labels[issue.title] }}"},
		{"a top-level variable", "{{ ticket }}"},
		{"a default filter", "{{ issue.unknown_field | default: 'x' }}"},
		{"an unless condition", "{% unless issue.unknown_field %}a{% endunless %}"},
		{"a comparison", "{% if issue.unknown_field == 'x' %}a{% endif %}"},
		{"a case", "{% case issue.unknown_field %}{% when 1 %}a{% endcase %}"},
		{"a when value", "{% case issue.title %}{% when issue.unknown_field %}a{% endcase %}"},
		{"a loop collection", "{% for x in issue.unknown_field %}{{ x }}{% endfor %}"},
		{"a loop limit", "{% for x in issue.labels limit: issue.unknown_field %}{{ x }}{% endfor %}"},
		{"a table row", "{% tablerow x in issue.unknown_field %}{{ x }}{% endtablerow %}"},
		{"an assignment", "{% assign x = issue.unknown_field %}{{ x }}"},
		{"a capture", "{% capture x %}{{ issue.unknown_field }}{% endcapture %}{{ x }}"},
		{"an echo", "{% echo issue.unknown_field %}"},
		{"a liquid tag", "{% liquid\necho issue.unknown_field\n%}"},
		{"a cycle", `{% for l in issue.labels %}{% cycle issue.unknown_field, "b" %}{% endfor %}`},
		{"a filter argument", "{{ issue.title | append: issue.unknown_field }}"},
		{"a bracket", "{{ issue['unknown_field'] }}"},
		{"a range bound", "{% for i in (1..issue.unknown_field) %}{{ i }}{% endfor %}"},
	} {
		t.Run(c[0], func(t *testing.T) {
			expectEverywhere(t, inputs, c[1], "TemplateError:render", "정의되지 않은 변수")
		})
	}
}

func TestRendersADefinedPathOfAnEmptyOrAbsentValueAsNothing(t *testing.T) {
	inputs := testInputs(t)
	body := "[{{ issue.labels.first }}|{{ issue.labels.last }}|{{ issue.labels[0] }}|{{ issue.labels[-1] }}|" +
		"{{ issue.labels[3] }}|{{ issue.labels.size }}|{{ issue.labels.first.size }}|{{ issue.state.size }}|" +
		"{{ issue.blocked_by.first.identifier }}|{{ issue.blocked_by.size }}]" +
		"{% if issue.labels.first %} Labelled {{ issue.labels.first }}.{% endif %}" +
		"{% if issue.blocked_by.first %} Blocked.{% endif %}" +
		"{% for b in issue.blocked_by %} After {{ b.identifier }} ({{ b.state }}).{% endfor %} Go."
	if problem := TemplateProblem(body); problem != "" {
		t.Fatal(problem)
	}
	if got := outcomeOf(body, inputs[2]); got != "[|||||0||||0] Go." {
		t.Fatalf("ticketless: %q", got)
	}
	if got := outcomeOf(body, inputs[0]); got != "[agent|agent|agent|agent||1|5|11||0] Labelled agent. Go." {
		t.Fatalf("ticketed: %q", got)
	}
	blocked := inputs[0]
	blocked.Issue.BlockedBy = []TemplateBlocker{{ID: ptr("lin_2"), Identifier: ptr("ABC-2"), State: ptr("In Review")}}
	got := outcomeOf("{% for b in issue.blocked_by %}After {{ b.identifier }} ({{ b.state }}).{% endfor %}", blocked)
	if got != "After ABC-2 (In Review)." {
		t.Fatalf("blocked: %q", got)
	}
}

func TestReadsTheBodysOwnNamesWholeLoopRecordsInTheirLoopAndANameEveryBranchAssigns(t *testing.T) {
	inputs := testInputs(t)
	body := "{% if attempt %}{% assign note = 'Retry' %}{% else %}{% assign note = 'First' %}{% endif %}{{ note }}." +
		"{% assign shout = issue.title | upcase %} {{ shout }}." +
		"{% capture key %}{{ issue.identifier }}{% endcapture %} {{ key | size }}." +
		"{% for l in issue.labels %} {{ forloop.index }}:{{ l }}:{{ l.size }}{% endfor %}" +
		"{% for i in (1..attempt) %} {{ issue.labels[i] }}{% endfor %}"
	if problem := TemplateProblem(body); problem != "" {
		t.Fatal(problem)
	}
	if got := outcomeOf(body, inputs[0]); got != "First. FIX THE ORDER LOOKUP. 5. 1:agent:5" {
		t.Fatalf("first: %q", got)
	}
	if got := outcomeOf(body, inputs[1]); got != "Retry. FIX THE ORDER LOOKUP. 5. 1:agent:5  " {
		t.Fatalf("retry: %q", got)
	}
	if got := outcomeOf("{% assign shout = issue.title | upcase %}{{ shout.size }}", inputs[0]); got != "TemplateError:render" {
		t.Fatalf("computed property: %q", got)
	}
}

func TestRefusesACandidateBodyThatReadsAnUndefinedPathWithoutEchoingTheBody(t *testing.T) {
	if p := TemplateProblem(`{{ issue.labels | where_exp: "l", "secret-value.token" }}`); strings.Contains(p, "secret-value") {
		t.Fatal(p)
	}
	p := TemplateProblem("{{ issue.branch_name.secret-value }}")
	if !strings.Contains(p, "정의되지 않은 변수") || strings.Contains(p, "secret-value") {
		t.Fatal(p)
	}
	if p := TemplateProblem("{{ issue.title | upcase_all }}"); !strings.Contains(p, "지원하지 않는") {
		t.Fatal(p)
	}
	if p := TemplateProblem("Work on {{ issue.identifier }}{% if attempt %}, attempt {{ attempt }}{% endif %}."); p != "" {
		t.Fatal(p)
	}
}

// Each filter that evaluates its second argument as an expression; <E> stands for the expression.
var expressionFilterBodies = [][2]string{
	{"where_exp", `Go{{ issue.labels | where_exp: "l", "<E>" | size }}.`},
	{"reject_exp", `Go{{ issue.labels | reject_exp: "l", "<E>" | size }}.`},
	{"group_by_exp", `Go{{ issue.labels | group_by_exp: "l", "<E>" | size }}.`},
	{"has_exp", `Go{% if issue.labels | has_exp: "l", "<E>" %}!{% endif %}.`},
	{"find_exp", `Go{{ issue.labels | find_exp: "l", "<E>" }}.`},
	{"find_index_exp", `Go{{ issue.labels | find_index_exp: "l", "<E>" }}.`},
}

func TestFailsABodyWhoseFilterExpressionReadsAnUndefinedPath(t *testing.T) {
	inputs := testInputs(t)
	for _, f := range expressionFilterBodies {
		for _, e := range [][2]string{
			{"an unknown variable", "secret.token"},
			{"an unknown field of the element", "l.unknown_field"},
			{"a property of the attempt", "attempt.unknown_field"},
			{"an unknown field of the issue", "issue.unknown_field == 'x'"},
		} {
			t.Run(f[0]+" "+e[0], func(t *testing.T) {
				expectEverywhere(t, inputs, strings.Replace(f[1], "<E>", e[1], 1), "TemplateError:render", "정의되지 않은 변수")
			})
		}
	}
}

func TestFailsAFilterExpressionTheCheckCannotJudge(t *testing.T) {
	inputs := testInputs(t)
	for _, c := range [][2]string{
		{"an expression an assigned name holds", `{% assign e = "l == 'agent'" %}{{ issue.labels | where_exp: "l", e }}`},
		{"an expression the ticket's text holds", `{{ issue.labels | where_exp: "l", issue.title }}`},
		{"an element name a variable holds", `{{ issue.labels | where_exp: issue.title, "l == 'agent'" }}`},
		{"no expression", `{{ issue.labels | find_exp: "l" }}`},
		{"a keyword element name", `{{ issue.labels | where_exp: l: "x", "l == 'agent'" }}`},
		{"an unknown field of a blocker", `{{ issue.blocked_by | where_exp: "b", "b.unknown_field" | size }}`},
		{"a field the element lacks, under a name it shadows", `{{ issue.blocked_by | find_exp: "issue", "issue.title" }}`},
		{"a property of an element of a computed list", `{{ issue.labels | sort | where_exp: "l", "l.size > 1" }}`},
		{"an unknown field inside a nested expression",
			`{{ issue.labels | where_exp: "l", "issue.blocked_by | has_exp: 'b', 'b.unknown_field'" | size }}`},
		{"the element name after the filter", `{{ issue.labels | where_exp: "l", "l == 'agent'" }}{{ l }}`},
		{"the loop record in an expression outside a loop", `{{ issue.labels | find_exp: "l", "forloop.first" }}`},
		{"an expression in an assignment", `{% assign hits = issue.labels | where_exp: "l", "secret.token" %}Fix {{ issue.title }}.`},
	} {
		t.Run(c[0], func(t *testing.T) {
			expectEverywhere(t, inputs, c[1], "TemplateError:render", "정의되지 않은 변수")
		})
	}
}

func TestFailsAFilterExpressionThatUsesAnUnknownFilterAsAParseError(t *testing.T) {
	inputs := testInputs(t)
	for _, c := range [][2]string{
		{"an unknown filter", `{{ issue.labels | where_exp: "l", "l | shout" }}`},
		{"an unknown filter in a nested expression", `{{ issue.labels | has_exp: "l", "issue.labels | where_exp: 'm', 'm | shout'" }}`},
	} {
		t.Run(c[0], func(t *testing.T) { expectEverywhere(t, inputs, c[1], "TemplateError:parse", "지원하지 않는") })
	}
}

func TestRendersFilterExpressionsOverEachElement(t *testing.T) {
	inputs := testInputs(t)
	body := `[{{ issue.labels | where_exp: "l", "l == 'agent'" | size }}|` +
		`{{ issue.labels | reject_exp: "l", "l contains 'ag'" | size }}|` +
		`{{ issue.labels | find_exp: "l", "l.size > 2" }}|` +
		`{{ issue.labels | find_index_exp: "l", "l == issue.state" }}|` +
		`{{ issue.blocked_by | where_exp: "b", "b.state != 'Done' and b.identifier" | size }}|` +
		`{{ issue.labels | group_by_exp: "l", "l.size" | size }}|` +
		`{{ issue.labels | sort | where_exp: "l", "l == 'agent'" | size }}|` +
		`{{ issue.labels | where_exp: "l", "issue.labels | has_exp: 'm', 'm == l'" | size }}|` +
		`{{ issue.blocked_by | find_exp: "issue", "issue.state" }}]` +
		`{% for x in issue.labels %} {{ issue.labels | find_index_exp: "l", "l == x and forloop.first" }}{% endfor %}` +
		`{% if issue.labels | has_exp: "l", "l == 'agent' and attempt" %} Retry agent {{ attempt }}.{% endif %}`
	if p := TemplateProblem(body); p != "" {
		t.Fatal(p)
	}
	for i, want := range map[int]string{0: "[1|0|agent||0|1|1|1|] 0", 1: "[1|0|agent||0|1|1|1|] 0 Retry agent 2.",
		2: "[0|0|||0|0|0|0|]"} {
		if got := outcomeOf(body, inputs[i]); got != want {
			t.Fatalf("input %d: %q", i, got)
		}
	}
	blocked := inputs[0]
	blocked.Issue.BlockedBy = []TemplateBlocker{{ID: ptr("lin_2"), Identifier: ptr("ABC-2"), State: ptr("In Review")}}
	got := outcomeOf(`{{ issue.blocked_by | where_exp: "b", "b.state != 'Done' and b.identifier" | size }} blocker(s)`, blocked)
	if got != "1 blocker(s)" {
		t.Fatalf("blocked: %q", got)
	}
}

// Where a tag sits in a body; <T> stands for the tag.
var places = [][2]string{
	{"at the top level", "<T> Go."},
	{"in a loop over the labels", "{% for l in issue.labels %}<T>{% endfor %}Go."},
	{"in a branch of later rounds", "{% if attempt %}<T>{% endif %}Go."},
	{"in a branch never taken", "{% if false %}<T>{% endif %}Go."},
}

func TestFailsAFilterExpressionTheEngineReadsOnlyInPartAsAParseError(t *testing.T) {
	inputs := testInputs(t)
	for _, f := range expressionFilterBodies {
		for _, e := range [][2]string{
			{"an unknown filter after another value", "l, l | nope"},
			{"an unknown variable after another value", "l == 'agent', issue.unknown_field"},
			{"an unknown variable after a closing parenthesis", "l ) issue.unknown_field"},
			{"a known filter after another value", "l, l | upcase"},
		} {
			for _, p := range places {
				tag := strings.Replace(f[1][2:len(f[1])-1], "<E>", e[1], 1)
				body := strings.Replace(p[1], "<T>", tag, 1)
				t.Run(f[0]+" "+e[0]+" "+p[0], func(t *testing.T) {
					expectEverywhere(t, inputs, body, "TemplateError:parse", "지원하지 않는")
				})
			}
		}
	}
}

func TestFailsANestedExpressionThatHoldsTextAfterTheValueItReads(t *testing.T) {
	expectEverywhere(t, testInputs(t), `{{ issue.labels | has_exp: "l", "issue.labels | where_exp: 'm', 'm, m | nope'" }} Go.`,
		"TemplateError:parse", "지원하지 않는")
}

func TestFailsAnUnknownFilterInATagArgumentAsAParseError(t *testing.T) {
	inputs := testInputs(t)
	for _, c := range [][2]string{
		{"a cycle candidate", `{% cycle "a" | shout, "b" %}`},
		{"a later cycle candidate", `{% cycle "a", issue.title | shout %}`},
		{"a cycle candidate after its group", `{% cycle "g": "a" | shout, "b" %}`},
		{"a cycle candidate with arguments", `{% cycle "a" | shout: issue.title, "b" %}`},
		{"a case value", `{% case issue.title | shout %}{% when "a" %}A{% endcase %}`},
		{"a when value", `{% case issue.title %}{% when "a" | shout %}A{% endcase %}`},
		{"a later when value", `{% case issue.title %}{% when "a", "b" | shout %}A{% endcase %}`},
		{"a loop collection", `{% for x in issue.labels | shout %}{{ x }}{% endfor %}`},
		{"a loop option", `{% for x in issue.labels limit: 1 | shout %}{{ x }}{% endfor %}`},
		{"a table row collection", `{% tablerow x in issue.labels | shout %}{{ x }}{% endtablerow %}`},
		{"a table row option", `{% tablerow x in issue.labels cols: 1 | shout %}{{ x }}{% endtablerow %}`},
		{"an increment name", `{% increment counter | shout %}`},
		{"a decrement name", `{% decrement counter | shout %}`},
		{"an echo", `{% echo issue.title | shout %}`},
		{"an assignment", `{% assign x = issue.title | shout %}{{ x }}`},
		{"an elsif condition", `{% if false %}{% elsif issue.title | shout %}y{% endif %}`},
		{"an unless condition", `{% unless issue.title | shout %}y{% endunless %}`},
		{"a cycle in a liquid tag", "{% liquid\ncycle \"a\" | shout\n%}"},
		{"a when in a liquid tag", "{% liquid\ncase issue.title\nwhen \"a\" | shout\necho \"A\"\nendcase\n%}"},
		{"an output after another value", `{{ "a", issue.title | shout }}`},
		{"an inherited property of the filter table", `{{ issue.title | constructor }}`},
		{"an inherited property in a cycle candidate", `{% cycle "a" | toString, "b" %}`},
	} {
		for _, p := range places {
			body := strings.Replace(p[1], "<T>", c[1], 1)
			t.Run(c[0]+" "+p[0], func(t *testing.T) {
				expectEverywhere(t, inputs, body, "TemplateError:parse", "지원하지 않는")
			})
		}
	}
}

func TestFailsTagArgumentsTheEngineWouldSkipAsAParseError(t *testing.T) {
	inputs := testInputs(t)
	for _, c := range [][2]string{
		{"a value after an output", "{{ issue.title, issue.unknown_field }}"},
		{"text after a closing parenthesis", "{{ issue.title ) issue.unknown_field }}"},
		{"a value after an assignment", "{% assign x = issue.title, issue.unknown_field %}{{ x }}"},
		{"a value after a condition", "{% if issue.title, issue.unknown_field %}y{% endif %}"},
		{"a value after an echo", "{% echo issue.title, issue.unknown_field %}"},
		{"a value after a case", `{% case issue.title, issue.unknown_field %}{% when "a" %}A{% endcase %}`},
		{"text after a when value", `{% case issue.title %}{% when "a" junk %}A{% endcase %}`},
		{"a when separator without a value", `{% case issue.title %}{% when "a", %}A{% endcase %}`},
		{"a when after the else", "{% case issue.title %}{% else %}E{% when issue.unknown_field %}W{% endcase %}"},
		{"a second else of a case", "{% case issue.title %}{% else %}E{% else %}F{% endcase %}"},
		{"content before the first when", `{% case issue.title %}{{ issue.unknown_field }}{% when "a" %}A{% endcase %}`},
		{"text between cycle candidates", `{% cycle "a" ) issue.unknown_field, "b" %}`},
		{"text after a loop collection", "{% for x in issue.labels, junk %}{{ x }}{% endfor %}"},
		{"an unknown loop option", "{% for x in issue.labels step: 2 %}{{ x }}{% endfor %}"},
		{"a loop option without its value", "{% for x in issue.labels limit %}{{ x }}{% endfor %}"},
		{"a value of a loop flag", "{% for x in issue.labels reversed: 1 %}{{ x }}{% endfor %}"},
		{"an option a table row does not take", "{% tablerow x in issue.labels reversed %}{{ x }}{% endtablerow %}"},
		{"a second counter name", "{% increment counter other %}"},
		{"a counter path", "{% increment issue.title %}"},
		{"a counter without a name", "{% decrement %}"},
		{"text after a capture name", "{% capture x junk %}a{% endcapture %}{{ x }}"},
		{"text after an end tag", "{% unless false %}a{% endunless junk %}"},
		{"text after an else", "{% case issue.title %}{% else junk %}E{% endcase %}"},
		{"text after a break", "{% for x in issue.labels %}{% break junk %}{% endfor %}"},
		{"text after a comment tag", "{% comment junk %}x{% endcomment %}"},
		{"text after a raw tag", "{% raw junk %}x{% endraw %}"},
		{"text after a line of a liquid tag", "{% liquid\nfor x in issue.labels, junk\necho x\nendfor\n%}"},
	} {
		for _, p := range places {
			body := strings.Replace(p[1], "<T>", c[1], 1)
			t.Run(c[0]+" "+p[0], func(t *testing.T) {
				expectEverywhere(t, inputs, body, "TemplateError:parse", "지원하지 않는")
			})
		}
	}
}

func TestReportsATagArgumentProblemWithoutEchoingTheBody(t *testing.T) {
	for _, body := range []string{`{% cycle "secret-value" | shout, "b" %}`, "{% for x in issue.labels secret-value: 1 %}{% endfor %}"} {
		if p := TemplateProblem(body); p == "" || strings.Contains(p, "secret-value") {
			t.Fatalf("%s: %q", body, p)
		}
	}
}

func TestRendersEveryTagFormWhoseArgumentsTheCheckReadsWhole(t *testing.T) {
	inputs := testInputs(t)
	body := `{% cycle "a", "b" %}{% cycle "a", "b" %}|` +
		`{% cycle "g": "x" | upcase, issue.identifier %}|` +
		`{% case issue.title %} {% when "x", "Fix the order lookup" or "y" %}hit{% else %}miss{% endcase %}|` +
		"{% for x in issue.labels limit: 1, offset: 0 reversed %}{{ x }}{% else %}none{% endfor %}|" +
		"{% for i in (1..3) offset: attempt %}{{ i }}{% endfor %}|" +
		"{% tablerow x in issue.labels cols: 2 limit: 1 offset: 0 %}{{ x }}{% endtablerow %}|" +
		"{% increment n %}{% increment n %}{% decrement m %}|" +
		`{% capture "k" %}v{% endcapture %}{{ k }}|` +
		"{% liquid\nassign y = issue.title | upcase\necho y\n%}|" +
		"{%- if attempt -%} retry {%- endif -%}|" +
		"{% comment %}{{ anything | shout }}{% endcomment %}" +
		"{% raw %}{{ issue.unknown_field | shout }}{% endraw %}" +
		"{% # an inline note %}"
	if p := TemplateProblem(body); p != "" {
		t.Fatal(p)
	}
	if got := outcomeOf(body, inputs[0]); got != `ab|X|hit|agent|123|<tr class="row1"><td class="col1">agent</td></tr>|01-1|v|FIX THE ORDER LOOKUP||{{ issue.unknown_field | shout }}` {
		t.Fatalf("ticketed: %q", got)
	}
	if got := outcomeOf(body, inputs[3]); got != "ab|X|hit|none|23||01-1|v|FIX THE ORDER LOOKUP|retry|{{ issue.unknown_field | shout }}" {
		t.Fatalf("ticketless retry: %q", got)
	}
}

func TestStopsARenderThatOutlastsItsTimeBeforeTheNextNode(t *testing.T) {
	start := time.Unix(0, 0)
	calls := 0
	clock := func() time.Time {
		calls++
		// Every reading of the clock is 300 ms after the one before.
		return start.Add(time.Duration(calls) * 300 * time.Millisecond)
	}
	input := testInputs(t)[0]
	if _, err := renderAt("a{{ issue.id }}b{{ issue.id }}c{{ issue.id }}d", input, clock); err == nil {
		t.Fatal("a render past its time finished")
	}
	calls = 0
	if got, err := renderAt("ab", input, clock); err != nil || got != "ab" {
		t.Fatalf("a short render: %q %v", got, err)
	}
}

func TestRefusesABodyOverTheParseLimit(t *testing.T) {
	if p := TemplateProblem(strings.Repeat("x", parseLimit)); p != "" {
		t.Fatal(p)
	}
	if p := TemplateProblem(strings.Repeat("x", parseLimit+1)); p != templateSyntaxProblem {
		t.Fatalf("over the limit: %q", p)
	}
}

// The TypeScript outcomes of every recorded body, input by input.

type fixtureIssue struct {
	ID          string   `json:"id"`
	Identifier  string   `json:"identifier"`
	Title       string   `json:"title"`
	Description string   `json:"description"`
	Priority    *float64 `json:"priority"`
	State       *string  `json:"state"`
	BranchName  *string  `json:"branch_name"`
	URL         *string  `json:"url"`
	Labels      []string `json:"labels"`
	BlockedBy   []struct {
		ID         *string `json:"id"`
		Identifier *string `json:"identifier"`
		State      *string `json:"state"`
	} `json:"blocked_by"`
	CreatedAt *string `json:"created_at"`
	UpdatedAt *string `json:"updated_at"`
}

type fixtureInput struct {
	Issue   fixtureIssue `json:"issue"`
	Attempt *float64     `json:"attempt"`
}

func (f fixtureInput) input() TemplateInput {
	in := TemplateInput{Attempt: f.Attempt, Issue: TemplateIssue{
		ID: f.Issue.ID, Identifier: f.Issue.Identifier, Title: f.Issue.Title, Description: f.Issue.Description,
		Priority: f.Issue.Priority, State: f.Issue.State, BranchName: f.Issue.BranchName, URL: f.Issue.URL,
		Labels: f.Issue.Labels, CreatedAt: f.Issue.CreatedAt, UpdatedAt: f.Issue.UpdatedAt,
		BlockedBy: []TemplateBlocker{},
	}}
	for _, b := range f.Issue.BlockedBy {
		in.Issue.BlockedBy = append(in.Issue.BlockedBy, TemplateBlocker{ID: b.ID, Identifier: b.Identifier, State: b.State})
	}
	return in
}

type profileFixture struct {
	Now       float64        `json:"now"`
	Inputs    []fixtureInput `json:"inputs"`
	Templates []struct {
		Body     *string  `json:"body"`
		Repeat   []any    `json:"repeat"`
		Problem  *string  `json:"problem"`
		Outcomes []string `json:"outcomes"`
	} `json:"templates"`
	Issues []struct {
		Request struct {
			ID        string                   `json:"id"`
			Title     string                   `json:"title"`
			Body      string                   `json:"body"`
			Source    cstore.WorkRequestSource `json:"source"`
			CreatedAt float64                  `json:"createdAt"`
			UpdatedAt float64                  `json:"updatedAt"`
			Ticket    *cstore.TicketSnapshot   `json:"ticket"`
		} `json:"request"`
		Issue fixtureIssue `json:"issue"`
	} `json:"issues"`
	Instructions []struct {
		Run           cstore.RunsClass `json:"run"`
		Request       *json.RawMessage `json:"request"`
		EarlierRounds int              `json:"earlierRounds"`
		Result        string           `json:"result"`
	} `json:"instructions"`
}

func loadFixture(t *testing.T) []byte {
	t.Helper()
	data, err := os.ReadFile("testdata/profile-domain.json")
	if err != nil {
		t.Fatal(err)
	}
	return data
}

func TestRendersEveryRecordedBodyAsTheTypeScriptEngineDoes(t *testing.T) {
	var f profileFixture
	if err := json.Unmarshal(loadFixture(t), &f); err != nil {
		t.Fatal(err)
	}
	clock := func() time.Time { return time.UnixMilli(int64(f.Now)) }
	for i, c := range f.Templates {
		var body string
		if c.Body != nil {
			body = *c.Body
		} else {
			body = strings.Repeat(c.Repeat[0].(string), int(c.Repeat[1].(float64)))
		}
		problem := ""
		if c.Problem != nil {
			problem = *c.Problem
		}
		if got := TemplateProblem(body); got != problem {
			t.Errorf("template %d %q: problem %q, TypeScript %q", i, short(body), got, problem)
		}
		for j, in := range f.Inputs {
			got, err := renderAt(body, in.input(), clock)
			if err != nil {
				var templateErr *TemplateError
				if !errors.As(err, &templateErr) {
					t.Fatalf("template %d: %v", i, err)
				}
				got = "TemplateError:" + string(templateErr.Phase)
			} else if len(got) > 2000 && length16(got) > 2000 {
				sum := sha256.Sum256([]byte(got))
				got = "sha256:" + hex.EncodeToString(sum[:])
			}
			if got != c.Outcomes[j] {
				t.Errorf("template %d %q input %d:\n got  %q\n want %q", i, short(body), j, got, c.Outcomes[j])
			}
		}
	}
}

func short(s string) string {
	if len(s) > 120 {
		return s[:120] + "…"
	}
	return s
}

func TestBuildsTheIssueOfARequestAsTypeScriptDoes(t *testing.T) {
	var f profileFixture
	if err := json.Unmarshal(loadFixture(t), &f); err != nil {
		t.Fatal(err)
	}
	for i, c := range f.Issues {
		r := c.Request
		got, err := TemplateIssueOf(TemplateRequest{ID: r.ID, Title: r.Title, Body: r.Body, Source: r.Source,
			CreatedAt: r.CreatedAt, UpdatedAt: r.UpdatedAt, Ticket: r.Ticket})
		if err != nil {
			t.Fatalf("case %d: %v", i, err)
		}
		gotJSON, _ := json.Marshal(got)
		wantJSON, _ := json.Marshal(fixtureInput{Issue: c.Issue}.input().Issue)
		if string(gotJSON) != string(wantJSON) {
			t.Errorf("case %d:\n got  %s\n want %s", i, gotJSON, wantJSON)
		}
	}
}

func TestBuildsTheWorkInstructionsOfARunAsTypeScriptDoes(t *testing.T) {
	var f profileFixture
	if err := json.Unmarshal(loadFixture(t), &f); err != nil {
		t.Fatal(err)
	}
	for i, c := range f.Instructions {
		var request *TemplateRequest
		if c.Request != nil && string(*c.Request) != "null" {
			var r struct {
				ID        string                   `json:"id"`
				Title     string                   `json:"title"`
				Body      string                   `json:"body"`
				Source    cstore.WorkRequestSource `json:"source"`
				CreatedAt float64                  `json:"createdAt"`
				UpdatedAt float64                  `json:"updatedAt"`
				Ticket    *cstore.TicketSnapshot   `json:"ticket"`
			}
			if err := json.Unmarshal(*c.Request, &r); err != nil {
				t.Fatal(err)
			}
			request = &TemplateRequest{ID: r.ID, Title: r.Title, Body: r.Body, Source: r.Source,
				CreatedAt: r.CreatedAt, UpdatedAt: r.UpdatedAt, Ticket: r.Ticket}
		}
		got, err := WorkInstructions(c.Run, request, c.EarlierRounds)
		if err != nil {
			var templateErr *TemplateError
			if !errors.As(err, &templateErr) {
				t.Fatalf("case %d: %v", i, err)
			}
			got = "TemplateError:" + string(templateErr.Phase)
		}
		if got != c.Result {
			t.Errorf("case %d: %q, TypeScript %q", i, got, c.Result)
		}
	}
}

func TestRefusesARequestTimeOutsideTheRangeOfADate(t *testing.T) {
	request := testRequest()
	request.UpdatedAt = 9e15
	if _, err := TemplateIssueOf(request); !errors.Is(err, errInvalidTime) {
		t.Fatalf("got %v", err)
	}
}
