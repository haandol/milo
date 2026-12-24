package profilehandler

import (
	"os"
	"reflect"
	"slices"
	"strings"
	"testing"

	"github.com/haandol/milo/server/internal/jsjson"
)

// candidateSchemaCases are what profileCandidateSchema.safeParse answered for each candidate (the recorded
// TypeScript behavior, testdata/typescript-candidate-schema.json).
func candidateSchemaCases(t *testing.T) []*jsjson.Object {
	t.Helper()
	raw, err := os.ReadFile("testdata/typescript-candidate-schema.json")
	if err != nil {
		t.Fatal(err)
	}
	value, err := jsjson.ParseBytes(raw)
	if err != nil {
		t.Fatal(err)
	}
	cases, _ := value.(*jsjson.Object).Get("cases")
	result := make([]*jsjson.Object, 0)
	for _, item := range cases.([]any) {
		result = append(result, item.(*jsjson.Object))
	}
	return result
}

// Every candidate is judged as the TypeScript schema judges it: the same output, key order included, when it
// passes, and the same issues, in order and wording, when it does not.
func TestParsesEveryCandidateAsTheTypeScriptSchema(t *testing.T) {
	cases := candidateSchemaCases(t)
	if len(cases) < 100 {
		t.Fatalf("only %d cases", len(cases))
	}
	for _, c := range cases {
		label, _ := c.String("label")
		input, _ := c.Get("input")
		output, issues := ParseCandidate(input)
		if want, ok := c.Get("output"); ok {
			if issues != nil {
				t.Errorf("%s: refused with %v", label, issues)
				continue
			}
			if got, want := string(jsjson.MustStringify(output)), string(jsjson.MustStringify(want)); got != want {
				t.Errorf("%s:\n got  %s\n want %s", label, got, want)
			}
			continue
		}
		recorded, _ := c.Get("issues")
		want := []CandidateIssue{}
		for _, item := range recorded.([]any) {
			issue := item.(*jsjson.Object)
			path, _ := issue.String("path")
			message, _ := issue.String("message")
			want = append(want, CandidateIssue{Path: path, Message: message})
		}
		if output != nil || !reflect.DeepEqual(issues, want) {
			t.Errorf("%s:\n got  %v\n want %v", label, issues, want)
		}
	}
}

// The output trims ticket state names and labels and keeps the schema's key order, whatever order the
// candidate's keys came in.
func TestCandidateOutputIsTheSchemasShape(t *testing.T) {
	for _, c := range candidateSchemaCases(t) {
		if label, _ := c.String("label"); label != "keys in another order" {
			continue
		}
		input, _ := c.Get("input")
		output, issues := ParseCandidate(input)
		if issues != nil {
			t.Fatal(issues)
		}
		keys := output.Keys()
		if keys[0] != "name" || keys[len(keys)-1] != "instructionsTemplate" {
			t.Fatalf("keys: %v", keys)
		}
		factory, _ := output.Object("factory")
		tracker, _ := factory.Object("tracker")
		states, _ := tracker.Object("states")
		if reviewed, _ := states.String("ticketReviewed"); reviewed != "Reviewed" {
			t.Fatalf("state: %q", reviewed)
		}
		return
	}
	t.Fatal("no case")
}

// factoryCandidate is the recorded factory candidate with the factory settings given.
func factoryCandidate(t *testing.T, settings string) *jsjson.Object {
	t.Helper()
	for _, c := range candidateSchemaCases(t) {
		if label, _ := c.String("label"); label == "the factory candidate shape" {
			input, _ := c.Get("input")
			factory, err := jsjson.ParseBytes([]byte(settings))
			if err != nil {
				t.Fatal(err)
			}
			candidate, err := jsjson.ParseBytes(jsjson.MustStringify(input))
			if err != nil {
				t.Fatal(err)
			}
			return candidate.(*jsjson.Object).Set("factory", factory)
		}
	}
	t.Fatal("no case")
	return nil
}

