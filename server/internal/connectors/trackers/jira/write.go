package jira

import (
	"context"
	"strings"

	"github.com/haandol/milo/server/internal/connectors/events"
	"github.com/haandol/milo/server/internal/connectors/providerhttp"
	"github.com/haandol/milo/server/internal/connectors/trackers/tracker"
	"github.com/haandol/milo/server/internal/connectors/values"
	cstore "github.com/haandol/milo/server/internal/contract/store"
	"github.com/haandol/milo/server/internal/domain"
	"github.com/haandol/milo/server/internal/domain/ticket"
	"github.com/haandol/milo/server/internal/js"
	"github.com/haandol/milo/server/internal/jsjson"
)

// paragraph is a line of text as a paragraph of an Atlassian document; an empty line is an empty paragraph.
func paragraph(line string, marks []any) *jsjson.Object {
	content := []any{}
	if line != "" {
		text := jsjson.Obj("type", "text", "text", line)
		if marks != nil {
			text.Set("marks", marks)
		}
		content = append(content, text)
	}
	return jsjson.Obj("type", "paragraph", "content", content)
}

func lines(text string) []any {
	out := []any{}
	for _, line := range strings.Split(text, "\n") {
		out = append(out, paragraph(line, nil))
	}
	return out
}

func stateName(states cstore.ProfileFactoryTrackerStates, stage cstore.TicketStatusRecordStage) *string {
	switch stage {
	case cstore.TicketReviewed:
		return states.TicketReviewed
	case cstore.TicketStatusRecordStageStarted:
		return states.Started
	case cstore.TicketStatusRecordStageReview:
		return states.Review
	case cstore.TicketStatusRecordStageDone:
		return states.Done
	}
	return nil
}

func (t *Tracker) get(ctx context.Context, connection cstore.EventConnection, path string, h map[string]string) (*jsjson.Object, error) {
	answer, err := t.http.Request(ctx, connection.Origin, path, h, providerhttp.Options{})
	if err != nil {
		return nil, err
	}
	return values.Object(answer)
}

