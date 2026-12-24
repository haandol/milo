// Package workflowartifacts holds the artifacts a native workflow passes between its steps: the canonical
// artifacts of the fixed work input, the companion artifacts the runner derives from a parsed candidate, the
// digests that bind each delivery, and the judgement of when a modifying step's answer is due for its checks.
//
// Artifact values and digests are always the runner's own; a step's claimed trace never supplies them.
package workflowartifacts

import (
	"crypto/sha256"
	"encoding/hex"
	"strconv"
	"strings"

	"github.com/haandol/milo/server/internal/contract/runtime"
	"github.com/haandol/milo/server/internal/domain"
	"github.com/haandol/milo/server/internal/runtime/prompts"
	"github.com/haandol/milo/server/internal/runtime/workspace"
)

// Artifact is one artifact a workflow step receives: its identity, its value and the runner's digest of it.
type Artifact = prompts.Artifact

// The artifact each stage's candidate is delivered as.
const (
	BaselineCandidate = "baseline_candidate"
	OntologyCandidate = "ontology_candidate"
	AnalysisCandidate = "analysis"
	DecisionCandidate = "decision_candidate"
	ChangeCandidate   = "change_candidate"
	ReviewCandidate   = "review_candidate"
)

// DevelopmentCheckResults is the artifact the runner produces from the registered commands it actually ran.
const DevelopmentCheckResults = "development_check_results"

var candidateArtifact = map[domain.Stage]string{
	runtime.RuntimeReviewEvidenceSessionProfileStageBaseline: BaselineCandidate,
	runtime.RuntimeReviewEvidenceSessionProfileStageOntology: OntologyCandidate,
	runtime.RuntimeReviewEvidenceSessionProfileStageAnalysis: AnalysisCandidate,
	runtime.RuntimeReviewEvidenceSessionProfileStageDecision: DecisionCandidate,
	runtime.RuntimeReviewEvidenceSessionProfileStageChange:   ChangeCandidate,
	runtime.RuntimeReviewEvidenceSessionProfileStageReview:   ReviewCandidate,
}

// CandidateArtifact is the artifact a candidate of the stage is delivered as, and false for an unknown stage.
func CandidateArtifact(stage domain.Stage) (string, bool) {
	id, ok := candidateArtifact[stage]
	return id, ok
}

// fixedArtifactIDs are the canonical artifacts of the fixed work input; no step may mint one.
var fixedArtifactIDs = []string{
	"fixed_source",
	"fixed_profile",
	"adopted_baseline",
	"fixed_request",
	"fixed_ontology",
	"fixed_analysis",
	"decision_approvals",
	"fixed_review",
}

// FixedArtifactIDs are the identities of the canonical artifacts of the fixed work input, in a fixed order.
func FixedArtifactIDs() []string { return append([]string(nil), fixedArtifactIDs...) }

// IsFixed reports whether id names a canonical artifact of the fixed work input.
func IsFixed(id string) bool {
	for _, fixed := range fixedArtifactIDs {
		if fixed == id {
			return true
		}
	}
	return false
}

var builtInArtifactIDs = map[string]bool{
	BaselineCandidate:       true,
	OntologyCandidate:       true,
	AnalysisCandidate:       true,
	DecisionCandidate:       true,
	ChangeCandidate:         true,
	ReviewCandidate:         true,
	"coverage":              true,
	"source_evidence":       true,
	"check_candidates":      true,
	"verification":          true,
	"prerequisites":         true,
	DevelopmentCheckResults: true,
	"change_scope":          true,
}

// IsBuiltIn reports whether id names an artifact the runner derives itself: a candidate, a companion of one,
// or the development check results. A step's public artifacts never take one of these identities.
func IsBuiltIn(id string) bool { return builtInArtifactIDs[id] }

// NewArtifact is the artifact id holding value, with the value's fingerprint as its digest.
func NewArtifact(id string, value any) (Artifact, error) {
	digest, err := Fingerprint(value)
	if err != nil {
		return Artifact{}, err
	}
	return Artifact{ID: id, Digest: digest, Value: value}, nil
}

// sourceFile is a fixed snapshot file as the fixed_source artifact names it: everything but its content.
type sourceFile struct {
	Path     string                           `json:"path"`
	Digest   string                           `json:"digest"`
	Encoding runtime.EEncoding                `json:"encoding"`
	Kind     runtime.RuntimeSnapshotFileKind  `json:"kind"`
	Reason   *string                          `json:"reason"`
	Mode     *runtime.RuntimeSnapshotFileMode `json:"mode,omitempty"`
}

type fixedSource struct {
	SHA      string       `json:"sha"`
	Complete bool         `json:"complete"`
	Files    []sourceFile `json:"files"`
}

type adoptedBaseline struct {
	ID string `json:"id"`
}

