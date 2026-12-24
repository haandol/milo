package factory_test

import (
	"fmt"
	"reflect"
	"slices"
	"strings"
	"testing"

	"github.com/haandol/milo/server/internal/contract/runtime"
	cstore "github.com/haandol/milo/server/internal/contract/store"
	"github.com/haandol/milo/server/internal/domain/factory"
)

// The UI test key: the local seed accounts, the seed command and the administrator's declared login a UI test
// report lane drives the preview's app with.

const uiTestPreview = "preview:\n  command: [node, app/server.mjs]\n  port: 4100\n  routes: [/login]\n"

// uiTestBlock is a UI test key with every part declared.
const uiTestBlock = `uiTest:
  seed: [node, scripts/seed-ui-accounts.mjs]
  seedSeconds: 90
  accounts:
    member:
      username: member@example.test
      password: local-only-pass
  login:
    route: /login
    username: { by: name, name: Email }
    password: { by: testId, testId: password-field }
    submit: { by: role, role: button, name: Sign in }
    success: { kind: path, route: /dashboard }
`

func front(lines ...string) string { return "---\n" + strings.Join(lines, "") + "---\n" }

// uiTestOf is a definition whose UI test key holds the accounts and login given, each block indented under it.
func uiTestOf(blocks ...string) string {
	return front(uiTestPreview, "uiTest:\n", strings.Join(blocks, ""))
}

func account(name, username, password string) string {
	return fmt.Sprintf("    %s:\n      username: %s\n      password: %s\n", name, username, password)
}

func TestReadsTheUITestKeyAsTheContractValue(t *testing.T) {
	t.Parallel()
	parsed := parse(t, front(uiTestPreview, uiTestBlock))
	got, ok := parsed.Definition.UITest.Get()
	if !ok {
		t.Fatal("no UI test")
	}
	seconds := int64(90)
	want := runtime.FactoryDefinitionUITest{
		Seed:        []string{"node", "scripts/seed-ui-accounts.mjs"},
		SeedSeconds: &seconds,
		Accounts: runtime.Record[runtime.FactoryDefinitionUITestAccountsValue]{
			{Key: "member", Value: runtime.FactoryDefinitionUITestAccountsValue{Username: "member@example.test", Password: "local-only-pass"}},
		},
		Login: &runtime.FactoryDefinitionUITestLogin{
			Route:    "/login",
			Username: runtime.UITarget{By: runtime.Name, Name: ptr("Email")},
			Password: runtime.UITarget{By: runtime.TestID, TestID: ptr("password-field")},
			Submit:   runtime.UITarget{By: runtime.Role, Role: ptr("button"), Name: ptr("Sign in")},
			Success:  &runtime.UIAssert{Kind: runtime.Path, Route: ptr("/dashboard")},
		},
	}
	if !reflect.DeepEqual(got, want) {
		t.Fatalf("UI test\n got  %+v\n want %+v", got, want)
	}
	if len(parsed.Ignored) != 0 {
		t.Errorf("ignored %v", parsed.Ignored)
	}
	// Every part but the key itself may be left out.
	bare := parse(t, front(uiTestPreview, "uiTest:\n  seed: [node, seed.mjs]\n"))
	if test, _ := bare.Definition.UITest.Get(); !reflect.DeepEqual(test, runtime.FactoryDefinitionUITest{Seed: []string{"node", "seed.mjs"}}) {
		t.Errorf("bare %+v", test)
	}
}