// TicketWrite keeps one Milo comment on the issue (an Atlassian document, one paragraph per line, found again
// among the credential's own comments by the marker) and, for a stage, takes the workflow transition into the
// status the factory definition names, or else one into the stage's status category (a review status for the
// review stage). Jira lists no transition into the status an issue already has, so without one the issue's
// status is read back before reporting that nothing moved.
func (t *Tracker) TicketWrite(ctx context.Context, connection cstore.EventConnection, credential events.Credential, input events.TicketWrite, sending events.TicketTransitionSending) (events.TicketWriteOutcome, error) {
	h := headers(credential)
	if !digits.MatchString(input.ObjectID) {
		return events.TicketWriteOutcome{}, domain.NewError(domain.InvalidInput)
	}
	base := "/rest/api/3/issue/" + input.ObjectID
	document := jsjson.Obj("type", "doc", "version", 1, "content", lines(input.Body))
	commentID, err := tracker.UpsertMarkedComment(ctx, input.CommentID, tracker.MarkedComment{
		Accepts: digits.MatchString,
		Find: func(ctx context.Context) (string, error) {
			me, err := t.get(ctx, connection, "/rest/api/3/myself", h)
			if err != nil {
				return "", err
			}
			listed, err := t.get(ctx, connection, base+"/comment?maxResults=100", h)
			if err != nil {
				return "", err
			}
			comments, err := values.Objects(values.Member(listed, "comments"))
			if err != nil {
				return "", err
			}
			for _, comment := range comments {
				author, err := values.Child(comment, "author")
				if err != nil {
					return "", err
				}
				if js.StrictEqual(values.Member(author, "accountId"), values.Member(me, "accountId")) &&
					strings.Contains(tracker.PlainDocument(values.Member(comment, "body")), input.Marker) {
					return values.ProviderIdentifier(values.Member(comment, "id"))
				}
			}
			return "", nil
		},
		Update: func(ctx context.Context, id string) (bool, error) {
			answer, err := t.http.Request(ctx, connection.Origin, base+"/comment/"+id, h, providerhttp.Options{
				Method: "PUT", Body: jsjson.Obj("body", document), Missing: true,
			})
			return answer != nil, err
		},
		Create: func(ctx context.Context) (string, error) {
			answer, err := t.http.Request(ctx, connection.Origin, base+"/comment", h, providerhttp.Options{
				Method: "POST", Body: jsjson.Obj("body", document),
			})
			if err != nil {
				return "", err
			}
			created, err := values.Object(answer)
			if err != nil {
				return "", err
			}
			return values.ProviderIdentifier(values.Member(created, "id"))
		},
	})
	if err != nil {
		return events.TicketWriteOutcome{}, err
	}
	unmoved := events.TicketWriteOutcome{CommentID: commentID}
	if input.Stage == nil || *input.Stage == "" {
		return unmoved, nil
	}
	stage := *input.Stage
	// A passed review moves the issue only to the status the factory definition names for it.
	if stage == cstore.TicketReviewed && (input.States.TicketReviewed == nil || *input.States.TicketReviewed == "") {
		return unmoved, nil
	}
	listed, err := t.get(ctx, connection, base+"/transitions", h)
	if err != nil {
		return events.TicketWriteOutcome{}, err
	}
	transitions, err := values.Objects(values.Member(listed, "transitions"))
	if err != nil {
		return events.TicketWriteOutcome{}, err
	}
	category := "indeterminate"
	if stage == cstore.TicketStatusRecordStageDone {
		category = "done"
	}
	named := ""
	if name := stateName(input.States, stage); name != nil {
		named = js.ToLowerCase(*name)
	}
	to := func(item *jsjson.Object) (name any, key any, err error) {
		target, err := values.Child(item, "to")
		if err != nil {
			return nil, nil, err
		}
		statusCategory, err := values.Child(target, "statusCategory")
		if err != nil {
			return nil, nil, err
		}
		return values.Member(target, "name"), values.Member(statusCategory, "key"), nil
	}
	var target *jsjson.Object
	if named != "" {
		for _, item := range transitions {
			name, _, err := to(item)
			if err != nil {
				return events.TicketWriteOutcome{}, err
			}
			if js.ToLowerCase(js.String(name)) == named {
				target = item
				break
			}
		}
	} else {
		for _, item := range transitions {
			name, key, err := to(item)
			if err != nil {
				return events.TicketWriteOutcome{}, err
			}
			if js.StrictEqual(key, category) && (stage != cstore.TicketStatusRecordStageReview || review.MatchString(js.String(name))) {
				target = item
				break
			}
		}
		if target == nil && stage != cstore.TicketStatusRecordStageReview {
			for _, item := range transitions {
				_, key, err := to(item)
				if err != nil {
					return events.TicketWriteOutcome{}, err
				}
				if js.StrictEqual(key, category) {
					target = item
					break
				}
			}
		}
	}
	if target == nil {
		read, err := t.get(ctx, connection, base+"?fields=status", h)
		if err != nil {
			return events.TicketWriteOutcome{}, err
		}
		issueFields, err := values.Child(read, "fields")
		if err != nil {
			return events.TicketWriteOutcome{}, err
		}
		status, err := values.Child(issueFields, "status")
		if err != nil {
			return events.TicketWriteOutcome{}, err
		}
		current, ok := status.String("name")
		already := false
		if ok {
			if named != "" {
				already = js.ToLowerCase(current) == named
			} else {
				statusCategory, err := values.Child(status, "statusCategory")
				if err != nil {
					return events.TicketWriteOutcome{}, err
				}
				already = js.StrictEqual(values.Member(statusCategory, "key"), category) && (stage != cstore.TicketStatusRecordStageReview || review.MatchString(current))
			}
		}
		if already {
			return events.TicketWriteOutcome{CommentID: commentID, Transitioned: true, State: cstore.Nullable[string]{Present: true, Value: current}}, nil
		}
		return unmoved, nil
	}
	destination, err := values.Child(target, "to")
	if err != nil {
		return events.TicketWriteOutcome{}, err
	}
	state, named2 := destination.String("name")
	id, err := values.String(values.Member(target, "id"))
	if err != nil {
		return events.TicketWriteOutcome{}, err
	}
	if _, err := t.http.Request(ctx, connection.Origin, base+"/transitions", h, providerhttp.Options{
		Method: "POST",
		Body:   jsjson.Obj("transition", jsjson.Obj("id", id)),
		BeforeSend: func(ctx context.Context) error {
			if named2 && sending != nil {
				return sending(ctx, state)
			}
			return nil
		},
	}); err != nil {
		return events.TicketWriteOutcome{}, err
	}
	outcome := events.TicketWriteOutcome{CommentID: commentID, Transitioned: true, State: cstore.Nullable[string]{Present: true, Null: true}}
	if named2 {
		outcome.State = cstore.Nullable[string]{Present: true, Value: state}
	}
	return outcome, nil
}

func plainNode(node any) string { return ticket.PlainLine(tracker.PlainDocument(node)) }

