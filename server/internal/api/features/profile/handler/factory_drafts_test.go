package profilehandler

import (
	"errors"
	"strings"
	"testing"

	cstore "github.com/haandol/milo/server/internal/contract/store"
	"github.com/haandol/milo/server/internal/domain"
	"github.com/haandol/milo/server/internal/jsjson"
)

// The draft of tests/factory-definition-drafts.test.ts.
func draftText(t *testing.T) string {
	return text(at(recorded(t), "drafts", "saved"), "text")
}

func draftsWorld(t *testing.T) (*world, *FactoryDrafts) {
	t.Helper()
	w := newWorld(t, at(recorded(t), "drafts").(*jsjson.Object))
	return w, NewFactoryDrafts(w.ctx)
}

// refusalInput is a recorded draft write, its long text rebuilt from the unit it repeats.
func refusalInput(item *jsjson.Object) *jsjson.Object {
	input := at(item, "input").(*jsjson.Object).Clone()
	if repeat, ok := input.Object("repeat"); ok {
		unit, _ := repeat.String("unit")
		count, _ := repeat.Number("count")
		input.Delete("repeat")
		input.Set("text", strings.Repeat(unit, int(count)))
	}
	return input
}

// tests/factory-definition-drafts.test.ts: "stores an administrator's draft without changing the project, its
// profile or any run" — the record and its audit entry as the TypeScript server wrote them.
func TestStoresADraftWithoutChangingAnythingElse(t *testing.T) {
	w, drafts := draftsWorld(t)
	before := asJSON(at(recorded(t), "drafts", "state", "projects"))
	profiles := len(w.list(t, "profiles"))
	saved, err := drafts.Put(t.Context(), w.actor, w.project, jsjson.Obj("revision", 0.0, "text", draftText(t)))
	if err != nil {
		t.Fatal(err)
	}
	if want := asJSON(at(recorded(t), "drafts", "saved")); string(saved) != want {
		t.Fatalf("saved:\n got  %s\n want %s", saved, want)
	}
	got, err := drafts.Get(t.Context(), w.actor, w.project)
	if err != nil || string(got) != string(saved) {
		t.Fatalf("get: %s %v", got, err)
	}
	if projects := "[" + string(w.raw(t, "projects", w.project)) + "]"; projects != before || len(w.list(t, "profiles")) != profiles ||
		len(w.list(t, "runs")) != 0 {
		t.Fatalf("project or profiles changed: %s", projects)
	}
	history, err := w.store.History(t.Context(), w.project, 0, 10)
	if err != nil {
		t.Fatal(err)
	}
	last := history[len(history)-1]
	if last.Action != "factory_draft.saved" || last.ActorID != "admin" || last.TargetID != FactoryDraftID(w.project) {
		t.Fatalf("audit: %+v", last)
	}
	// The same text again stores nothing new.
	again, err := drafts.Put(t.Context(), w.actor, w.project, jsjson.Obj("revision", 1.0, "text", draftText(t)))
	if err != nil || string(again) != string(saved) || asJSON(at(recorded(t), "drafts", "again")) != string(saved) {
		t.Fatalf("again: %s %v", again, err)
	}
	if after, _ := w.store.History(t.Context(), w.project, 0, 10); len(after) != len(history) {
		t.Fatal("the same text again was recorded")
	}
}

func TestAnswersNoDraftForAProjectWithout(t *testing.T) {
	w, drafts := draftsWorld(t)
	if got, err := drafts.Get(t.Context(), w.actor, w.project); err != nil || got != nil {
		t.Fatalf("got %s %v", got, err)
	}
}