func TestTheUITestIsOneAdoptedValueThatReplacesKeepsOrClearsTheInheritedOne(t *testing.T) {
	t.Parallel()
	parsed := parse(t, front(uiTestPreview, uiTestBlock))
	operations, settings := factory.FactoryDefinitionParts(parsed.Definition, cstore.ProfileFactory{})
	// The UI test is no operational setting: it travels with the adopted profile only.
	if !reflect.DeepEqual(operations, cstore.FactoryOperations{MaxConcurrentByState: cstore.Record[float64]{}}) {
		t.Errorf("operations %+v", operations)
	}
	seconds := 90.0
	declared := &cstore.ProfileFactoryUITest{
		Seed:        []string{"node", "scripts/seed-ui-accounts.mjs"},
		SeedSeconds: &seconds,
		Accounts: cstore.Record[cstore.ProfileFactoryUITestAccountsValue]{
			{Key: "member", Value: cstore.ProfileFactoryUITestAccountsValue{Username: "member@example.test", Password: "local-only-pass"}},
		},
		Login: &cstore.ProfileFactoryUITestLogin{
			Route:    "/login",
			Username: cstore.ProfileFactoryUITestLoginUsername{By: cstore.Name, Name: ptr("Email")},
			Password: cstore.ProfileFactoryUITestLoginPassword{By: cstore.TestID, TestID: ptr("password-field")},
			Submit:   cstore.ProfileFactoryUITestLoginSubmit{By: cstore.Role, Role: ptr("button"), Name: ptr("Sign in")},
			Success:  &cstore.ProfileFactoryUITestLoginSuccess{Kind: cstore.ProfileFactoryUITestLoginSuccessKind("path"), Route: ptr("/dashboard")},
		},
	}
	if !reflect.DeepEqual(settings.UITest, declared) {
		t.Fatalf("UI test %+v", settings.UITest)
	}
	inherited := cstore.ProfileFactory{UITest: &cstore.ProfileFactoryUITest{
		Seed: []string{"make", "seed"},
		Accounts: cstore.Record[cstore.ProfileFactoryUITestAccountsValue]{
			{Key: "admin", Value: cstore.ProfileFactoryUITestAccountsValue{Username: "admin", Password: "admin-pass"}},
		},
	}}
	// A declared UI test replaces the inherited one whole: an account it leaves out is gone.
	if _, s := factory.FactoryDefinitionParts(parsed.Definition, inherited); !reflect.DeepEqual(s.UITest, declared) {
		t.Errorf("over inherited %+v", s.UITest)
	}
	if _, s := factory.FactoryDefinitionParts(runtime.FactoryDefinition{}, inherited); !reflect.DeepEqual(s.UITest, inherited.UITest) {
		t.Errorf("kept %+v", s.UITest)
	}
	for _, empty := range []string{"uiTest: {}\n", "uiTest: null\n", "uiTest:\n"} {
		cleared := parse(t, front(empty))
		if !cleared.Definition.UITest.Present || !cleared.Definition.UITest.Null {
			t.Errorf("%q reads as %+v", empty, cleared.Definition.UITest)
		}
		if _, s := factory.FactoryDefinitionParts(cleared.Definition, inherited); s.UITest != nil {
			t.Errorf("%q kept %+v", empty, s.UITest)
		}
	}
}

func TestReadsAUITestWithinItsBounds(t *testing.T) {
	t.Parallel()
	five := ""
	for i := range 5 {
		five += account(fmt.Sprintf("user-%d", i), "u", "p")
	}
	for _, c := range []struct{ label, text string }{
		{"five accounts", uiTestOf("  accounts:\n", five)},
		{"a name that only starts like a prototype member", uiTestOf("  accounts:\n", account("constructors", "u", "p"))},
		{"a 200 code point username", uiTestOf("  accounts:\n", account("member", strings.Repeat("a", 200), "p"))},
		{"a 200 code point username of 400 UTF-16 units", uiTestOf("  accounts:\n", account("member", strings.Repeat("😀", 200), "p"))},
		{"the shortest seed time", uiTestOf("  seedSeconds: 1\n")},
		{"the longest seed time", uiTestOf("  seedSeconds: 300\n")},
		{"a login without a success check", uiTestOf("  login:\n    route: /sign-in?next=/orders\n",
			"    username: { by: testId, testId: 'user:name' }\n    password: { by: name, name: Password }\n",
			"    submit: { by: role, role: button, name: Go }\n")},
		{"a login whose success is an element", uiTestOf("  login:\n    route: /login\n",
			"    username: { by: name, name: Email }\n    password: { by: name, name: Password }\n",
			"    submit: { by: name, name: Sign in }\n    success: { kind: visible, target: { by: role, role: heading, name: Orders } }\n")},
		{"a login whose success is a text", uiTestOf("  login:\n    route: /login\n",
			"    username: { by: name, name: Email }\n    password: { by: name, name: Password }\n",
			"    submit: { by: name, name: Sign in }\n    success: { kind: text, text: Welcome }\n")},
	} {
		t.Run(c.label, func(t *testing.T) {
			t.Parallel()
			if parsed := parse(t, c.text); !parsed.Definition.UITest.Present || parsed.Definition.UITest.Null {
				t.Errorf("UI test %+v", parsed.Definition.UITest)
			}
		})
	}
}

