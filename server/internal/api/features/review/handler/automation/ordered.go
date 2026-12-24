package automation

import (
	"github.com/haandol/milo/server/internal/api/features/delivery/records"
	cstore "github.com/haandol/milo/server/internal/contract/store"
	"github.com/haandol/milo/server/internal/jsjson"
)

// The values tier processing writes, as JSON objects in the key order the TypeScript server builds them: what
// Milo constructs follows its construction order, and what it copies from a stored record (an assessment, a
// review revision, a rubric, a floor) is that stored object.

// listOf is a list of strings as a JSON list; nil is the empty list.
func listOf(items []string) []any { return deliveryrecords.StringValues(items) }

// evidenceObjects are evidence items as the review output states them: path, digest, quote.
func evidenceObjects(items []cstore.Evidence) []any {
	out := make([]any, len(items))
	for i, item := range items {
		out[i] = jsjson.Obj("path", item.Path, "digest", item.Digest, "quote", item.Quote)
	}
	return out
}

// reviewedEvidence is the evidence a perspective's result copies from the review: the stored evidence of the
// assessment's one judgment of the perspective (two judgments count as none), or the empty list.
func reviewedEvidence(result cstore.PerspectiveResult, assessment any, perspective cstore.ReviewPerspective) any {
	if len(result.Evidence) == 0 {
		return []any{}
	}
	var found any = jsjson.Undefined{}
	count := 0
	for _, item := range jsonItems(deliveryrecords.Member(assessment, "perspectives")) {
		if deliveryrecords.Member(item, "perspective") == string(perspective) {
			count++
			found = deliveryrecords.Member(item, "evidence")
		}
	}
	if count == 1 && !deliveryrecords.Nullish(found) {
		return found
	}
	return evidenceObjects(result.Evidence)
}

// jsonItems is a JSON value's list items; none for a value that is no list.
func jsonItems(value any) []any {
	list, _ := value.([]any)
	return list
}

// perspectiveObject is a perspective result as core's combine builds it: tier, reasons, conditions, evidence.
func perspectiveObject(result cstore.PerspectiveResult, assessment any, perspective cstore.ReviewPerspective) *jsjson.Object {
	return jsjson.Obj("tier", string(result.Tier), "reasons", listOf(result.Reasons), "conditions", listOf(result.Conditions),
		"evidence", reviewedEvidence(result, assessment, perspective))
}

// judgedTier is a tier judgment as core's judgeTier builds it: status, judged, tier, requiredApprovals,
// perspectives, fixed, extraHigh, weakening, defects, fastLane, unknownOnly, floor, reasons, rubric, review.
// floor, review and assessment are the stored objects the judgment copies (nil for none); extraHigh is the
// facts' extraHigh list as written.
//
// preExisting are the positions, in the assessment's defects, of the pre-existing defects the facts confirmed:
// they leave defects for preExistingDefects, which follows verificationStrength when there are any.
func judgedTier(judgment *cstore.PullTierJudgment, floor, review, assessment, extraHigh any, preExisting []float64) *jsjson.Object {
	stopped := judgment.Status == cstore.Stopped
	perspectives := judgment.Perspectives
	perspective := func(result cstore.PerspectiveResult, name cstore.ReviewPerspective) *jsjson.Object {
		if stopped {
			return perspectiveObject(result, nil, name)
		}
		return perspectiveObject(result, assessment, name)
	}
	fixed := make([]any, len(judgment.Fixed))
	for i, item := range judgment.Fixed {
		fixed[i] = jsjson.Obj("category", string(item.Category), "paths", listOf(item.Paths), "reasons", listOf(item.Reasons))
	}
	var extra any = []any{}
	if !stopped && !deliveryrecords.Nullish(extraHigh) {
		extra = extraHigh
	}
	var defects any = []any{}
	var confirmed []any
	if !stopped {
		if stored := deliveryrecords.Member(assessment, "defects"); !deliveryrecords.Nullish(stored) {
			defects = stored
			if len(preExisting) > 0 {
				positions := map[int]bool{}
				for _, position := range preExisting {
					positions[int(position)] = true
				}
				own := []any{}
				for i, item := range jsonItems(stored) {
					if positions[i] {
						confirmed = append(confirmed, item)
					} else {
						own = append(own, item)
					}
				}
				defects = own
			}
		}
	}
	var rubric any
	if judgment.Rubric != nil {
		rubric = jsjson.Obj("id", judgment.Rubric.ID, "revision", judgment.Rubric.Revision)
	}
	object := jsjson.Obj(
		"status", string(judgment.Status),
		"judged", string(judgment.Judged),
		"tier", string(judgment.Tier),
		"requiredApprovals", judgment.RequiredApprovals,
		"perspectives", jsjson.Obj(
			"business", perspective(perspectives.Business, cstore.Business),
			"complexity", perspective(perspectives.Complexity, cstore.Complexity),
			"novelty", perspective(perspectives.Novelty, cstore.Novelty),
			"verification", perspective(perspectives.Verification, cstore.Verification)),
		"fixed", fixed,
		"extraHigh", extra,
		"weakening", jsjson.Obj("weakens", judgment.Weakening.Weakens, "reasons", listOf(judgment.Weakening.Reasons)),
		"defects", defects,
		"fastLane", nullText(judgment.FastLane),
		"unknownOnly", judgment.UnknownOnly,
		"floor", orNull(floor),
		"reasons", listOf(judgment.Reasons),
		"rubric", rubric,
		"review", orNull(review),
	)
	if judgment.VerificationStrength != nil {
		object.Set("verificationStrength", strengthObject(judgment.VerificationStrength))
	}
	if len(confirmed) > 0 {
		object.Set("preExistingDefects", confirmed)
	}
	return object
}

