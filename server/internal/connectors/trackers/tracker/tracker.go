// Package tracker holds what the tracker adapters share: reading provider times, documents and labels into a
// normalized event, re-reads in bounded batches and the one Milo comment per ticket.
package tracker

import (
	"context"
	"math"

	"github.com/haandol/milo/server/internal/connectors/events"
	"github.com/haandol/milo/server/internal/connectors/values"
	"github.com/haandol/milo/server/internal/contract/runtime"
	"github.com/haandol/milo/server/internal/domain"
	"github.com/haandol/milo/server/internal/domain/ticket"
	"github.com/haandol/milo/server/internal/js"
	"github.com/haandol/milo/server/internal/jsjson"
)

// Timestamp is a provider time as milliseconds since the epoch: a number as it is, or a parsed text; a value
// that is neither is ErrShape, and one that reads as no time is provider_unavailable.
func Timestamp(value any) (float64, error) {
	number, ok := value.(float64)
	if !ok {
		text, err := values.String(value)
		if err != nil {
			return 0, err
		}
		number = js.DateParse(text)
	}
	if math.IsNaN(number) || math.IsInf(number, 0) {
		return 0, domain.NewError(domain.ProviderUnavailable)
	}
	return number, nil
}

// PlainDocument is the text of a provider document: a string as it is, a list's items one per line, an
// object's `text`, or else the text of its `content`; anything else is empty.
func PlainDocument(value any) string {
	switch v := value.(type) {
	case string:
		return v
	case []any:
		out := ""
		for i, item := range v {
			if i > 0 {
				out += "\n"
			}
			out += PlainDocument(item)
		}
		return out
	case *jsjson.Object:
		if v == nil {
			return ""
		}
		if text, ok := v.String("text"); ok {
			return text
		}
		return PlainDocument(values.Member(v, "content"))
	}
	return ""
}

// CreatedTime is a creation time when the provider gives a readable one; ordering treats a missing one as the
// newest.
func CreatedTime(value any) *float64 {
	text, ok := value.(string)
	if !ok {
		return nil
	}
	number := js.DateParse(text)
	if math.IsNaN(number) || math.IsInf(number, 0) || number < 0 {
		return nil
	}
	return &number
}

// LabelsOf are the label names of a provider list (strings, or objects with a string `name`), each cut to 200
// UTF-16 code units, normalized and bounded to 100 like every other ticket field the intake accepts.
func LabelsOf(value any) []string {
	list, ok := value.([]any)
	if !ok {
		return []string{}
	}
	names := []string{}
	for _, item := range list {
		switch v := item.(type) {
		case string:
			names = append(names, js.SliceUTF16(v, 0, 200))
		case *jsjson.Object:
			if name, ok := v.String("name"); ok {
				names = append(names, js.SliceUTF16(name, 0, 200))
			}
		}
	}
	labels := ticket.NormalizeLabels(names)
	if len(labels) > 100 {
		labels = labels[:100]
	}
	return labels
}

// NameOrNull is a provider name cut to 200 UTF-16 code units, or nil when it is not a string with something
// besides white space.
func NameOrNull(value any) *string {
	text, ok := value.(string)
	if !ok || jsjson.Length(jsjson.Trim(text)) == 0 {
		return nil
	}
	name := js.SliceUTF16(text, 0, 200)
	return &name
}

// Event is an event as an adapter reads it, before it is normalized.
type Event struct {
	ObjectID   string
	OccurredAt float64
	Kind       runtime.EventKind
	Title      string
	Body       string
	URL        *string
	// Revision defaults to the change time as an ISO time.
	Revision *string
	Ticket   *events.Ticket
}

// Normalized is the event with its link checked as a provider URL and its revision set; an event without an
// object id, a title or a finite change time is provider_unavailable.
func Normalized(input Event) (events.IncomingEvent, error) {
	if input.ObjectID == "" || input.Title == "" || math.IsNaN(input.OccurredAt) || math.IsInf(input.OccurredAt, 0) {
		return events.IncomingEvent{}, domain.NewError(domain.ProviderUnavailable)
	}
	var url *string
	if input.URL != nil {
		checked, err := values.ProviderURL(*input.URL)
		if err != nil {
			return events.IncomingEvent{}, err
		}
		url = &checked
	}
	revision := ""
	if input.Revision != nil {
		revision = *input.Revision
	} else {
		if math.Abs(input.OccurredAt) > 8.64e15 {
			return events.IncomingEvent{}, events.ErrTime
		}
		revision = js.ISOString(input.OccurredAt)
	}
	return events.IncomingEvent{
		IncomingEvent: runtime.IncomingEvent{
			ObjectID: input.ObjectID, Revision: revision, OccurredAt: input.OccurredAt, Kind: input.Kind,
			Title: input.Title, Body: input.Body, URL: url,
		},
		Ticket: input.Ticket,
	}, nil
}

// FetchBatch is how many object ids go to one provider read at most.
const FetchBatch = 50

// InBatches reads ids in bounded batches and answers only the tickets that were asked for.
func InBatches(ids []string, read func(batch []string) ([]events.IncomingEvent, error)) ([]events.IncomingEvent, error) {
	all := []events.IncomingEvent{}
	for index := 0; index < len(ids); index += FetchBatch {
		batch, err := read(ids[index:min(len(ids), index+FetchBatch)])
		if err != nil {
			return nil, err
		}
		all = append(all, batch...)
	}
	wanted := map[string]bool{}
	for _, id := range ids {
		wanted[id] = true
	}
	out := []events.IncomingEvent{}
	for _, event := range all {
		if wanted[event.ObjectID] {
			out = append(out, event)
		}
	}
	return out, nil
}

// MarkedComment is the provider requests behind one Milo comment, each in the provider's own terms.
type MarkedComment struct {
	// Accepts reports whether a remembered comment id has the provider's form; one that does not is looked
	// up again. Nil accepts every id.
	Accepts func(commentID string) bool
	// Find is the id of the credential's own comment carrying the marker, or "" when there is none.
	Find func(ctx context.Context) (string, error)
	// Update replaces the comment's body; false when the comment is gone.
	Update func(ctx context.Context, commentID string) (bool, error)
	// Create posts a new comment and answers its id.
	Create func(ctx context.Context) (string, error)
}

// UpsertMarkedComment keeps one Milo comment on a ticket: the remembered id, or the credential's own marked
// comment when the id is lost, is updated in place, and a comment that is gone is posted again.
func UpsertMarkedComment(ctx context.Context, remembered *string, requests MarkedComment) (string, error) {
	commentID := ""
	if remembered != nil {
		commentID = *remembered
	}
	if commentID != "" && requests.Accepts != nil && !requests.Accepts(commentID) {
		commentID = ""
	}
	var err error
	if commentID == "" {
		if commentID, err = requests.Find(ctx); err != nil {
			return "", err
		}
	}
	if commentID != "" {
		updated, err := requests.Update(ctx, commentID)
		if err != nil {
			return "", err
		}
		if !updated {
			commentID = ""
		}
	}
	if commentID == "" {
		return requests.Create(ctx)
	}
	return commentID, nil
}
