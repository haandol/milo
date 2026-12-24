package domain

import (
	"slices"

	"github.com/haandol/milo/server/internal/contract/runtime"
	cstore "github.com/haandol/milo/server/internal/contract/store"
)

// CheckKinds are the kinds a registered check may declare, in the order the verification strength names them.
var CheckKinds = []cstore.CheckKind{cstore.Type, cstore.Lint, cstore.CheckKindTest, cstore.Architecture, cstore.Build, cstore.Other}

// CheckKindNames are CheckKinds as text, for the input rules that refuse any other kind.
func CheckKindNames() []string {
	names := make([]string, len(CheckKinds))
	for i, kind := range CheckKinds {
		names[i] = string(kind)
	}
	return names
}

// DeclaresKind reports whether a check declares one of CheckKinds, other included. A check without a kind, or
// with any other value (which a definition never keeps), declares none.
func DeclaresKind(kind *cstore.CheckKind) bool {
	return kind != nil && slices.Contains(CheckKinds, *kind)
}

// CheckKindOf is the kind a check declares: one of CheckKinds, and other when it declares none or any other value.
// The kind never changes how a check runs or is judged.
func CheckKindOf(kind *cstore.CheckKind) cstore.CheckKind {
	if DeclaresKind(kind) {
		return *kind
	}
	return cstore.Other
}

// RegisteredCheck is a stored registered check as the runtime contract carries it, its kind and time limit
// included.
func RegisteredCheck(check cstore.DevelopmentCheck) DevelopmentCheck {
	converted := DevelopmentCheck{Name: check.Name, Command: check.Command}
	if check.Kind != nil {
		kind := runtime.CheckKind(*check.Kind)
		converted.Kind = &kind
	}
	if check.TimeoutMS != nil {
		limit := int64(*check.TimeoutMS)
		converted.TimeoutMS = &limit
	}
	return converted
}

// StoredCheck is a registered check as the canonical store keeps it, its kind and time limit included.
func StoredCheck(check DevelopmentCheck) cstore.DevelopmentCheck {
	converted := cstore.DevelopmentCheck{Name: check.Name, Command: check.Command}
	if check.Kind != nil {
		kind := cstore.CheckKind(*check.Kind)
		converted.Kind = &kind
	}
	if check.TimeoutMS != nil {
		limit := float64(*check.TimeoutMS)
		converted.TimeoutMS = &limit
	}
	return converted
}
