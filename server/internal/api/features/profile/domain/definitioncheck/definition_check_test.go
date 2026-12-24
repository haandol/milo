package definitioncheck

import (
	"bytes"
	"encoding/json"
	"os"
	"reflect"
	"slices"
	"strings"
	"testing"

	profiledomain "github.com/haandol/milo/server/internal/api/features/profile/domain"
	cstore "github.com/haandol/milo/server/internal/contract/store"
	"github.com/haandol/milo/server/internal/domain"
	"github.com/haandol/milo/server/internal/domain/factory"
	"github.com/haandol/milo/server/internal/jsjson"
)

// fixture is what the TypeScript check judged (the recorded TypeScript behavior,
// testdata/typescript-definition-check.json).
type fixture struct {
	Cases []struct {
		Label   string  `json:"label"`
		Path    string  `json:"path"`
		Text    string  `json:"text"`
		Check   Check   `json:"check"`
		Content *string `json:"content"`
	} `json:"cases"`
	Files []struct {
		Label string `json:"label"`
		Path  string `json:"path"`
		Bytes []int  `json:"bytes"`
		Check Check  `json:"check"`
	} `json:"files"`
	Sizes []struct {
		Size  int   `json:"size"`
		Check Check `json:"check"`
	} `json:"sizes"`
}

func load(t *testing.T) fixture {
	t.Helper()
	raw, err := os.ReadFile("testdata/typescript-definition-check.json")
	if err != nil {
		t.Fatal(err)
	}
	var f fixture
	if err := json.Unmarshal(raw, &f); err != nil {
		t.Fatal(err)
	}
	return f
}

// pollFloor is the polling interval's lower bound since the contract change that raised it from 10 to 60 seconds
// (docs/adr/projects/profile/0001-profile.md). The TypeScript check was recorded under the earlier bound, so an
// interval it moved up to that bound now moves up to this one; no recorded case writes an interval between the
// two bounds, which would now be moved as well.
const pollFloor = 60_000

func same(t *testing.T, label string, got, want Check) {
	t.Helper()
	adjusted := make([]cstore.FactoryAdjustment, len(want.Adjusted))
	for i, entry := range want.Adjusted {
		if entry.Key == "polling.interval_ms" {
			entry.Value = max(entry.Value, pollFloor)
		}
		adjusted[i] = entry
	}
	want.Adjusted = adjusted
	if !reflect.DeepEqual(got, want) {
		gotJSON, _ := json.Marshal(got)
		wantJSON, _ := json.Marshal(want)
		t.Errorf("%s:\n got  %s\n want %s", label, gotJSON, wantJSON)
	}
}

// tests/definition-check.test.ts: "finds the problems the observation records for both definition files, and
// passes what it accepts" — the file-only judgement (the observation's side moves with the factory definition
// services), with cases of the order the secret check reads the candidate in.
func TestJudgesEachDefinitionAsTypeScript(t *testing.T) {
	for _, c := range load(t).Cases {
		same(t, c.Path+": "+c.Label, CheckDefinition(c.Path, []byte(c.Text)), c.Check)
	}
}

// The secret check reads the candidate's JSON exactly as the TypeScript server writes it: a key order that
// differs could put a key header's end before its beginning.
func TestReadsTheCandidateInTheTypeScriptKeyOrder(t *testing.T) {
	for _, c := range load(t).Cases {
		if c.Content == nil {
			continue
		}
		goal := Paths[c.Path]
		parsed, problems := profiledomain.ParseFactoryDefinition(c.Text, goal)
		if problems != nil {
			t.Fatalf("%s: %v", c.Label, problems)
		}
		if got := string(jsjson.MustStringify(AdoptedContent(goal, parsed.Definition, parsed.Body))); got != *c.Content {
			t.Errorf("%s %s:\n got  %s\n want %s", c.Path, c.Label, got, *c.Content)
		}
	}
}

// tests/definition-check.test.ts: "reads a file that is no UTF-8 text, or none at all, as the source snapshot
// does".
func TestReadsAFileThatIsNoUTF8TextOrNoneAsTheSnapshotDoes(t *testing.T) {
	for _, c := range load(t).Files {
		var content []byte
		if c.Bytes != nil {
			content = make([]byte, len(c.Bytes))
			for i, b := range c.Bytes {
				content[i] = byte(b)
			}
		}
		same(t, c.Label, CheckDefinition(c.Path, content), c.Check)
	}
	absent := CheckDefinition(factory.FactoryLoopPath, nil)
	if absent.Status != Absent || absent.Problems == nil || absent.Ignored == nil || absent.Adjusted == nil {
		t.Fatalf("absent: %+v", absent)
	}
	if got := CheckDefinition(domain.FactoryPath, []byte{0x2d, 0x00, 0x2d}); got.Status != Invalid ||
		!reflect.DeepEqual(got.Problems, []string{profiledomain.UnreadableDefinition}) {
		t.Fatalf("NUL: %+v", got)
	}
}

// A snapshot keeps no content of a file over 2 MiB.
func TestKeepsNoTextOverTheSnapshotSize(t *testing.T) {
	for _, c := range load(t).Sizes {
		same(t, "size", CheckDefinition(domain.FactoryPath, bytes.Repeat([]byte("x"), c.Size)), c.Check)
	}
}

func TestNamesBothDefinitionFiles(t *testing.T) {
	if Paths[domain.FactoryPath] != cstore.Product || Paths[factory.FactoryLoopPath] != cstore.Factory || len(Paths) != 2 {
		t.Fatalf("paths: %v", Paths)
	}
}

// uiTestDefinition is a product definition whose UI test account has the password given.
func uiTestDefinition(password string) []byte {
	return []byte("---\npreview:\n  command: [node, app.mjs]\n  port: 4100\n  routes: [/login]\nuiTest:\n" +
		"  seed: [node, seed.mjs]\n  accounts:\n    member:\n      username: member@example.test\n      password: " + password + "\n" +
		"  login:\n    route: /login\n    username: { by: name, name: Email }\n    password: { by: name, name: Password }\n" +
		"    submit: { by: role, role: button, name: Sign in }\n---\nWork on {{ issue.title }}.\n")
}

// A UI test's accounts are local fixture values, judged like every other value the candidate holds: a valid one
// passes and is no ignored key, and one shaped like a credential is refused before it leaves the machine.
func TestJudgesTheUITestAccountsForSecretShapes(t *testing.T) {
	t.Parallel()
	valid := CheckDefinition(domain.FactoryPath, uiTestDefinition("local-only-pass"))
	if valid.Status != Valid || len(valid.Problems) != 0 || len(valid.Ignored) != 0 {
		t.Fatalf("valid: %+v", valid)
	}
	for _, password := range []string{"sk-ant-local", "SK-LOCAL", "ghp_local", "'-----BEGIN RSA PRIVATE KEY-----'"} {
		got := CheckDefinition(domain.FactoryPath, uiTestDefinition(password))
		if got.Status != Invalid || !reflect.DeepEqual(got.Problems, []string{SecretProblem}) {
			t.Errorf("%s: %+v", password, got)
		}
	}
	// The factory loop ignores the key, so its values are not the loop candidate's.
	loop := CheckDefinition(factory.FactoryLoopPath, []byte(strings.Replace(string(uiTestDefinition("sk-ant-local")),
		"Work on {{ issue.title }}.", "Improve the factory.", 1)))
	if loop.Status != Valid || !slices.Contains(loop.Ignored, "uiTest") {
		t.Errorf("loop: %+v", loop)
	}
}
