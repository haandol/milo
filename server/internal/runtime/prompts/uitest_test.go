package prompts

import (
	"strings"
	"testing"

	"github.com/haandol/milo/server/internal/contract/runtime"
)

// The values of the test account and of the declared sign-in that the prompts must never carry.
const (
	uiUsername     = "member@example.test"
	uiPassword     = "LOCAL-SEED-PASSWORD"
	uiLoginRoute   = "/login-route-marker"
	uiUsernameName = "USERNAME-FIELD-MARKER"
	uiPasswordName = "PASSWORD-FIELD-MARKER"
	uiSubmitName   = "SUBMIT-BUTTON-MARKER"
)

func uiLane() *UILane {
	return &UILane{
		Routes:   []string{"/accounts", "/settings"},
		Accounts: []UIAccount{{Name: "member", Fields: []string{"username", "password"}}},
		Login:    true,
		Viewport: UIViewport{Width: 1280, Height: 800},
		Limits:   UITestLimits,
	}
}

// uiTestSettings is a definition's uiTest with an account and a declared sign-in.
func uiTestSettings() *runtime.FactorySettingsUITest {
	usernameName, passwordName, submitName, role := uiUsernameName, uiPasswordName, uiSubmitName, "button"
	return &runtime.FactorySettingsUITest{
		Seed:     []string{"node", "scripts/seed.js"},
		Accounts: runtime.Record[runtime.FactorySettingsUITestAccountsValue]{{Key: "member", Value: runtime.FactorySettingsUITestAccountsValue{Username: uiUsername, Password: uiPassword}}},
		Login: &runtime.FactorySettingsUITestLogin{
			Route:    uiLoginRoute,
			Username: runtime.UITarget{By: runtime.Name, Name: &usernameName},
			Password: runtime.UITarget{By: runtime.Name, Name: &passwordName},
			Submit:   runtime.UITarget{By: runtime.Role, Role: &role, Name: &submitName},
		},
	}
}

func uiPreview() *runtime.FactorySettingsPreview {
	return &runtime.FactorySettingsPreview{Command: []string{"node", "server.js"}, Port: 3000, Routes: []string{"/accounts"}}
}

// With the lane on, the writer also learns to write UI tests and, as data, the lane's routes, account names
// with their fields, whether a sign-in is declared, the viewport and the limits; never an account's values or
// the sign-in's route and targets. Everything else of the prompt is the prompt without the lane.
func TestProbeWriterPromptDescribesAnActiveUILaneByNamesOnly(t *testing.T) {
	t.Parallel()
	tools := runtime.Record[string]{{Key: "fakepy", Value: "3.13"}}
	with := must(t)(ProbeWriterPrompt(document(), tools, uiLane()))
	without := must(t)(ProbeWriterPrompt(document(), tools, nil))
	excludes(t, with, hidden...)
	excludes(t, with, uiUsername, uiPassword, uiLoginRoute, uiUsernameName, uiPasswordName, uiSubmitName)
	includes(t, with, uiTestWriting, ".milo-evaluation/ui/")
	equal(t, "environment", data(t, with, "Environment (data):\n"), map[string]any{
		"languageTools": map[string]any{"fakepy": "3.13"},
		"ui": map[string]any{
			"routes":   []any{"/accounts", "/settings"},
			"accounts": []any{map[string]any{"name": "member", "fields": []any{"username", "password"}}},
			"login":    true,
			"viewport": map[string]any{"width": 1280.0, "height": 800.0},
			"limits":   map[string]any{"tests": float64(runtime.UITestsMax), "steps": float64(runtime.UITestStepsMax), "screenshots": float64(runtime.UITestShotsMax)},
		},
	})
	equal(t, "PLAN.json", data(t, with, "PLAN.json (data):\n"), documentData())
	instructions := func(prompt string) string {
		before, _, _ := strings.Cut(prompt, "\n\nEnvironment (data):\n")
		return before
	}
	if got := strings.Replace(instructions(with), "\n\n"+uiTestWriting, "", 1); got != instructions(without) {
		t.Fatalf("the lane changed more than its own instruction:\n%s", got)
	}

	// Without the lane the writer learns nothing of UI tests.
	excludes(t, without, uiTestWriting, ".milo-evaluation/ui")
	if _, present := data(t, without, "Environment (data):\n")["ui"]; present {
		t.Fatal("a prompt without the lane carries ui")
	}

	// A lane without routes or accounts still names them, as empty lists.
	bare := must(t)(ProbeWriterPrompt(document(), nil, &UILane{Limits: UITestLimits}))
	matches(t, "bare lane", data(t, bare, "Environment (data):\n"), map[string]any{
		"ui": map[string]any{"routes": []any{}, "accounts": []any{}, "login": false},
	})
}

// Only a profile that declares both a preview and UI tests asks the planner for the routes and elements of
// the scenarios a screen shows; the plan's data never carries the test accounts or the sign-in, and a profile
// with only one of the two plans as one with neither.
func TestPlanPromptAsksForScreenRoutesAndElementsOnlyWithTheUILane(t *testing.T) {
	t.Parallel()
	planWith := func(factory *runtime.FactorySettings) string {
		input := work(changeKind)
		input.Phase = ptr(runtime.Plan)
		input.Run.Profile.Factory = factory
		return must(t)(PlanPrompt(input))
	}
	neither := planWith(nil)
	excludes(t, neither, uiPlanning)
	for name, factory := range map[string]*runtime.FactorySettings{
		"no factory settings": {},
		"only a preview":      {Preview: uiPreview()},
		"only UI tests":       {UITest: uiTestSettings()},
	} {
		if got := planWith(factory); got != neither {
			t.Errorf("%s: the plan prompt is not the one without the lane:\n%s", name, got)
		}
	}
	lane := planWith(&runtime.FactorySettings{Preview: uiPreview(), UITest: uiTestSettings()})
	includes(t, lane, uiPlanning, "route (path only)", "data-testid")
	excludes(t, lane, uiUsername, uiPassword, uiLoginRoute, uiUsernameName, uiPasswordName, uiSubmitName)
	equal(t, "plan input", data(t, lane, planInput), data(t, neither, planInput))
	if got := strings.Replace(lane, uiPlanning, "", 1); got != neither {
		t.Fatalf("the lane changed more than its own instruction:\n%s", got)
	}
}