type decisionApprovals struct {
	IDs       []string                                      `json:"ids"`
	Revisions []runtime.RuntimeWorkInputRunDecisionRevision `json:"revisions"`
	Decisions []runtime.RuntimeWorkInputDecision            `json:"decisions"`
}

// FixedArtifacts are the canonical artifacts of the fixed work input. They keep the input's identities and its
// nulls: an absent analysis or review is an explicit null, and a run without an adopted baseline has a null
// adopted_baseline. The source names the snapshot's files without their content.
func FixedArtifacts(work *runtime.RuntimeWorkInput) (map[string]Artifact, error) {
	files := make([]sourceFile, 0, len(work.Snapshot.Files))
	for _, file := range work.Snapshot.Files {
		files = append(files, sourceFile{
			Path: file.Path, Digest: file.Digest, Encoding: file.Encoding, Kind: file.Kind, Reason: file.Reason,
			Mode: file.Mode,
		})
	}
	var baseline any
	if work.Run.BaselineID != nil {
		baseline = adoptedBaseline{ID: *work.Run.BaselineID}
	}
	var analysis any
	if value, ok := work.Analysis.Get(); ok {
		analysis = value
	}
	var review any
	if work.Review != nil {
		review = work.Review
	}
	var request, ontology any
	if work.Request != nil {
		request = work.Request
	}
	if work.Ontology != nil {
		ontology = work.Ontology
	}
	values := map[string]any{
		"fixed_source":     fixedSource{SHA: work.Snapshot.SHA, Complete: work.Snapshot.Complete, Files: files},
		"fixed_profile":    work.Run.Profile,
		"adopted_baseline": baseline,
		"fixed_request":    request,
		"fixed_ontology":   ontology,
		"fixed_analysis":   analysis,
		"fixed_review":     review,
		"decision_approvals": decisionApprovals{
			IDs:       nonNil(work.Run.DecisionIDS),
			Revisions: nonNil(work.Run.DecisionRevisions),
			Decisions: nonNil(work.Decisions),
		},
	}
	artifacts := make(map[string]Artifact, len(values))
	for id, value := range values {
		item, err := NewArtifact(id, value)
		if err != nil {
			return nil, err
		}
		artifacts[id] = item
	}
	return artifacts, nil
}

// nonNil keeps an empty list a list: a nil slice would be written as null.
func nonNil[T any](items []T) []T {
	if items == nil {
		return []T{}
	}
	return items
}

type changeScope struct {
	ScopeChanged *bool `json:"scopeChanged,omitempty"`
}

// CandidateArtifacts are the artifacts a parsed candidate delivers: the candidate itself under its stage's
// artifact, and its companions from its public fields, never from the graph's output declarations. A baseline
// delivers its coverage; an ontology the evidence of its concepts, relations and business model as
// source_evidence; an analysis its evidence and check candidates; a decision its verification and
// prerequisites; a change whether it changed the scope.
func CandidateArtifacts(candidate *runtime.Candidate) map[string]any {
	values := map[string]any{}
	if id, ok := candidateArtifact[candidate.Kind]; ok {
		values[id] = candidate
	}
	switch candidate.Kind {
	case runtime.RuntimeReviewEvidenceSessionProfileStageBaseline:
		values["coverage"] = nonNil(candidate.Coverage)
	case runtime.RuntimeReviewEvidenceSessionProfileStageOntology:
		values["source_evidence"] = ontologyEvidence(candidate)
	case runtime.RuntimeReviewEvidenceSessionProfileStageAnalysis:
		var evidence []runtime.Evidence
		var checks []string
		if candidate.Analysis != nil {
			evidence, checks = candidate.Analysis.Evidence, candidate.Analysis.CheckCandidates
		}
		values["source_evidence"] = nonNil(evidence)
		values["check_candidates"] = nonNil(checks)
	case runtime.RuntimeReviewEvidenceSessionProfileStageDecision:
		values["verification"] = nonNil(candidate.Verification)
		values["prerequisites"] = nonNil(candidate.Prerequisites)
	case runtime.RuntimeReviewEvidenceSessionProfileStageChange:
		values["change_scope"] = changeScope{ScopeChanged: candidate.ScopeChanged}
	}
	return values
}

