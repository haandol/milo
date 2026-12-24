package domain

import (
	"reflect"
	"testing"

	cstore "github.com/haandol/milo/server/internal/contract/store"
)

func kinded(kinds ...string) []cstore.DevelopmentCheck {
	checks := make([]cstore.DevelopmentCheck, len(kinds))
	for i, kind := range kinds {
		checks[i] = cstore.DevelopmentCheck{Name: "check", Command: []string{"x"}}
		if kind != "" {
			declared := cstore.CheckKind(kind)
			checks[i].Kind = &declared
		}
	}
	return checks
}

func TestVerificationStrengthNeedsAStaticCheckAndATest(t *testing.T) {
	static, test := cstore.Static, cstore.VerificationGapTest
	for _, c := range []struct {
		name     string
		checks   []cstore.DevelopmentCheck
		kinds    []cstore.CheckKind
		missing  []cstore.VerificationGap
		declared bool
	}{
		{"no checks", nil, []cstore.CheckKind{}, []cstore.VerificationGap{static, test}, false},
		{"undeclared kinds read as other", kinded("", ""), []cstore.CheckKind{cstore.Other}, []cstore.VerificationGap{static, test}, false},
		{"an unknown kind reads as other", kinded("unit"), []cstore.CheckKind{cstore.Other}, []cstore.VerificationGap{static, test}, false},
		{"an explicit other is a declaration", kinded("other", ""), []cstore.CheckKind{cstore.Other},
			[]cstore.VerificationGap{static, test}, true},
		{"type and test", kinded("test", "type"), []cstore.CheckKind{cstore.Type, cstore.CheckKindTest}, []cstore.VerificationGap{}, true},
		{"lint and test", kinded("lint", "test", "lint"), []cstore.CheckKind{cstore.Lint, cstore.CheckKindTest}, []cstore.VerificationGap{}, true},
		{"a static check only", kinded("type", "build"), []cstore.CheckKind{cstore.Type, cstore.Build}, []cstore.VerificationGap{test}, true},
		{"a test only", kinded("test", "architecture", ""), []cstore.CheckKind{cstore.CheckKindTest, cstore.Architecture, cstore.Other},
			[]cstore.VerificationGap{static}, true},
	} {
		got := VerificationStrength(c.checks)
		if !reflect.DeepEqual(got.Kinds, c.kinds) || !reflect.DeepEqual(got.Missing, c.missing) || got.Declared == nil ||
			*got.Declared != c.declared {
			t.Errorf("%s: %+v, want kinds %v missing %v declared %v", c.name, got, c.kinds, c.missing, c.declared)
		}
		if enforced := StrengthEnforced(&got); enforced != (c.declared && len(c.missing) > 0) {
			t.Errorf("%s: enforced %v", c.name, enforced)
		}
	}
	// A strength fixed before declarations were recorded, or none at all, keeps nothing above low.
	if StrengthEnforced(nil) || StrengthEnforced(&cstore.VerificationStrength{Kinds: []cstore.CheckKind{cstore.Lint},
		Missing: []cstore.VerificationGap{test}}) {
		t.Error("a strength without a recorded declaration is enforced")
	}
}