// strengthObject is a verification strength in its schema's order: kinds, missing, then declared when the
// strength records it.
func strengthObject(strength *cstore.VerificationStrength) *jsjson.Object {
	object := jsjson.Obj("kinds", jsjson.Texts(strength.Kinds), "missing", jsjson.Texts(strength.Missing))
	if strength.Declared != nil {
		object.Set("declared", *strength.Declared)
	}
	return object
}

// fixedJudgment is a judgment fixed to the remote state its caller judged, as the TypeScript tier judgement spread
// it: the synthesis, then fingerprint, headSha and at.
func fixedJudgment(synthesis *jsjson.Object, fingerprint, headSHA string, at float64) *jsjson.Object {
	return synthesis.Clone().Set("fingerprint", fingerprint).Set("headSha", headSHA).Set("at", at)
}

// factsObject is the control service's facts as reviewFacts builds them: complete, lines, files, paths,
// addedTests, special, fixed, extraHigh, dependencies, newPaths, boundaries, similar, behaviors, weakening,
// ontologyReady, when a snapshot read failed, unread, then verificationStrength and the confirmed pre-existing
// defects' positions when there are any. behaviors is the object the caller passed;
// assessment the stored review output whose similar locations the verified ones are.
func factsObject(facts *cstore.TierFacts, behaviors, assessment any) *jsjson.Object {
	var added *jsjson.Object
	if facts.AddedTests != nil {
		added = jsjson.Obj("paths", listOf(facts.AddedTests.Paths), "lines", facts.AddedTests.Lines)
	} else {
		added = jsjson.Obj("paths", []any{}, "lines", 0.0)
	}
	special := make([]any, len(facts.Special))
	for i, item := range facts.Special {
		special[i] = jsjson.Obj("path", item.Path, "kind", string(item.Kind))
	}
	fixed := make([]any, len(facts.Fixed))
	for i, item := range facts.Fixed {
		fixed[i] = jsjson.Obj("category", string(item.Category), "paths", listOf(item.Paths))
	}
	extra := make([]any, len(facts.ExtraHigh))
	for i, item := range facts.ExtraHigh {
		extra[i] = jsjson.Obj("name", item.Name, "paths", listOf(item.Paths))
	}
	boundaries := facts.Boundaries
	var source any
	if boundaries.Source != nil {
		source = string(*boundaries.Source)
	}
	unconfirmed := boundaries.Unconfirmed != nil && *boundaries.Unconfirmed
	stored := jsonItems(deliveryrecords.Member(assessment, "similar"))
	verified := make([]any, len(facts.Similar.Verified))
	for i, item := range facts.Similar.Verified {
		var found any
		for _, cited := range stored {
			if deliveryrecords.Member(cited, "path") == item.Path && deliveryrecords.Member(cited, "startLine") == item.StartLine &&
				deliveryrecords.Member(cited, "endLine") == item.EndLine && deliveryrecords.Member(cited, "reason") == item.Reason {
				found = cited
				break
			}
		}
		if found == nil {
			found = jsjson.Obj("path", item.Path, "startLine", item.StartLine, "endLine", item.EndLine, "reason", item.Reason)
		}
		verified[i] = found
	}
	rejected := make([]any, len(facts.Similar.Rejected))
	for i, item := range facts.Similar.Rejected {
		rejected[i] = jsjson.Obj("path", item.Path, "reason", item.Reason)
	}
	unchecked := make([]any, len(facts.Similar.Unchecked))
	for i, item := range facts.Similar.Unchecked {
		unchecked[i] = jsjson.Obj("path", item.Path, "reason", item.Reason)
	}
	units := make([]any, len(facts.Similar.Units))
	for i, item := range facts.Similar.Units {
		units[i] = jsjson.Obj("unit", item.Unit, "status", string(item.Status))
	}
	weakening := facts.Weakening
	object := jsjson.Obj(
		"complete", facts.Complete,
		"lines", facts.Lines,
		"files", facts.Files,
		"paths", listOf(facts.Paths),
		"addedTests", added,
		"special", special,
		"fixed", fixed,
		"extraHigh", extra,
		"dependencies", jsjson.Obj("added", listOf(facts.Dependencies.Added), "unknown", listOf(facts.Dependencies.Unknown)),
		"newPaths", listOf(facts.NewPaths),
		"boundaries", jsjson.Obj("contexts", listOf(boundaries.Contexts), "rules", listOf(boundaries.Rules),
			"unmapped", listOf(boundaries.Unmapped), "importance", string(boundaries.Importance), "unconfirmed", unconfirmed,
			"source", source),
		"similar", jsjson.Obj("verified", verified, "rejected", rejected, "unchecked", unchecked, "units", units),
		"behaviors", behaviors,
		"weakening", jsjson.Obj("deletedTests", listOf(weakening.DeletedTests), "removedAssertions", listOf(weakening.RemovedAssertions),
			"changedAssertions", listOf(weakening.ChangedAssertions), "removedChecks", listOf(weakening.RemovedChecks),
			"repairedChecks", listOf(weakening.RepairedChecks),
			"evidenceMatched", weakening.EvidenceMatched != nil && *weakening.EvidenceMatched),
		"ontologyReady", facts.OntologyReady,
	)
	if facts.Unread != nil && *facts.Unread != "" {
		object.Set("unread", *facts.Unread)
	}
	if facts.VerificationStrength != nil {
		object.Set("verificationStrength", strengthObject(facts.VerificationStrength))
	}
	if len(facts.PreExistingDefects) > 0 {
		positions := make([]any, len(facts.PreExistingDefects))
		for i, position := range facts.PreExistingDefects {
			positions[i] = position
		}
		object.Set("preExistingDefects", positions)
	}
	return object
}