const (
	previewSettings = `"preview":{"command":["node","app.mjs"],"port":4100,"routes":["/login"]}`
	uiTestSettings  = `"uiTest":{"seed":["node","seed.mjs"],"seedSeconds":60,"accounts":{"member":{"username":"m@example.test","password":"local"}},` +
		`"login":{"route":"/login","username":{"by":"name","name":"Email"},"password":{"by":"testId","testId":"pw"},` +
		`"submit":{"by":"role","role":"button","name":"Sign in"},"success":{"kind":"path","route":"/orders"}}}`
)

// A UI test needs the preview that starts its app, wherever a candidate is made: an administrator's revision
// or a repository definition alike refuses one without it, at the UI test.
func TestACandidateUITestNeedsThePreview(t *testing.T) {
	t.Parallel()
	_, issues := ParseCandidate(factoryCandidate(t, "{"+uiTestSettings+"}"))
	if !reflect.DeepEqual(issues, []CandidateIssue{{Path: "factory.uiTest", Message: CandidateUITestWithoutPreview}}) {
		t.Fatalf("issues %v", issues)
	}
	output, issues := ParseCandidate(factoryCandidate(t, "{"+uiTestSettings+","+previewSettings+"}"))
	if issues != nil {
		t.Fatalf("refused with %v", issues)
	}
	// The output keeps the schema's order, the UI test after the preview, and every declared part.
	settings, _ := output.Object("factory")
	if keys := settings.Keys(); !reflect.DeepEqual(keys, []string{"preview", "uiTest"}) {
		t.Errorf("keys %v", keys)
	}
	test, _ := settings.Get("uiTest")
	want, _ := jsjson.ParseBytes([]byte(uiTestSettings[len(`"uiTest":`):]))
	if got, want := string(jsjson.MustStringify(test)), string(jsjson.MustStringify(want)); got != want {
		t.Errorf("UI test\n got  %s\n want %s", got, want)
	}
	// Without a UI test the preview alone stays valid.
	if _, issues := ParseCandidate(factoryCandidate(t, "{"+previewSettings+"}")); issues != nil {
		t.Errorf("preview alone: %v", issues)
	}
}

// The candidate holds the UI test to the definition's bounds.
func TestACandidateUITestIsHeldToItsBounds(t *testing.T) {
	t.Parallel()
	accounts := func(names ...string) string {
		parts := make([]string, len(names))
		for i, name := range names {
			parts[i] = `"` + name + `":{"username":"u","password":"p"}`
		}
		return `"uiTest":{"accounts":{` + strings.Join(parts, ",") + `}}`
	}
	for _, c := range []struct{ label, uiTest, path string }{
		{"six accounts", accounts("a", "b", "c", "d", "e", "f"), "factory.uiTest.accounts"},
		{"an account named constructor", accounts("constructor"), "factory.uiTest.accounts.constructor"},
		{"an account name with a capital", accounts("Member"), "factory.uiTest.accounts.Member"},
		{"a password with a control character", `"uiTest":{"accounts":{"m":{"username":"u","password":"a\u0007b"}}}`,
			"factory.uiTest.accounts.m.password"},
		{"a seed time over five minutes", `"uiTest":{"seedSeconds":301}`, "factory.uiTest.seedSeconds"},
		{"a login target by markup", `"uiTest":{"login":{"route":"/login","username":{"by":"css","css":"#e"},` +
			`"password":{"by":"name","name":"P"},"submit":{"by":"name","name":"Go"}}}`, "factory.uiTest.login.username.by"},
		{"a login route with a host", `"uiTest":{"login":{"route":"http://evil.test/","username":{"by":"name","name":"E"},` +
			`"password":{"by":"name","name":"P"},"submit":{"by":"name","name":"Go"}}}`, "factory.uiTest.login.route"},
		{"an unknown key", `"uiTest":{"retries":1}`, "factory.uiTest"},
	} {
		_, issues := ParseCandidate(factoryCandidate(t, "{"+previewSettings+","+c.uiTest+"}"))
		if !slices.ContainsFunc(issues, func(issue CandidateIssue) bool { return issue.Path == c.path }) {
			t.Errorf("%s: issues %v", c.label, issues)
		}
	}
	if _, issues := ParseCandidate(factoryCandidate(t, "{"+previewSettings+","+accounts("a", "b", "c", "d", "constructors")+"}")); issues != nil {
		t.Errorf("five accounts: %v", issues)
	}
}