func TestRefusesAUITestOutsideItsBoundsWithAProblemThatNamesIt(t *testing.T) {
	t.Parallel()
	six := ""
	for i := range 6 {
		six += account(fmt.Sprintf("user-%d", i), "u", "p")
	}
	login := func(route, username string) string {
		return "  login:\n" + route + username + "    password: { by: name, name: Password }\n    submit: { by: name, name: Go }\n"
	}
	for _, c := range []struct{ label, text, problem string }{
		{"six accounts", uiTestOf("  accounts:\n", six), "uiTest.accounts: at most 5 accounts"},
		{"an account name with a capital", uiTestOf("  accounts:\n", account("Member", "u", "p")), "uiTest.accounts.Member"},
		{"an account named constructor", uiTestOf("  accounts:\n", account("constructor", "u", "p")), "uiTest.accounts.constructor"},
		{"an account name starting with a digit", uiTestOf("  accounts:\n", account("'1st'", "u", "p")), "uiTest.accounts.1st"},
		{"no seed time", uiTestOf("  seedSeconds: 0\n"), "uiTest.seedSeconds"},
		{"a seed time over five minutes", uiTestOf("  seedSeconds: 301\n"), "uiTest.seedSeconds"},
		{"a fractional seed time", uiTestOf("  seedSeconds: 1.5\n"), "uiTest.seedSeconds"},
		{"an empty seed", uiTestOf("  seed: []\n"), "uiTest.seed"},
		{"a password with a control character", uiTestOf("  accounts:\n", account("member", "u", `"pass\aword"`)),
			"uiTest.accounts.member.password: a value holds no control characters"},
		{"an empty username", uiTestOf("  accounts:\n", account("member", "''", "p")), "uiTest.accounts.member.username"},
		{"a 201 code point username", uiTestOf("  accounts:\n", account("member", strings.Repeat("a", 201), "p")),
			"uiTest.accounts.member.username"},
		{"a 201 code point username of surrogate pairs", uiTestOf("  accounts:\n", account("member", strings.Repeat("😀", 201), "p")),
			"uiTest.accounts.member.username"},
		{"an account without a password", uiTestOf("  accounts:\n    member:\n      username: u\n"), "uiTest.accounts.member.password"},
		{"a login target by markup", uiTestOf(login("    route: /login\n", "    username: { by: css, css: '#email' }\n")),
			"uiTest.login.username.by"},
		{"a login route with a host", uiTestOf(login("    route: 'http://evil.test/login'\n", "    username: { by: name, name: Email }\n")),
			"uiTest.login.route"},
		{"a login without a route", uiTestOf(login("", "    username: { by: name, name: Email }\n")), "uiTest.login.route"},
		{"a login role that is no role name", uiTestOf(login("    route: /login\n", "    username: { by: role, role: Text-Box, name: Email }\n")),
			"uiTest.login.username.role"},
		{"a login success the runner cannot check", uiTestOf(login("    route: /login\n", "    username: { by: name, name: Email }\n"),
			"    success: { kind: title, text: Home }\n"), "uiTest.login.success.kind"},
		{"a UI test that is no map", front(uiTestPreview, "uiTest: [seed]\n"), "uiTest"},
	} {
		t.Run(c.label, func(t *testing.T) {
			t.Parallel()
			if problems := strings.Join(refused(t, c.text), " | "); !strings.Contains(problems, c.problem) {
				t.Errorf("problems %q do not name %q", problems, c.problem)
			}
		})
	}
}

func TestIgnoresAUITestKeyMiloDoesNotKnowAndKeepsTheRest(t *testing.T) {
	t.Parallel()
	parsed := parse(t, uiTestOf("  accounts:\n    member:\n      username: u\n      password: p\n      role: owner\n", "  retries: 2\n"))
	if !slices.Equal(parsed.Ignored, []string{"uiTest.accounts.member.role", "uiTest.retries"}) {
		t.Errorf("ignored %v", parsed.Ignored)
	}
	test, _ := parsed.Definition.UITest.Get()
	want := runtime.Record[runtime.FactoryDefinitionUITestAccountsValue]{
		{Key: "member", Value: runtime.FactoryDefinitionUITestAccountsValue{Username: "u", Password: "p"}},
	}
	if !reflect.DeepEqual(test.Accounts, want) {
		t.Errorf("accounts %+v", test.Accounts)
	}
}

func TestTheFactoryGoalIgnoresTheUITest(t *testing.T) {
	t.Parallel()
	text := front("schedule:\n  unit: day\n  time: '09:00'\n  timezone: UTC\n", uiTestBlock)
	loop := parse(t, text, cstore.Factory)
	if loop.Definition.UITest.Present {
		t.Errorf("the factory goal took the UI test: %+v", loop.Definition.UITest)
	}
	if !slices.Contains(loop.Ignored, "uiTest") {
		t.Errorf("ignored %v", loop.Ignored)
	}
	// Ignored, its values are not judged: a factory loop definition with a UI test Milo would refuse still reads.
	parse(t, front("schedule:\n  unit: day\n  time: '09:00'\n  timezone: UTC\n", "uiTest:\n  seedSeconds: 0\n"), cstore.Factory)
	if product := parse(t, front(uiTestPreview, uiTestBlock)); !product.Definition.UITest.Present || slices.Contains(product.Ignored, "uiTest") {
		t.Errorf("product %+v %v", product.Definition.UITest, product.Ignored)
	}
}
