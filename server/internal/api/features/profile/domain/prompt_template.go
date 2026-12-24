package profiledomain

import (
	"errors"
	"math"
	"time"

	cstore "github.com/haandol/milo/server/internal/contract/store"
	"github.com/haandol/milo/server/internal/jsjson"
)

// TemplatePhase is where a strict work prompt template failed: when it was parsed and checked, or when it
// rendered.
type TemplatePhase string

// The phases of a template failure.
const (
	TemplateParse  TemplatePhase = "parse"
	TemplateRender TemplatePhase = "render"
)

// TemplateError is the failure of a strict work prompt template. It never carries the body.
type TemplateError struct{ Phase TemplatePhase }

func (e *TemplateError) Error() string {
	if e.Phase == TemplateParse {
		return "template_parse_error"
	}
	return "template_render_error"
}

// TemplateBlocker is a ticket that blocks the issue.
type TemplateBlocker struct {
	ID         *string
	Identifier *string
	State      *string
}

// TemplateIssue is Symphony's `issue` variable, with every normalized field.
type TemplateIssue struct {
	ID          string
	Identifier  string
	Title       string
	Description string
	Priority    *float64
	State       *string
	BranchName  *string
	URL         *string
	Labels      []string
	BlockedBy   []TemplateBlocker
	CreatedAt   *string
	UpdatedAt   *string
}

// TemplateInput is what a factory definition's body may read: `issue` and `attempt`, absent (null) on the
// first round.
type TemplateInput struct {
	Issue   TemplateIssue
	Attempt *float64
}

// The problems a body that is no strict template has; they never echo the body.
const (
	templateUndefinedProblem = "본문 템플릿이 정의되지 않은 변수를 씁니다. `issue`의 필드와 `attempt`만 쓸 수 있습니다."
	templateSyntaxProblem    = "본문 템플릿 구문이 올바르지 않거나 지원하지 않는 태그·필터를 씁니다."
)

// compile parses a body and checks it by reference: a syntax error, an unknown filter, a refused tag or any
// argument text the engine would skip is a parse error; a variable path that neither the template variables
// nor the body's own names define, wherever it appears (in a branch never taken and inside a filter's
// expression too), is a render error, as Symphony classes an unknown variable.
func compile(body string) ([]node, error) {
	templates, err := parseBody(body)
	if err != nil {
		return nil, &TemplateError{Phase: TemplateParse}
	}
	units := u16(body)
	tokens, err := newTokenizer(units, 0, len(units)).readTopLevelTokens()
	if err == nil {
		err = checkSyntax(tokens)
	}
	if err != nil {
		return nil, &TemplateError{Phase: TemplateParse}
	}
	if _, err := walk(templates, scopeShapes(templateVariables)); err != nil {
		if errors.Is(err, errSyntax) {
			return nil, &TemplateError{Phase: TemplateParse}
		}
		return nil, &TemplateError{Phase: TemplateRender}
	}
	return templates, nil
}

// TemplateProblem is why a body is not a strict template its work can render, judged as rendering judges it,
// or "" when it is one. A definition or profile candidate whose body would end its work with a template error
// is refused with it before it can be activated.
func TemplateProblem(body string) string {
	_, err := compile(body)
	var templateErr *TemplateError
	switch {
	case err == nil:
		return ""
	case errors.As(err, &templateErr) && templateErr.Phase == TemplateRender:
		return templateUndefinedProblem
	}
	return templateSyntaxProblem
}

// RenderWorkTemplate checks a body (see TemplateProblem) and renders it over the input. A body without
// template syntax renders as itself. Any failure is a *TemplateError.
func RenderWorkTemplate(body string, input TemplateInput) (string, error) {
	return renderAt(body, input, time.Now)
}

func renderAt(body string, input TemplateInput, now func() time.Time) (string, error) {
	templates, err := compile(body)
	if err != nil {
		return "", err
	}
	ctx := newRenderCtx(input.value(), now)
	out, err := ctx.renderTemplates(templates, nil)
	if err != nil {
		return "", &TemplateError{Phase: TemplateRender}
	}
	return out, nil
}

func nullableText(s *string) any {
	if s == nil {
		return jsNull
	}
	return *s
}

func nullableNumber(n *float64) any {
	if n == nil {
		return jsNull
	}
	return *n
}