// ontologyEvidence is every piece of evidence of an ontology candidate in order: its concepts, its relations,
// and its business model's contexts, rules, steps, handoffs and coverage (contexts, rules, flows, handoffs).
func ontologyEvidence(candidate *runtime.Candidate) []runtime.Evidence {
	evidence := []runtime.Evidence{}
	for _, item := range candidate.Concepts {
		evidence = append(evidence, item.Evidence...)
	}
	for _, item := range candidate.Relations {
		evidence = append(evidence, item.Evidence...)
	}
	if model := candidate.BusinessModel; model != nil {
		for _, item := range model.Contexts {
			evidence = append(evidence, item.Evidence...)
		}
		for _, item := range model.Rules {
			evidence = append(evidence, item.Evidence...)
		}
		for _, item := range model.Steps {
			evidence = append(evidence, item.Evidence...)
		}
		for _, item := range model.Handoffs {
			evidence = append(evidence, item.Evidence...)
		}
		evidence = append(evidence, model.Coverage.Contexts.Evidence...)
		evidence = append(evidence, model.Coverage.Rules.Evidence...)
		evidence = append(evidence, model.Coverage.Flows.Evidence...)
		evidence = append(evidence, model.Coverage.Handoffs.Evidence...)
	}
	return evidence
}

// CheckableAnswer reports whether a turn's answer is a complete output of a modifying step that the step's
// checks are due for: a change candidate that keeps the scope, permitted public artifacts only (declared by
// the step, not fixed, not built in, each once), and every declared output except the development check
// results. Anything else ends the step's turns and is judged after the session exactly as a one-shot answer
// would be. A nil candidate is an answer without one.
func CheckableAnswer(step domain.WorkflowStep, candidate *runtime.Candidate, artifactIDs []string) bool {
	if candidate == nil || candidate.Kind != runtime.RuntimeReviewEvidenceSessionProfileStageChange ||
		(candidate.ScopeChanged != nil && *candidate.ScopeChanged) {
		return false
	}
	values := map[string]bool{}
	for id := range CandidateArtifacts(candidate) {
		values[id] = true
	}
	for _, id := range artifactIDs {
		if !contains(step.Outputs, id) || IsFixed(id) || IsBuiltIn(id) || values[id] {
			return false
		}
		values[id] = true
	}
	for _, id := range step.Outputs {
		if id != DevelopmentCheckResults && !values[id] {
			return false
		}
	}
	return true
}

func contains(items []string, item string) bool {
	for _, candidate := range items {
		if candidate == item {
			return true
		}
	}
	return false
}

// SourceDigest is the fingerprint of a workspace tree: every file's path, the SHA-256 of its bytes and its
// execute bit, in the order a sorted depth-first walk reads them.
func SourceDigest(source workspace.Tree) string {
	paths := source.Paths()
	// The canonical form of [{path, digest, executable}] has its keys in collation order: digest, executable,
	// path.
	var b strings.Builder
	b.WriteByte('[')
	for i, path := range paths {
		if i > 0 {
			b.WriteByte(',')
		}
		file := source[path]
		sum := sha256.Sum256(file.Bytes)
		b.WriteString(`{"digest":"` + hex.EncodeToString(sum[:]) + `","executable":` +
			strconv.FormatBool(file.Executable) + `,"path":`)
		writeQuoted(&b, path)
		b.WriteByte('}')
	}
	b.WriteByte(']')
	return digestText(b.String())
}

// Delivered are the artifacts ids name, in that order, each still holding the value its digest was taken of.
// A missing artifact, or one whose value no longer matches its digest, is not ready.
func Delivered(ids []string, available map[string]Artifact) ([]Artifact, error) {
	delivered := make([]Artifact, 0, len(ids))
	for _, id := range ids {
		item, ok := available[id]
		if !ok {
			return nil, failure(runtime.RuntimeErrorNotReady)
		}
		digest, err := Fingerprint(item.Value)
		if err != nil {
			return nil, err
		}
		if digest != item.Digest {
			return nil, failure(runtime.RuntimeErrorNotReady)
		}
		delivered = append(delivered, item)
	}
	return delivered, nil
}

// InputBindings are the identities and digests of the artifacts a step received, as its observation records
// them.
func InputBindings(artifacts []Artifact) []runtime.RuntimeWorkflowObservationInputArtifact {
	bindings := make([]runtime.RuntimeWorkflowObservationInputArtifact, 0, len(artifacts))
	for _, item := range artifacts {
		bindings = append(bindings, runtime.RuntimeWorkflowObservationInputArtifact{ID: item.ID, Digest: item.Digest})
	}
	return bindings
}

// OutputBindings are the identities and digests of the artifacts a step produced, as its observation records
// them.
func OutputBindings(artifacts []Artifact) []runtime.RuntimeWorkflowObservationOutputArtifact {
	bindings := make([]runtime.RuntimeWorkflowObservationOutputArtifact, 0, len(artifacts))
	for _, item := range artifacts {
		bindings = append(bindings, runtime.RuntimeWorkflowObservationOutputArtifact{ID: item.ID, Digest: item.Digest})
	}
	return bindings
}

// Error is an artifact delivery the runtime refused, with the runtime contract's error code. Its message is the
// code alone.
type Error struct {
	Code runtime.RuntimeError
}

func (e *Error) Error() string { return string(e.Code) }

func failure(code runtime.RuntimeError) error { return &Error{Code: code} }
