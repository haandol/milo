package factoryloopdomain

import (
	"crypto/sha256"
	"encoding/hex"
	"math"

	cstore "github.com/haandol/milo/server/internal/contract/store"
	"github.com/haandol/milo/server/internal/jsjson"
)

// AnalysisProse are the properties of a request analysis whose strings are free prose: summaries, meanings,
// responsibilities, conditions, scenario wording and pre-merge method details, uncertainties and the titles
// and goals of split or discovered work. An analysis a person supplies with a bundle keeps them with the
// project's secrets redacted; a secret in any other string (an identifier, a path, an evidence digest or
// quote, a name) refuses the bundle.
var AnalysisProse = map[string]bool{
	"summary": true, "checkCandidates": true, "uncertainties": true, "meaning": true, "responsibility": true,
	"inputs": true, "outputs": true, "condition": true, "reason": true, "unresolvedReason": true,
	"criterion": true, "input": true, "expectedOutcome": true, "detail": true, "expected": true,
	"actual": true, "title": true, "goal": true,
}

// Ref names one revision of a record a bundle builds on.
type Ref struct {
	Kind     string
	ID       string
	Revision float64
}

var refKinds = map[string]bool{"baseline": true, "ontology": true, "profile": true, "decision": true}

// ParseRef reads a reference to a record revision: an object of exactly a kind (baseline, ontology, profile
// or decision), a non-empty id and a revision that is a positive safe integer, and nothing else.
func ParseRef(value any) (Ref, bool) {
	object, ok := value.(*jsjson.Object)
	if !ok || object.Len() != 3 {
		return Ref{}, false
	}
	kind, _ := object.Get("kind")
	id, _ := object.Get("id")
	revision, _ := object.Get("revision")
	k, okKind := kind.(string)
	i, okID := id.(string)
	r, okRevision := revision.(float64)
	if !okKind || !refKinds[k] || !okID || i == "" || !okRevision || r <= 0 || r > 1<<53-1 || r != math.Trunc(r) {
		return Ref{}, false
	}
	return Ref{Kind: k, ID: i, Revision: r}, true
}

// ExclusionReasons are why a finding whose cause is not the execution method stays out of a pattern; a
// cause without one counts.
var ExclusionReasons = map[cstore.Cause]string{
	cstore.Incidental:           "일회성·원인 미확인 지적은 반복 수에 넣지 않습니다.",
	cstore.RequirementUnclear:   "업무 의미 원인은 요청 단위 리뷰에서 각 소유자의 확인을 기다립니다.",
	cstore.KnowledgeGap:         "업무 의미 원인은 요청 단위 리뷰에서 각 소유자의 확인을 기다립니다.",
	cstore.EvaluationInaccurate: "평가 부정확 지적은 관리자의 평가 사례 검토로 보냅니다.",
}

// Why a finding an improvement in progress or activated already holds stays out of a new pattern.
const (
	// HeldByPattern: a pattern review in progress or waiting for its improvement batch grouped it.
	HeldByPattern = "진행 중이거나 개선 묶음을 기다리는 패턴 리뷰가 이미 묶은 지적입니다."
	// HeldByBatch: an improvement batch in progress or activated grouped it.
	HeldByBatch = "진행 중이거나 활성화한 개선 묶음이 이미 묶은 지적입니다."
	// HeldForAdministrator: a pattern review left the proposal for its cause out of the batch for the
	// administrator to confirm, since the rule cannot be checked mechanically.
	HeldForAdministrator = "기계적으로 확인할 수 없어 관리자 확인을 기다리는 개선점의 지적입니다."
)

// RequestBasis is the digest of what a bundle's request analysis was made from: the SHA-256, in hex, of the
// JSON of the request's title, body, source and analysis, in that order, each as the request record states
// it. request is the record's JSON value as stored (jsjson keeps its key order); a member the record lacks
// is left out, as JavaScript leaves out an undefined one.
func RequestBasis(request *jsjson.Object) string {
	basis := jsjson.NewObject()
	for _, key := range []string{"title", "body", "source", "analysis"} {
		value, ok := request.Get(key)
		if !ok {
			value = jsjson.Undefined{}
		}
		basis.Set(key, value)
	}
	sum := sha256.Sum256(jsjson.MustStringify(basis))
	return hex.EncodeToString(sum[:])
}

// PatternFinding is a finding a pattern review groups, with its cause.
type PatternFinding = cstore.PatternEvidenceFinding

// PatternExclusion is a finding a pattern left out, and why.
type PatternExclusion = cstore.PatternPeriodExcluded
