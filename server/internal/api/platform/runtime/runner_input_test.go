package runtimeplatform

import (
	"os"
	"reflect"
	"strings"
	"testing"

	"github.com/haandol/milo/server/internal/jsjson"
)

// runsRecorded is what the TypeScript run rules answered: the runs feature's recorded TypeScript behavior
// (testdata/typescript-runs.json of the runs domain), whose runner input projections these are.
func runsRecorded(t *testing.T, name string) any {
	t.Helper()
	raw, err := os.ReadFile("../../features/runs/domain/testdata/typescript-runs.json")
	if err != nil {
		t.Fatal(err)
	}
	value, err := jsjson.ParseBytes(raw)
	if err != nil {
		t.Fatal(err)
	}
	item, ok := value.(*jsjson.Object).Get(name)
	if !ok {
		t.Fatalf("no recorded %s", name)
	}
	return item
}

func inputField(item any, name string) any {
	value, _ := item.(*jsjson.Object).Get(name)
	return value
}

func parsedInput(t *testing.T, text any) any {
	t.Helper()
	value, err := jsjson.Parse(text.(string))
	if err != nil {
		t.Fatal(err)
	}
	return value
}

func inputText(value any) string { return string(jsjson.MustStringify(value)) }

// tests/runner-input-contract.test.ts: the projection drops at every depth what the contract does not define
// and changes no value (a sourceSha the contract refuses stays), keeps every declared language tool, and keeps
// a change run's phase, plan, feedback and probes but none of its plan records; values of another kind stay.
func TestContractWorkKeepsOnlyWhatTheContractDefines(t *testing.T) {
	works := runsRecorded(t, "works").(*jsjson.Object)
	for _, name := range works.Keys() {
		item, _ := works.Get(name)
		got := inputText(ContractWork(parsedInput(t, inputField(item, "input"))))
		if want := inputField(item, "output").(string); got != want {
			t.Errorf("%s: ContractWork = %s\nTypeScript %s", name, got, want)
		}
	}
	conforming, _ := works.Get("conforming")
	if inputField(conforming, "input") != inputField(conforming, "output") {
		t.Error("a conforming input is changed")
	}
	invalid, _ := works.Get("invalid")
	if !strings.Contains(inputField(invalid, "output").(string), `"sourceSha":"not-a-commit"`) {
		t.Error("a refused value is not kept")
	}
}

// tests/runner-input-contract.test.ts: a review or check task keeps its scope for the runner's own checks and
// nothing else is added; a field another kind of input defines is dropped.
func TestContractTasksKeepTheirScope(t *testing.T) {
	for _, item := range runsRecorded(t, "tasks").([]any) {
		input := parsedInput(t, inputField(item, "input")).(*jsjson.Object)
		var got *jsjson.Object
		if inputField(item, "kind") == "check" {
			got = ContractCheck(input)
		} else {
			got = ContractReview(input)
		}
		if want := inputField(item, "output").(string); inputText(got) != want {
			t.Errorf("%s: %s\nTypeScript %s", inputField(item, "kind"), inputText(got), want)
		}
	}
}

func TestContractRuntimeInputByKind(t *testing.T) {
	unknown := jsjson.Obj("kind", "probe", "extra", 1)
	if ContractRuntimeInput(unknown) != unknown {
		t.Error("an input of another kind is changed")
	}
	perform := jsjson.Obj("kind", "perform", "work", jsjson.Obj("remainingMs", 1.0, "control", true), "extra", 1)
	if got := inputText(ContractRuntimeInput(perform)); got != `{"kind":"perform","work":{"remainingMs":1}}` {
		t.Errorf("perform input = %s", got)
	}
	if ContractDiscardHook(nil) != nil {
		t.Error("no hook is changed")
	}
	hook := jsjson.Obj("script", "true", "timeoutMs", 1000.0, "control", true, "tools", jsjson.Obj("node", "26"))
	if got := inputText(ContractDiscardHook(hook)); got != `{"script":"true","timeoutMs":1000,"tools":{"node":"26"}}` {
		t.Errorf("discard hook = %s", got)
	}
}

// tests/runner-input-contract.test.ts: every kind the runtime contract is built from is handled, and a kind
// the projection does not know fails instead of passing keys through.
func TestContractShapeHandlesEveryContractKind(t *testing.T) {
	seen := map[reflect.Type]bool{}
	var visit func(t reflect.Type)
	visit = func(t reflect.Type) {
		if seen[t] {
			return
		}
		seen[t] = true
		switch t.Kind() {
		case reflect.Pointer, reflect.Slice:
			visit(t.Elem())
		case reflect.Struct:
			for i := range t.NumField() {
				visit(t.Field(i).Type)
			}
		case reflect.String, reflect.Bool, reflect.Int, reflect.Int64, reflect.Float64:
		default:
			panic(t.String())
		}
	}
	for _, root := range []reflect.Type{workInputType, runtimeInput, discardHookType} {
		visit(root)
	}
	type tuple struct {
		X map[string]string `json:"x"`
	}
	defer func() {
		if recovered := recover(); recovered == nil || !strings.Contains(recovered.(string), "does not handle") {
			t.Errorf("an unknown kind is not refused: %v", recovered)
		}
	}()
	contractShape(reflect.TypeFor[tuple](), jsjson.Obj("x", jsjson.Obj("a", "a")))
}

