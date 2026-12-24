package platform

import (
	"context"

	"github.com/haandol/milo/server/internal/domain"
	"github.com/haandol/milo/server/internal/jsjson"
)

// Text a person sends for a general record (the project state every member reads, the model's input, what Milo
// writes to the provider) never carries one of the project's secrets: its sealed credentials and the
// installation's registered values, as the store's redactor knows them. Two treatments keep it out, chosen per
// field: text whose meaning a redaction would silently change is refused, and free prose is stored redacted.

// Redactors answers a project's redaction of its secrets; the canonical store (store.Store) is one.
type Redactors interface {
	Redactor(ctx context.Context, projectID string) (func(string) string, error)
}

// texts are every string in a JSON value, object keys included.
func texts(value any, found []string) []string {
	switch v := value.(type) {
	case string:
		found = append(found, v)
	case []string:
		found = append(found, v...)
	case []any:
		for _, item := range v {
			found = texts(item, found)
		}
	case *jsjson.Object:
		if v == nil {
			return found
		}
		for _, key := range v.Keys() {
			found = append(found, key)
			item, _ := v.Get(key)
			found = texts(item, found)
		}
	}
	return found
}

// AssertNoProjectSecret refuses with invalid_input a value a person sent (a jsjson value) when any string in it,
// object keys included, holds one of the project's secrets. It is for text a redaction would silently change the
// meaning of — names, globs, filters, category definitions, identifiers — so nothing is stored instead. Call it
// inside the write's transaction after sealing any credential the same request brings: that credential then
// counts, and the refusal rolls it back with the rest of the write.
func AssertNoProjectSecret(ctx context.Context, store Redactors, projectID string, value any) error {
	redact, err := store.Redactor(ctx, projectID)
	if err != nil {
		return err
	}
	for _, text := range texts(value, nil) {
		if redact(text) != text {
			return domain.NewError(domain.InvalidInput)
		}
	}
	return nil
}

// RedactProse answers a structured value a person sent (a jsjson value) with the project's secrets redacted from
// its free prose, as a decision's body is: the string values of the properties prose names (directly or as arrays
// of strings) are stored redacted. A secret anywhere else — an identifier, a path or glob, a digest, a name, an
// object key — would change what the value means once redacted, so the whole value is refused with invalid_input
// instead.
func RedactProse(ctx context.Context, store Redactors, projectID string, value any, prose map[string]bool) (any, error) {
	redact, err := store.Redactor(ctx, projectID)
	if err != nil {
		return nil, err
	}
	refused := false
	text := func(item string, key *string) string {
		redacted := redact(item)
		if redacted != item && (key == nil || !prose[*key]) {
			refused = true
		}
		return redacted
	}
	var walk func(item any, key *string) any
	walk = func(item any, key *string) any {
		switch v := item.(type) {
		case string:
			return text(v, key)
		case []string:
			out := make([]string, len(v))
			for i, entry := range v {
				out[i] = text(entry, key)
			}
			return out
		case []any:
			out := make([]any, len(v))
			for i, entry := range v {
				out[i] = walk(entry, key)
			}
			return out
		case *jsjson.Object:
			if v == nil {
				return v
			}
			out := jsjson.NewObject()
			for _, name := range v.Keys() {
				if redact(name) != name {
					refused = true
				}
				entry, _ := v.Get(name)
				out.Set(name, walk(entry, &name))
			}
			return out
		}
		return item
	}
	redacted := walk(value, nil)
	if refused {
		return nil, domain.NewError(domain.InvalidInput)
	}
	return redacted, nil
}
