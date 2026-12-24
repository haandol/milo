package store

import (
	"encoding/json"
	"strings"
	"testing"

	cstore "github.com/haandol/milo/server/internal/contract/store"
	"github.com/haandol/milo/server/internal/domain"
	"github.com/jackc/pgx/v5/pgxpool"
)

// A store that keeps the record contract, as an installation's does, and a pool on the same schema for what a
// later release wrote and what the store holds.
func contractStore(t *testing.T) (*Store, *pgxpool.Pool) {
	t.Helper()
	d := newDatabase(t, false)
	pool := d.pool(1)
	t.Cleanup(pool.Close)
	return d.store(func(o *Options) { o.Records = cstore.Records }), pool
}

// storedBody is the document's body as the database holds it, and the body of each of its revisions in order.
func storedBody(t *testing.T, pool *pgxpool.Pool, kind Kind, id string) (string, []string) {
	t.Helper()
	ctx := testContext(t)
	var body string
	if err := pool.QueryRow(ctx, "SELECT body FROM documents WHERE kind=$1 AND id=$2", string(kind), id).Scan(&body); err != nil {
		t.Fatal(err)
	}
	rows, err := pool.Query(ctx, "SELECT body FROM revisions WHERE kind=$1 AND id=$2 ORDER BY revision", string(kind), id)
	if err != nil {
		t.Fatal(err)
	}
	defer rows.Close()
	var revisions []string
	for rows.Next() {
		var revision string
		if err := rows.Scan(&revision); err != nil {
			t.Fatal(err)
		}
		revisions = append(revisions, revision)
	}
	return body, revisions
}

// A later release added a field to the user record; this release's store must still read it, without the field.
func TestARecordWithAFieldALaterReleaseAddedIsReadWithoutIt(t *testing.T) {
	t.Parallel()
	ctx := testContext(t)
	s, pool := contractStore(t)
	must(put(ctx, s, "users", user("0"), 0))(t)
	// What the later release wrote: the next revision, with a field this release's contract does not have.
	later := `{"id":"owner","projectId":"installation","revision":2,"createdAt":1,"updatedAt":2,"name":"later",` +
		`"operator":true,"enabled":true,"nickname":"from the next release"}`
	for _, statement := range []string{
		"UPDATE documents SET body=$1, revision=2 WHERE kind='users' AND id='owner'",
		"INSERT INTO revisions(kind,id,revision,project_id,body) VALUES('users','owner',2,'installation',$1)",
	} {
		if _, err := pool.Exec(ctx, statement, later); err != nil {
			t.Fatal(err)
		}
	}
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
	body, history := storedBody(t, pool, "users", "owner")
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
	s, pool := contractStore(t)
	broken := `{"id":"owner","projectId":"installation","revision":1,"createdAt":1,"updatedAt":1,"name":"U","operator":true,"nickname":"x"}`
	if _, err := pool.Exec(ctx, "INSERT INTO documents(kind,id,project_id,revision,body) VALUES('users','owner','installation',1,$1)", broken); err != nil {
		t.Fatal(err)
	}
	read := must(s.Require(ctx, "users", "owner"))(t)
	if err := cstore.Decode("users", read, &cstore.User{}); err == nil {
		t.Fatalf("a user without enabled was accepted: %s", read)
	}
}

func TestAWriteTheContractRefusesChangesNothing(t *testing.T) {
	t.Parallel()
	ctx := testContext(t)
	s, pool := contractStore(t)
	before := must(put(ctx, s, "users", user("0"), 0))(t)
	beforeBody, beforeHistory := storedBody(t, pool, "users", "owner")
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
	afterBody, afterHistory := storedBody(t, pool, "users", "owner")
	if afterBody != beforeBody || len(afterHistory) != len(beforeHistory) {
		t.Fatalf("a refused write changed the record: %s %v", afterBody, afterHistory)
	}
	if other := must(s.Get(ctx, "users", "other"))(t); other != nil {
		t.Fatalf("refused record stored: %s", other)
	}
}