// tests/factory-definition-drafts.test.ts: "refuses an invalid, secret-bearing or stale draft and keeps the
// stored one unchanged", with the reasons the TypeScript server gives (the HTTP layer answers them with 400 or
// 409 and keeps the secrets out of the body), then the revision a writer made over the stored one.
func TestRefusesAnInvalidSecretBearingOrStaleDraftAndKeepsTheStoredOne(t *testing.T) {
	w, drafts := draftsWorld(t)
	saved, err := drafts.Put(t.Context(), w.actor, w.project, jsjson.Obj("revision", 0.0, "text", draftText(t)))
	if err != nil {
		t.Fatal(err)
	}
	for i, item := range at(recorded(t), "drafts", "refusals").([]any) {
		object := item.(*jsjson.Object)
		_, err := drafts.Put(t.Context(), w.actor, w.project, refusalInput(object))
		want := text(object, "failure", "code")
		if want == "zod" {
			// The schema's own refusal: the HTTP layer answers it as invalid input.
			want = string(domain.InvalidInput)
		}
		if string(code(err)) != want {
			t.Errorf("refusal %d: %v, TypeScript %s", i, err, want)
			continue
		}
		var rejected *DraftRejected
		if errors.As(err, &rejected) && rejected.Error() != text(object, "failure", "message") {
			t.Errorf("refusal %d:\n got  %s\n want %s", i, rejected.Error(), text(object, "failure", "message"))
		}
		if strings.Contains(err.Error(), "ghp_abcdefghijklmnop") || strings.Contains(err.Error(), "fixture-source-secret") {
			t.Errorf("refusal %d names the secret: %s", i, err)
		}
		if got := w.raw(t, "factoryDrafts", FactoryDraftID(w.project)); string(got) != string(saved) {
			t.Fatalf("refusal %d changed the draft: %s", i, got)
		}
	}
	revised, err := drafts.Put(t.Context(), w.actor, w.project,
		jsjson.Obj("revision", 1.0, "text", strings.Replace(draftText(t), "npm ci", "npm install", 1)))
	if want := asJSON(at(recorded(t), "drafts", "revised")); err != nil || string(revised) != want {
		t.Fatalf("revised:\n got  %s %v\n want %s", revised, err, want)
	}
	kept, err := FactoryDraftAt(t.Context(), w.store, w.project, 1)
	if err != nil || kept == nil || kept.Text != draftText(t) {
		t.Fatalf("revision 1: %+v %v", kept, err)
	}
	if gone, err := FactoryDraftAt(t.Context(), w.store, w.project, 3); err != nil || gone != nil {
		t.Fatalf("revision 3: %+v %v", gone, err)
	}
}

// tests/factory-definition-drafts.test.ts: "lets no one but an administrator write or read the draft" (what
// members see of it in the project state moves with the project state route).
func TestLetsNoOneButAnAdministratorWriteOrReadTheDraft(t *testing.T) {
	w, drafts := draftsWorld(t)
	saved, err := drafts.Put(t.Context(), w.actor, w.project, jsjson.Obj("revision", 0.0, "text", draftText(t)))
	if err != nil {
		t.Fatal(err)
	}
	member := w.addMember(t, "member", cstore.Contributor)
	if _, err := drafts.Put(t.Context(), member, w.project,
		jsjson.Obj("revision", 1.0, "text", strings.Replace(draftText(t), "npm ci", "npm install", 1))); code(err) != domain.Forbidden {
		t.Fatalf("member write: %v", err)
	}
	if _, err := drafts.Get(t.Context(), member, w.project); code(err) != domain.Forbidden {
		t.Fatalf("member read: %v", err)
	}
	if got := w.raw(t, "factoryDrafts", FactoryDraftID(w.project)); string(got) != string(saved) {
		t.Fatalf("draft changed: %s", got)
	}
}

// Two writers over the same revision store one draft; the other is a conflict.
func TestConcurrentWritersOverOneRevisionStoreOne(t *testing.T) {
	w, drafts := draftsWorld(t)
	results := make(chan error, 2)
	for _, replacement := range []string{"npm install", "npm ci --offline"} {
		go func() {
			_, err := drafts.Put(t.Context(), w.actor, w.project,
				jsjson.Obj("revision", 0.0, "text", strings.Replace(draftText(t), "npm ci", replacement, 1)))
			results <- err
		}()
	}
	var conflicts, stored int
	for range 2 {
		switch err := <-results; code(err) {
		case "":
			stored++
		case domain.Conflict:
			conflicts++
		default:
			t.Fatal(err)
		}
	}
	draft, err := FactoryDraftAt(t.Context(), w.store, w.project, 1)
	if stored != 1 || conflicts != 1 || err != nil || draft == nil {
		t.Fatalf("stored %d, conflicts %d, %v", stored, conflicts, err)
	}
	if again, _ := FactoryDraftAt(t.Context(), w.store, w.project, 2); again != nil {
		t.Fatal("a second revision was stored")
	}
}