// tierBasisObject is the basis of a judgment as the TypeScript tier judgement built it: rubric, review, facts,
// assessment, stopped.
func tierBasisObject(rubric *ActiveRubric, review any, facts *jsjson.Object, assessment any, stopped *string) *jsjson.Object {
	var active any
	if rubric != nil {
		active = rubric.Object()
	}
	return jsjson.Obj("rubric", active, "review", orNull(review), "facts", facts, "assessment", orNull(assessment),
		"stopped", nullText(stopped))
}

// boundObject is a complexity bound in the rubric schema's order: maxLines, maxFiles, maxContexts.
func boundObject(bound cstore.TierBound) *jsjson.Object {
	return jsjson.Obj("maxLines", bound.MaxLines, "maxFiles", bound.MaxFiles, "maxContexts", bound.MaxContexts)
}

// rubricObject is a rubric as core's tierRubricSchema parses it, which both a supplied and a derived rubric
// go through: business, complexity, fixedPaths (in FIXED_CATEGORIES order), extraHigh, fastLanes.
func rubricObject(rubric *cstore.TierRubric) *jsjson.Object {
	paths := rubric.FixedPaths
	extra := make([]any, len(rubric.ExtraHigh))
	for i, item := range rubric.ExtraHigh {
		extra[i] = jsjson.Obj("name", item.Name, "paths", listOf(item.Paths))
	}
	lanes := make([]any, len(rubric.FastLanes))
	for i, lane := range rubric.FastLanes {
		effects := make([]any, len(lane.AllowedEffects))
		for j, effect := range lane.AllowedEffects {
			effects[j] = string(effect)
		}
		lanes[i] = jsjson.Obj("name", lane.Name, "maxLines", lane.MaxLines, "maxFiles", lane.MaxFiles,
			"allowedPaths", listOf(lane.AllowedPaths), "excludedPaths", listOf(lane.ExcludedPaths), "purpose", lane.Purpose,
			"maxImportance", string(lane.MaxImportance), "requiresOntology", lane.RequiresOntology, "changeType", lane.ChangeType,
			"allowedEffects", effects)
	}
	return jsjson.Obj(
		"business", jsjson.Obj("coreContexts", listOf(rubric.Business.CoreContexts), "coreRules", listOf(rubric.Business.CoreRules)),
		"complexity", jsjson.Obj("low", boundObject(rubric.Complexity.Low), "medium", boundObject(rubric.Complexity.Medium)),
		"fixedPaths", jsjson.Obj("permissions", listOf(paths.Permissions), "instructions", listOf(paths.Instructions),
			"ci", listOf(paths.Ci), "policy", listOf(paths.Policy), "contracts", listOf(paths.Contracts),
			"infrastructure", listOf(paths.Infrastructure), "storage", listOf(paths.Storage)),
		"extraHigh", extra,
		"fastLanes", lanes,
	)
}
