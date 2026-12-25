package store

import (
	"encoding/json"
	"strings"
	"testing"

	cstore "github.com/haandol/milo/server/internal/contract/store"
	"github.com/haandol/milo/server/internal/domain"
	"github.com/haandol/milo/server/internal/store/storetest"
)

// A store that keeps the record contract, as an installation's does, and its table for what a later release wrote
// and what the store holds.
func contractStore(t *testing.T) (*Store, *database) {
	t.Helper()
	d := newDatabase(t)
	return d.store(func(o *Options) { o.Records = cstore.Records }), d
}

// storedBody is the document's body as the table holds it, and the body of each of its revisions in order.
func storedBody(t *testing.T, d *database, kind Kind, id string) (string, []string) {
	t.Helper()
	state := d.State()
	var body string
	for _, document := range state.Documents {
		if document.Kind == string(kind) && document.ID == id {
			body = document.Body
		}
	}
	if body == "" {
		t.Fatalf("no %s %s", kind, id)
	}
	var revisions []string
	for _, revision := range state.Revisions {
		if revision.Kind == string(kind) && revision.ID == id {
			revisions = append(revisions, revision.Body)
		}
	}
	return body, revisions
}

// A later release added a field to the user record; this release's store must still read it, without the field.
func TestARecordWithAFieldALaterReleaseAddedIsReadWithoutIt(t *testing.T) {
	t.Parallel()
	ctx := testContext(t)
	s, d := contractStore(t)
	must(put(ctx, s, "users", user("0"), 0))(t)
	// What the later release wrote: the next revision, with a field this release's contract does not have.
	later := `{"id":"owner","projectId":"installation","revision":2,"createdAt":1,"updatedAt":2,"name":"later",` +
		`"operator":true,"enabled":true,"nickname":"from the next release"}`
	d.Seed(storetest.State{Documents: []storetest.Document{{Kind: "users", ID: "owner", ProjectID: "installation", Revision: 2, Body: later}}})
	read := must(s.Require(ctx, "users", "owner"))(t)
	if strings.Contains(string(read), "nickname") || nameOf(t, read) != "later" || revisionOf(t, read) != 2 {
		t.Fatalf("read %s", read)
	}
	if err := cstore.Decode("users", read, &cstore.User{}); err != nil {
		t.Fatalf("the read user breaks the contract: %v", err)
	}
	listed := must(s.List(ctx, "users", nil))(t)
	if len(listed) != 1 || strings.Contains(string(listed[0]), "nickname") {
		t.Fatalf("listed %s", listed)
	}
	revisions := must(s.Revisions(ctx, "users", "owner", "installation", 0, 10))(t)
	if len(revisions) != 2 || strings.Contains(string(revisions[1]), "nickname") {
		t.Fatalf("revisions %s", revisions)
	}

	// Rewriting it writes only this release's fields; the later release's revision keeps its field.
	rewritten := must(put(ctx, s, "users", with(t, read, map[string]any{"name": "rolled back"}), 2))(t)
	if strings.Contains(string(rewritten), "nickname") || revisionOf(t, rewritten) != 3 {
		t.Fatalf("rewritten %s", rewritten)
	}
	body, history := storedBody(t, d, "users", "owner")
	if strings.Contains(body, "nickname") || !strings.Contains(body, `"rolled back"`) {
		t.Fatalf("stored %s", body)
	}
	if len(history) != 3 || !strings.Contains(history[1], "nickname") || strings.Contains(history[2], "nickname") {
		t.Fatalf("revisions as stored %v", history)
	}
}

// A record that breaks the contract in another way than an unknown field is read as stored, for its reader to
// refuse.
func TestARecordMissingARequiredFieldKeepsItsFault(t *testing.T) {
	t.Parallel()
	ctx := testContext(t)
	s, d := contractStore(t)
	broken := `{"id":"owner","projectId":"installation","revision":1,"createdAt":1,"updatedAt":1,"name":"U","operator":true,"nickname":"x"}`
	d.Seed(storetest.State{Documents: []storetest.Document{{Kind: "users", ID: "owner", ProjectID: "installation", Revision: 1, Body: broken}}})
	read := must(s.Require(ctx, "users", "owner"))(t)
	if err := cstore.Decode("users", read, &cstore.User{}); err == nil {
		t.Fatalf("a user without enabled was accepted: %s", read)
	}
}

func TestAWriteTheContractRefusesChangesNothing(t *testing.T) {
	t.Parallel()
	ctx := testContext(t)
	s, d := contractStore(t)
	before := must(put(ctx, s, "users", user("0"), 0))(t)
	beforeBody, beforeHistory := storedBody(t, d, "users", "owner")
	for label, body := range map[string]json.RawMessage{
		"an unknown field":         with(t, before, map[string]any{"nickname": "x"}),
		"a missing required field": with(t, before, map[string]any{"enabled": nil}),
		"a wrong type":             with(t, before, map[string]any{"operator": "yes"}),
	} {
		_, err := put(ctx, s, "users", body, 1)
		if err == nil || domain.Safe(err).Code != domain.InternalError {
			t.Errorf("a write with %s answered %v", label, err)
		}
	}
	if _, err := put(ctx, s, "users", with(t, user("other"), map[string]any{"id": "other", "token": "x"}), 0); err == nil {
		t.Error("a new record with an unknown field was written")
	}
	afterBody, afterHistory := storedBody(t, d, "users", "owner")
	if afterBody != beforeBody || len(afterHistory) != len(beforeHistory) {
		t.Fatalf("a refused write changed the record: %s %v", afterBody, afterHistory)
	}
	if other := must(s.Get(ctx, "users", "other"))(t); other != nil {
		t.Fatalf("refused record stored: %s", other)
	}
}