// withAfter is object with key set to value right after the key after, or first when after is absent.
func withAfter(object *jsjson.Object, after, key string, value any) *jsjson.Object {
	kept := jsjson.NewObject()
	if !object.Has(after) {
		kept.Set(key, value)
	}
	for _, name := range object.Keys() {
		item, _ := object.Get(name)
		kept.Set(name, item)
		if name == after {
			kept.Set(key, value)
		}
	}
	return kept
}

// uiTestLane is a profile's UI test and a run's fixed UI tests as the runtime contract defines them.
func uiTestLane() (uiTest *jsjson.Object, tests []any) {
	uiTest = jsjson.Obj(
		"seed", []any{"node", "scripts/seed.mjs"},
		"accounts", jsjson.Obj("member", jsjson.Obj("username", "member@example.test", "password", "local-only-pass")),
		"login", jsjson.Obj("route", "/login",
			"username", jsjson.Obj("by", "name", "name", "Email"),
			"password", jsjson.Obj("by", "name", "name", "Password"),
			"submit", jsjson.Obj("by", "role", "role", "button", "name", "Sign in")),
	)
	tests = []any{jsjson.Obj("scenarioId", "s1", "account", "member",
		"steps", []any{jsjson.Obj("action", "goto", "route", "/dashboard")})}
	return uiTest, tests
}

// withUITestLane is a recorded work input with the run's fixed UI tests after its snapshot and, when its
// profile has factory settings, the profile's UI test after their first key; profiled is whether it had them.
func withUITestLane(input *jsjson.Object) (with *jsjson.Object, profiled bool) {
	uiTest, tests := uiTestLane()
	with = withAfter(input, "snapshot", "evaluationUiTests", tests)
	if run, ok := inputField(with, "run").(*jsjson.Object); ok {
		if profile, ok := inputField(run, "profile").(*jsjson.Object); ok {
			if factory, ok := inputField(profile, "factory").(*jsjson.Object); ok && len(factory.Keys()) > 0 {
				profiled = true
				with.Set("run", run.Clone().Set("profile", profile.Clone().Set("factory", withAfter(factory, factory.Keys()[0], "uiTest", uiTest))))
			}
		}
	}
	return with, profiled
}

// The runner is sent every key the runtime contract defines: a profile's UI test, a run's fixed UI tests and each
// check's kind stay in their place, and a key the contract does not define still goes.
func TestContractInputsSendEveryKeyTheContractDefines(t *testing.T) {
	t.Parallel()
	works := runsRecorded(t, "works").(*jsjson.Object)
	profiled := 0
	for _, name := range works.Keys() {
		item, _ := works.Get(name)
		input, ok := parsedInput(t, inputField(item, "input")).(*jsjson.Object)
		if !ok {
			continue
		}
		with, hasProfile := withUITestLane(input)
		if !hasProfile {
			continue
		}
		profiled++
		want, _ := withUITestLane(ContractWork(input).(*jsjson.Object))
		if got, want := inputText(ContractWork(with)), inputText(want); got != want {
			t.Errorf("%s: sent %s\nwant %s", name, got, want)
		}
	}
	if profiled == 0 {
		t.Fatal("no recorded input holds a profile's factory settings")
	}

	uiTest, tests := uiTestLane()
	factory := jsjson.Obj("preview", jsjson.Obj("command", []any{"node", "app.mjs"}, "port", 4100.0, "routes", []any{"/"}),
		"uiTest", uiTest, "tools", jsjson.Obj("node", "26"))
	work := jsjson.Obj("run", jsjson.Obj("profile", jsjson.Obj("name", "p", "factory", factory)),
		"evaluationUiTests", tests, "phase", "evaluate")
	undefined := jsjson.Obj("run", jsjson.Obj("profile", jsjson.Obj("name", "p",
		"factory", factory.Clone().Set("uiTest", uiTest.Clone().Set("internal", "not sent")))),
		"evaluationUiTests", tests, "phase", "evaluate", "internal", "not sent")
	if got, want := inputText(ContractWork(undefined)), inputText(work); got != want {
		t.Errorf("ContractWork = %s\nwant %s", got, want)
	}

	check := jsjson.Obj("checks", []any{jsjson.Obj("name", "unit", "command", []any{"npm", "test"}, "kind", "lint", "internal", "x")},
		"scope", "kept last")
	if got, want := inputText(ContractCheck(check)), `{"checks":[{"name":"unit","command":["npm","test"],"kind":"lint"}],"scope":"kept last"}`; got != want {
		t.Errorf("ContractCheck = %s\nwant %s", got, want)
	}
	perform := jsjson.Obj("kind", "check", "checks", []any{jsjson.Obj("name", "unit", "command", []any{"npm", "test"}, "kind", "lint")})
	if got := inputText(ContractRuntimeInput(perform)); got != `{"kind":"check","checks":[{"name":"unit","command":["npm","test"],"kind":"lint"}]}` {
		t.Errorf("check input = %s", got)
	}
}
