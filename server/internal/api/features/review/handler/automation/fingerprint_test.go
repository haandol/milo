package automation

import (
	"encoding/json"
	"math/rand/v2"
	"testing"

	"github.com/haandol/milo/server/internal/api/apitest"
	"github.com/haandol/milo/server/internal/api/features/delivery/records"
	"github.com/haandol/milo/server/internal/api/platform"
	cstore "github.com/haandol/milo/server/internal/contract/store"
	"github.com/haandol/milo/server/internal/jsjson"
)

// judgedPulls are the pull requests the TypeScript tier processing judged in a recorded classification, with the
// record set it ended with: each such pull request holds a judgment whose fingerprint the TypeScript service
// computed from that record set, its remote as the TypeScript server wrote it.
func judgedPulls(t *testing.T) []struct {
	state map[string][]string
	pull  *jsjson.Object
} {
	t.Helper()
	var found []struct {
		state map[string][]string
		pull  *jsjson.Object
	}
	seen := map[string]bool{}
	for _, value := range rpList(rpFixture(), "cases") {
		item := value.(*jsjson.Object)
		if rpText(item, "call") != "classify" || rpAt(item, "failure") != nil {
			continue
		}
		state := rpState(rpAt(item, "after"))
		for _, body := range state["pulls"] {
			pull, _ := jsjson.Parse(body)
			fingerprint := rpText(pull, "tierJudgment", "fingerprint")
			if fingerprint == "" || rpText(pull, "id") != rpText(rpAt(item, "args"), "id") || seen[fingerprint] {
				continue
			}
			seen[fingerprint] = true
			found = append(found, struct {
				state map[string][]string
				pull  *jsjson.Object
			}{state, pull.(*jsjson.Object)})
		}
	}
	return found
}

// goWritten is a stored remote as the Go server writes it: in the generated type's field order, each changed
// file's members shuffled as well, so the fingerprint cannot rest on any stored order.
func goWritten(t *testing.T, remote any, shuffle *rand.Rand) *jsjson.Object {
	t.Helper()
	var value cstore.RemotePull
	if err := json.Unmarshal(jsjson.MustStringify(remote), &value); err != nil {
		t.Fatal(err)
	}
	object := deliveryrecords.JSONValue(value).(*jsjson.Object)
	files, _ := object.Get("files")
	shuffled := []any{}
	for _, file := range files.([]any) {
		keys := file.(*jsjson.Object).Keys()
		shuffle.Shuffle(len(keys), func(i, j int) { keys[i], keys[j] = keys[j], keys[i] })
		next := jsjson.NewObject()
		for _, key := range keys {
			member, _ := file.(*jsjson.Object).Get(key)
			next.Set(key, member)
		}
		shuffled = append(shuffled, next)
	}
	return object.Set("files", shuffled)
}

// The tier fingerprint of a pull request is the TypeScript service's, whatever order its stored remote keeps
// its members and each changed file's in: for every pull request a recorded TypeScript classification judged,
// the Go fingerprint of the remote the TypeScript server wrote, and of the same remote as the Go server writes
// it (the generated type's field order, file members in any order), equals the fingerprint the TypeScript
// judgment holds.
func TestFingerprintIsTheTypeScriptOneWhoeverWroteThePull(t *testing.T) {
	pulls := judgedPulls(t)
	if len(pulls) < 20 {
		t.Fatalf("only %d judged pull requests recorded", len(pulls))
	}
	shuffle := rand.New(rand.NewPCG(1, 2))
	stale, compared := 0, 0
	for _, judged := range pulls {
		t.Run(rpText(judged.pull, "id")+"@"+rpText(judged.pull, "tierJudgment", "fingerprint")[:8], func(t *testing.T) {
			db := apitest.NewDatabase(t)
			rpSeed(t, db, judged.state)
			c, err := platform.NewContext(platform.Dependencies{Store: db.Store()})
			if err != nil {
				t.Fatal(err)
			}
			a := New(c, nil, nil, nil, nil)
			remote, _ := judged.pull.Get("remote")
			projectID := rpText(judged.pull, "projectId")
			want := rpText(judged.pull, "tierJudgment", "fingerprint")
			fromTypeScript, err := a.fingerprint(t.Context(), projectID, remote.(*jsjson.Object))
			if err != nil {
				t.Fatal(err)
			}
			if fromTypeScript != want {
				// The classification may end after a later change of an input (a rubric pause) voided the
				// judgment it recorded; such a judgment is not the current state's.
				stale++
				return
			}
			compared++
			fromGo, err := a.fingerprint(t.Context(), projectID, goWritten(t, remote, shuffle))
			if err != nil {
				t.Fatal(err)
			}
			if fromGo != want {
				t.Errorf("the Go-written remote's fingerprint %s, the TypeScript judgment's %s", fromGo, want)
			}
		})
	}
	t.Logf("%d judgments compared, %d voided by a later input change", compared, stale)
	if stale*4 > len(pulls) {
		t.Errorf("%d of %d recorded judgments differ from the Go fingerprint of the TypeScript-written remote", stale, len(pulls))
	}
}