// value is the input as the engine reads it, its keys in the order the TypeScript input has them.
func (in TemplateInput) value() *jsjson.Object {
	labels := make([]any, len(in.Issue.Labels))
	for i, label := range in.Issue.Labels {
		labels[i] = label
	}
	blockers := make([]any, len(in.Issue.BlockedBy))
	for i, b := range in.Issue.BlockedBy {
		blockers[i] = jsjson.Obj("id", nullableText(b.ID), "identifier", nullableText(b.Identifier),
			"state", nullableText(b.State))
	}
	issue := jsjson.Obj(
		"id", in.Issue.ID,
		"identifier", in.Issue.Identifier,
		"title", in.Issue.Title,
		"description", in.Issue.Description,
		"priority", nullableNumber(in.Issue.Priority),
		"state", nullableText(in.Issue.State),
		"branch_name", nullableText(in.Issue.BranchName),
		"url", nullableText(in.Issue.URL),
		"labels", newArray(labels...),
		"blocked_by", newArray(blockers...),
		"created_at", nullableText(in.Issue.CreatedAt),
		"updated_at", nullableText(in.Issue.UpdatedAt),
	)
	return jsjson.Obj("issue", issue, "attempt", nullableNumber(in.Attempt))
}

// TemplateRequest is what the `issue` variable reads of a request: its revision's text and source, its times
// and its original ticket.
type TemplateRequest struct {
	ID        string
	Title     string
	Body      string
	Source    cstore.WorkRequestSource
	CreatedAt float64
	UpdatedAt float64
	Ticket    *cstore.TicketSnapshot
}

// errInvalidTime is a request time outside the range of a date, which has no ISO text.
var errInvalidTime = errors.New("invalid time value")

func isoTime(value *float64) (*string, error) {
	if value == nil || math.IsNaN(*value) || math.IsInf(*value, 0) {
		return nil, nil
	}
	text, ok := toISOString(*value)
	if !ok {
		return nil, errInvalidTime
	}
	return &text, nil
}

// TemplateIssueOf is the `issue` variable of a request: its original ticket's key, state, priority, labels and
// creation time when it has one, the request itself otherwise. A direct request's id is the request's own, any
// other the provider's object id.
func TemplateIssueOf(request TemplateRequest) (TemplateIssue, error) {
	ticket := request.Ticket
	issue := TemplateIssue{
		ID:          request.Source.ObjectID,
		Identifier:  request.ID,
		Title:       request.Title,
		Description: request.Body,
		URL:         request.Source.URL,
		Labels:      []string{},
		BlockedBy:   []TemplateBlocker{},
	}
	if request.Source.Provider == cstore.Direct {
		issue.ID = request.ID
	}
	created := request.CreatedAt
	if ticket != nil {
		if ticket.Identifier != nil {
			issue.Identifier = *ticket.Identifier
		}
		issue.Priority = ticket.Priority
		issue.State = ticket.State
		issue.Labels = append(issue.Labels, ticket.Labels...)
		if ticket.CreatedAt != nil {
			created = *ticket.CreatedAt
		}
	}
	var err error
	if issue.CreatedAt, err = isoTime(&created); err != nil {
		return TemplateIssue{}, err
	}
	updated := request.UpdatedAt
	if issue.UpdatedAt, err = isoTime(&updated); err != nil {
		return TemplateIssue{}, err
	}
	return issue, nil
}

// WorkInstructions are the work instructions one Codex round of run receives, whatever work runs it. An
// administrator's own instructions are plain text and go as they are, braces included. A factory definition's
// body (instructionsTemplate) is a strict template rendered over request, the request whose work this is, with
// the run's fixed request revision over it and its original ticket; work of no request reads the run itself.
// attempt is earlierRounds, the rounds the request (or the work) had before this one, null on its first. A
// template failure is a *TemplateError, which ends the work before Codex starts or a round is used.
func WorkInstructions(run cstore.RunsClass, request *TemplateRequest, earlierRounds int) (string, error) {
	if run.Profile.InstructionsTemplate == nil || !*run.Profile.InstructionsTemplate {
		return run.Profile.HarnessInstructions, nil
	}
	snapshot, hasSnapshot := run.RequestSnapshot.Get()
	var source TemplateRequest
	if request != nil {
		source = *request
		if hasSnapshot {
			source.ID, source.Title, source.Body = snapshot.ID, snapshot.Title, snapshot.Body
			source.Source = cstore.WorkRequestSource{ObjectID: snapshot.Source.ObjectID,
				Provider: snapshot.Source.Provider, Revision: snapshot.Source.Revision, URL: snapshot.Source.URL}
		}
	} else {
		source = TemplateRequest{
			ID:        run.ID,
			Source:    cstore.WorkRequestSource{Provider: cstore.Direct, ObjectID: run.ID},
			CreatedAt: run.CreatedAt,
			UpdatedAt: run.UpdatedAt,
		}
		if hasSnapshot {
			source.Title, source.Body = snapshot.Title, snapshot.Body
		}
	}
	issue, err := TemplateIssueOf(source)
	if err != nil {
		return "", err
	}
	input := TemplateInput{Issue: issue}
	if earlierRounds > 0 {
		attempt := float64(earlierRounds)
		input.Attempt = &attempt
	}
	return RenderWorkTemplate(run.Profile.HarnessInstructions, input)
}
