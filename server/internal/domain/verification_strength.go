package domain

import cstore "github.com/haandol/milo/server/internal/contract/store"

// VerificationStrength is whether a project's active registered checks hold a static check (type or lint) and a
// test: the kinds they declare, each once in CheckKinds order, what they lack, static before test, and whether
// any of them declares a kind at all.
func VerificationStrength(checks []cstore.DevelopmentCheck) cstore.VerificationStrength {
	read := map[cstore.CheckKind]bool{}
	declared := false
	for _, check := range checks {
		read[CheckKindOf(check.Kind)] = true
		declared = declared || DeclaresKind(check.Kind)
	}
	strength := cstore.VerificationStrength{Kinds: []cstore.CheckKind{}, Missing: []cstore.VerificationGap{}, Declared: &declared}
	for _, kind := range CheckKinds {
		if read[kind] {
			strength.Kinds = append(strength.Kinds, kind)
		}
	}
	if !read[cstore.Type] && !read[cstore.Lint] {
		strength.Missing = append(strength.Missing, cstore.Static)
	}
	if !read[cstore.CheckKindTest] {
		strength.Missing = append(strength.Missing, cstore.VerificationGapTest)
	}
	return strength
}

// StrengthEnforced reports whether a verification strength keeps the verification perspective above low: a
// check declares a kind and a static check or a test is missing. A strength fixed before declarations were
// recorded, or one of a project that declares no kind, is shown only.
func StrengthEnforced(strength *cstore.VerificationStrength) bool {
	return strength != nil && strength.Declared != nil && *strength.Declared && len(strength.Missing) > 0
}