// reviewedDocument is the description's top-level nodes with Milo's review sections replaced by `section`, one
// paragraph per line, at the end. As in the plain text, a section runs from a node that reads as the start
// marker through the next node that reads as the end marker; every such block goes, and a start marker with no
// end after it opens none. The person's nodes are kept as they are. A section line wrapped in Markdown bold
// becomes bold text.
func reviewedDocument(nodes []*jsjson.Object, section string) []any {
	kept := []any{}
	for index := 0; index < len(nodes); index++ {
		close := -1
		if plainNode(nodes[index]) == ticket.SectionStart {
			for at := index + 1; at < len(nodes); at++ {
				if plainNode(nodes[at]) == ticket.SectionEnd {
					close = at
					break
				}
			}
		}
		if close < 0 {
			kept = append(kept, nodes[index])
		} else {
			index = close
		}
	}
	for _, line := range strings.Split(section, "\n") {
		if m := bold.FindStringSubmatch(line); m != nil {
			kept = append(kept, paragraph(m[1], []any{jsjson.Obj("type", "strong")}))
		} else {
			kept = append(kept, paragraph(line, nil))
		}
	}
	return kept
}

// TicketReview reads the issue, then, while it still holds the reviewed content, keeps Milo's ticket review
// section at the end of its description and puts the ticket review label on or takes it off, in one edit.
// Jira labels are free-form, so adding needs no label made beforehand. A description or label already as
// wanted is not written again.
func (t *Tracker) TicketReview(ctx context.Context, connection cstore.EventConnection, credential events.Credential, input events.TicketReviewWrite) (events.TicketReviewWriteResult, error) {
	h := headers(credential)
	if !digits.MatchString(input.ObjectID) {
		return events.TicketReviewWriteResult{}, domain.NewError(domain.InvalidInput)
	}
	base := "/rest/api/3/issue/" + input.ObjectID
	read, err := t.get(ctx, connection, base+"?fields=summary,description,labels", h)
	if err != nil {
		return events.TicketReviewWriteResult{}, err
	}
	issueFields, err := values.Child(read, "fields")
	if err != nil {
		return events.TicketReviewWriteResult{}, err
	}
	var description *jsjson.Object
	switch v := values.Member(issueFields, "description").(type) {
	case *jsjson.Object:
		description = v
	case []any:
		return events.TicketReviewWriteResult{}, values.ErrShape
	}
	summary, _ := issueFields.String("summary")
	var plain any
	if description != nil {
		plain = description
	}
	unchanged, err := input.Unchanged(ctx, summary, tracker.PlainDocument(plain))
	if err != nil {
		return events.TicketReviewWriteResult{}, err
	}
	if !unchanged {
		return events.TicketReviewWriteResult{Outcome: "skipped"}, nil
	}
	edit := jsjson.NewObject()
	if input.Section != nil {
		nodes := []*jsjson.Object{}
		if description != nil {
			if content, ok := values.Member(description, "content").([]any); ok {
				if nodes, err = values.Objects(content); err != nil {
					return events.TicketReviewWriteResult{}, err
				}
			}
		}
		content := reviewedDocument(nodes, *input.Section)
		before := make([]any, len(nodes))
		for i, node := range nodes {
			before[i] = node
		}
		if string(jsjson.MustStringify(content)) != string(jsjson.MustStringify(before)) {
			document := jsjson.Obj("type", "doc", "version", 1)
			if description != nil {
				for _, key := range description.Keys() {
					value, _ := description.Get(key)
					document.Set(key, value)
				}
			}
			document.Set("content", content)
			edit.Set("fields", jsjson.Obj("description", document))
		}
	}
	carried := []string{}
	if labels, ok := values.Member(issueFields, "labels").([]any); ok {
		for _, label := range labels {
			if name, ok := label.(string); ok && domain.NormalizeName(name) == ticket.ReviewLabel {
				carried = append(carried, name)
			}
		}
	}
	if input.Label != nil && *input.Label == "add" && len(carried) == 0 {
		edit.Set("update", jsjson.Obj("labels", []any{jsjson.Obj("add", ticket.ReviewLabel)}))
	}
	if input.Label != nil && *input.Label == "remove" && len(carried) > 0 {
		removals := []any{}
		for _, name := range carried {
			removals = append(removals, jsjson.Obj("remove", name))
		}
		edit.Set("update", jsjson.Obj("labels", removals))
	}
	if edit.Len() > 0 {
		if _, err := t.http.Request(ctx, connection.Origin, base, h, providerhttp.Options{Method: "PUT", Body: edit}); err != nil {
			return events.TicketReviewWriteResult{}, err
		}
	}
	return events.TicketReviewWriteResult{Outcome: "written"}, nil
}
