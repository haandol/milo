package main

import (
	"fmt"
	"slices"
	"strings"

	"github.com/haandol/milo/server/internal/jsjson"
)

// clarificationQuestion is the question a controlled clarification analysis asks.
const clarificationQuestion = "Which delivery window allows a refund?"

// candidates make the controlled candidate of each kind of work from its input.
type candidates struct {
	model    string
	ontology string
}

// businessModel is the fixture's business model with every element citing evidence.
func (c *candidates) businessModel(evidence []any) *jsjson.Object {
	model := object([]byte(c.model))
	for _, kind := range []string{"contexts", "rules", "steps", "handoffs"} {
		for _, element := range list(model, kind) {
			element.(*jsjson.Object).Set("evidence", deep(evidence))
			if kind != "contexts" {
				element.(*jsjson.Object).Set("realizations", deep(evidence))
			}
		}
	}
	if coverage := obj(model, "coverage"); coverage != nil {
		for _, key := range coverage.Keys() {
			if entry := obj(coverage, key); entry != nil {
				entry.Set("evidence", deep(evidence))
			}
		}
	}
	return model
}

// candidate is the controlled candidate for a build and every other kind of work, as a test's override starts
// from it.
func (c *candidates) candidate(input *jsjson.Object, analysisKind string, ticketReview any) *jsjson.Object {
	var file *jsjson.Object
	for _, entry := range list(input, "snapshot", "files") {
		if strings.HasPrefix(str(entry, "path"), "docs/adr/orders/") {
			file = entry.(*jsjson.Object)
			break
		}
	}
	evidence := []any{jsjson.Obj("path", str(file, "path"), "digest", str(file, "digest"), "quote", "Only authorized users may read orders.")}
	switch str(input, "run", "kind") {
	case "review":
		return reviewCandidate(input)
	case "baseline":
		return baselineCandidate(input)
	case "ontology":
		return c.ontologyCandidate(evidence)
	case "analysis":
		return c.analysisCandidate(input, evidence, analysisKind, ticketReview)
	case "decision":
		return decisionCandidate(input, str(file, "path"))
	}
	return changeCandidate(input, true)
}

func idsOf(items []any) []any { return mapped(items, func(item any) any { return str(item, "id") }) }

func reviewCandidate(input *jsjson.Object) *jsjson.Object {
	review := obj(input, "review")
	var scopes []any
	for _, session := range list(review, "sessions") {
		if scope := obj(session, "analysis", "workScope"); scope != nil {
			scopes = append(scopes, scope)
		}
	}
	collect := func(key string) []any {
		var all []any
		for _, scope := range scopes {
			all = append(all, idsOf(list(scope, key))...)
		}
		return unique(all)
	}
	return jsjson.Obj("kind", "review", "assessment", jsjson.Obj(
		"summary", "Reviewed public scope, actual checks and workflow observations.",
		"findings", []any{jsjson.Obj(
			"id", "observed-scope", "verdict", "unknown",
			"summary", "Inspect the linked public results before changing business meaning.",
			"contextIds", collect("contexts"), "ruleIds", collect("rules"), "handoffIds", collect("handoffs"),
			"scenarioIds", idsOf(list(review, "scenarios")), "evidenceIds", idsOf(list(review, "observations")),
		)},
		"impacts", jsjson.Obj(
			"ontology", jsjson.Obj("status", "unknown", "reason", "Business meaning is not established by a fixture success flag."),
			"workflow", jsjson.Obj("status", "unnecessary", "reason", "Observed steps use the registered built-in handoffs."),
		),
		"proposals", []any{}, "uncertainties", []any{},
	))
}

func baselineCandidate(input *jsjson.Object) *jsjson.Object {
	coverage := mapped(list(input, "snapshot", "files"), func(entry any) any {
		return jsjson.Obj("path", str(entry, "path"), "status", "analyzed", "reason", "Fixed source inspected.")
	})
	return jsjson.Obj("kind", "baseline", "summary", "Existing decisions and harness preserved.", "coverage", coverage,
		"changes", []any{}, "conflicts", []any{}, "toolVersion", "fixture")
}

func (c *candidates) ontologyCandidate(evidence []any) *jsjson.Object {
	return jsjson.Obj("kind", "ontology", "businessModel", c.businessModel(evidence), "turtle", c.ontology,
		"concepts", []any{jsjson.Obj("id", "order", "contextId", "orders", "name", "Order", "meaning", "An authorized order lookup",
			"importance", "low", "evidence", evidence, "sourceVerdict", "stated")},
		"relations", []any{}, "uncertainties", []any{}, "toolVersion", "fixture")
}

func (c *candidates) analysisCandidate(input *jsjson.Object, evidence []any, analysisKind string, ticketReview any) *jsjson.Object {
	ontologyEnabled := at(input, "project", "ontologyEnabled") == true
	model := c.businessModel(evidence)
	if ontologyEnabled && obj(input, "ontology", "businessModel") != nil {
		model = obj(input, "ontology", "businessModel")
	}
	var guide *jsjson.Object
	for _, entry := range list(input, "snapshot", "files") {
		if str(entry, "path") == "docs/guide.md" {
			guide = entry.(*jsjson.Object)
		}
	}
	guideEvidence := []any{}
	if content := str(guide, "content"); content != "" {
		guideEvidence = []any{jsjson.Obj("path", str(guide, "path"), "digest", str(guide, "digest"), "quote", jsjson.Trim(content))}
	}
	expected := "Order lookup guide has a spelling error."
	contexts, rules, steps, handoffs := list(model, "contexts"), list(model, "rules"), list(model, "steps"), list(model, "handoffs")
	basis := "source"
	if ontologyEnabled {
		basis = "ontology"
	}
	var concepts []any
	if ontologyEnabled && obj(input, "ontology") != nil {
		concepts = []any{}
		for _, concept := range list(input, "ontology", "concepts") {
			if str(concept, "contextId") != "" {
				concepts = append(concepts, spread(concept.(*jsjson.Object), "contextId", str(concept, "contextId")))
			}
		}
	} else {
		concepts = []any{jsjson.Obj("id", "order", "contextId", "orders", "name", "Order", "meaning", "An authorized order lookup",
			"importance", "low", "evidence", evidence, "sourceVerdict", "inferred")}
	}
	stepOf := func(id string) any {
		for _, step := range steps {
			if str(step, "id") == id {
				return step
			}
		}
		return nil
	}
	workUnits := mapped(contexts, func(context any) any {
		id := str(context, "id")
		ownRules := filtered(rules, func(rule any) bool { return str(rule, "contextId") == id })
		ownSteps := filtered(steps, func(step any) bool { return str(step, "contextId") == id })
		stepIDs := stringsOf(idsOf(ownSteps))
		ownHandoffs := filtered(handoffs, func(handoff any) bool {
			return slices.Contains(stepIDs, str(handoff, "fromStepId")) || slices.Contains(stepIDs, str(handoff, "toStepId"))
		})
		var realizations []any
		for _, item := range append(append(slices.Clone(ownRules), ownSteps...),
			filtered(ownHandoffs, func(handoff any) bool { return str(handoff, "contextId") == id })...) {
			realizations = append(realizations, list(item, "realizations")...)
		}
		var preconditionIDs []any
		for _, step := range ownSteps {
			preconditionIDs = append(preconditionIDs, list(step, "predecessors")...)
		}
		for _, handoff := range ownHandoffs {
			if slices.Contains(stepIDs, str(handoff, "toStepId")) {
				preconditionIDs = append(preconditionIDs, str(handoff, "fromStepId"))
			}
		}
		preconditions := mapped(unique(preconditionIDs), func(stepID any) any {
			condition := ""
			found := false
			for _, handoff := range ownHandoffs {
				if str(handoff, "fromStepId") == stepID {
					condition, found = str(handoff, "condition"), true
					break
				}
			}
			if !found {
				condition = strings.Join(stringsOf(list(stepOf(stepID.(string)), "outputs")), ", ")
			}
			return jsjson.Obj("stepId", stepID, "condition", condition, "evidence", deep(list(stepOf(stepID.(string)), "evidence")))
		})
		if realizations == nil {
			realizations = []any{}
		}
		return jsjson.Obj("id", id+"-guide", "contextId", id, "responsibility", str(context, "responsibility"),
			"ruleIds", idsOf(ownRules), "stepIds", idsOf(ownSteps), "handoffIds", idsOf(ownHandoffs),
			"allowedPaths", []any{"docs/guide.md"}, "realizations", deep(realizations), "preconditions", preconditions,
			"evidence", deep(at(context, "evidence")), "sourceVerdict", str(context, "sourceVerdict"))
	})
	sharedScope := []any{}
	if len(contexts) > 1 {
		var sharedEvidence []any
		for _, context := range contexts {
			sharedEvidence = append(sharedEvidence, list(context, "evidence")...)
		}
		sharedScope = []any{jsjson.Obj("id", "shared-guide",
			"responsibility", "Describe each participating context without changing its lookup or handoff rules.",
			"contextIds", idsOf(contexts), "ruleIds", idsOf(rules), "allowedPaths", []any{"docs/guide.md"},
			"evidence", deep(sharedEvidence), "sourceVerdict", "inferred")}
	}
	checks := list(input, "run", "profile", "checks")
	checkNames := stringsOf(mapped(checks, func(check any) any { return str(check, "name") }))
	verificationEvidence := guideEvidence
	if len(verificationEvidence) == 0 {
		verificationEvidence = evidence
	}
	verification := jsjson.Obj("source", "supplemented", "kind", "new_test", "detail", "docs/guide.md", "evidence", deep(verificationEvidence))
	if len(checks) > 0 {
		verification = jsjson.Obj("source", "supplemented", "kind", "registered_check", "detail", strings.Join(checkNames, ", "),
			"evidence", deep(verificationEvidence))
	}
	checkRefs := make([]any, len(checkNames))
	for i, name := range checkNames {
		checkRefs[i] = name
	}
	scenario := jsjson.Obj("id", "lookup-guide-wording", "source", "request",
		"criterion", "The guide uses correct wording while preserving authorized lookup and the permitted result.",
		"input", "Read the order lookup guide as a customer requesting an authorized lookup.",
		"expectedOutcome", expected, "behavior", "changed", "ruleIds", idsOf(rules), "handoffIds", idsOf(handoffs),
		"checkRefs", checkRefs, "evidence", deep(append(slices.Clone(evidence), guideEvidence...)), "verification", verification)
	workScope := deep(model).(*jsjson.Object)
	workScope.Set("basis", basis)
	workScope.Set("concepts", concepts)
	workScope.Set("workUnits", workUnits)
	workScope.Set("sharedScope", sharedScope)
	workScope.Set("scenarios", []any{scenario})
	workScope.Set("importanceEvidence", deep(guideEvidence))
	workScope.Set("uncertainties", []any{})
	uncertainties := []any{}
	if analysisKind == "clarification" {
		uncertainties = []any{clarificationQuestion}
	}
	discrepancies := []any{}
	if analysisKind == "bug" {
		actual := "Guide content is unavailable."
		if content := str(guide, "content"); content != "" {
			actual = jsjson.Trim(content)
		}
		var contract []any
		for _, rule := range rules {
			contract = append(contract, list(rule, "realizations")...)
		}
		discrepancies = []any{jsjson.Obj("scenarioId", "lookup-guide-wording", "ruleIds", idsOf(rules), "expected", expected,
			"actual", actual, "contract", deep(contract), "evidence", deep(guideEvidence))}
	}
	analysis := jsjson.Obj("kind", analysisKind, "summary", "Compared request with the fixed authorized order contract.",
		"affectedPaths", []any{"docs/guide.md"}, "checkCandidates", []any{"Run node --test and verify the corrected wording."},
		"evidence", evidence, "importance", "low", "uncertainties", uncertainties,
		"contractChanges", analysisKind == "contract_change" || analysisKind == "feature",
		"workScope", workScope, "discrepancies", discrepancies)
	if ticketReview != nil {
		analysis.Set("ticketReview", ticketReview)
	}
	return jsjson.Obj("kind", "analysis", "analysis", analysis)
}

func decisionCandidate(input *jsjson.Object, contractPath string) *jsjson.Object {
	scope := obj(input, "analysis", "workScope")
	return jsjson.Obj("kind", "decision", "title", "Requested order lookup change",
		"body", "# Decision\n\n"+str(input, "request", "body"),
		"verification", []any{"The requested order lookup result is visible."}, "prerequisites", []any{},
		"scope", jsjson.Obj("contextIds", idsOf(list(scope, "contexts")), "ruleIds", idsOf(list(scope, "rules")),
			"handoffIds", idsOf(list(scope, "handoffs")), "scenarioIds", idsOf(list(scope, "scenarios")),
			"owner", jsjson.Obj("path", contractPath, "question", "How does authorized order lookup fulfill the requested behavior?",
				"boundary", "orders/order-lookup", "mode", "amend", "rationale", nil, "branchOf", nil)),
		"adoptionPrerequisites", []any{})
}

// checkResults are the profile's checks as passed or failed results.
func checkResults(checks []any, passed bool) []any {
	return mapped(checks, func(check any) any {
		status, exit, summary := "passed", 0, "Passed controlled fixture."
		if !passed {
			status, exit, summary = "failed", 1, "Injected fixture failure."
		}
		return spread(check.(*jsjson.Object), "status", status, "exitCode", exit, "durationMs", 1, "summary", summary)
	})
}

func fileChange(path, content string) *jsjson.Object {
	return jsjson.Obj("path", path, "content", content, "encoding", "utf8", "executable", false)
}

func changeCandidate(input *jsjson.Object, checksPass bool) *jsjson.Object {
	return jsjson.Obj("kind", "change", "changes", []any{fileChange("docs/guide.md", "Order lookup guide has a spelling error.\n")},
		"checks", checkResults(list(input, "run", "profile", "checks"), checksPass),
		"summary", "Fixed the guide within the approved contract.", "scopeChanged", false)
}

// evaluated is what an evaluation phase answers: the build it evaluates is the run's start point and its checks.
func evaluated(input *jsjson.Object) *jsjson.Object {
	changes, checks := deep(at(input, "run", "changes")), deep(at(input, "run", "checks"))
	if changes == nil {
		changes = []any{}
	}
	if checks == nil {
		checks = []any{}
	}
	return jsjson.Obj("kind", "change", "changes", changes, "checks", checks, "summary", "Evaluated the build with the plan.",
		"scopeChanged", false)
}

// outcome is what a scenario's evaluation probe observes on the base and the candidate.
type outcome struct {
	base, candidate string
	output, source  string
}

// assessment is a controlled evaluation of a change candidate: the probes of the plan revision and their
// receipts, nil for another candidate or work without a scope.
func assessment(input *jsjson.Object, candidate *jsjson.Object, probe *outcome) *jsjson.Object {
	scope := obj(input, "analysis", "workScope")
	if str(candidate, "kind") != "change" || scope == nil {
		return nil
	}
	revision := 1.0
	if value, ok := num(input, "plan", "revision"); ok {
		revision = value
	}
	value := jsjson.Obj("sourceSha", str(input, "snapshot", "sha"), "scopeDigest", digest(evidencePayload(scope)),
		"changeDigest", digest(evidencePayload(at(candidate, "changes"))), "checkDigest", digest(evidencePayload(at(candidate, "checks"))),
		"planRevision", revision)
	if probe == nil {
		value.Set("probes", []any{})
		value.Set("receipts", []any{})
		return value
	}
	var probes []any
	for _, scenario := range list(scope, "scenarios") {
		if at(scenario, "behavior") == nil {
			continue
		}
		id := str(scenario, "id")
		var fixed any
		for _, existing := range list(input, "evaluationProbes") {
			if str(existing, "scenarioId") == id {
				fixed = deep(existing)
				break
			}
		}
		if fixed == nil {
			source := probe.source
			if source == "" {
				source = "process.exit(0)\n"
			}
			fixed = jsjson.Obj("scenarioId", id, "files", []any{jsjson.Obj("path", ".milo-evaluation/"+id+".mjs", "content", source)},
				"command", []any{"node", ".milo-evaluation/" + id + ".mjs"})
		}
		probes = append(probes, fixed)
	}
	if probes == nil {
		probes = []any{}
	}
	run := func(status string) *jsjson.Object {
		var exit any
		switch status {
		case "passed":
			exit = 0
		case "failed":
			exit = 1
		}
		output := ""
		if status == "failed" {
			output = probe.output
			if output == "" {
				output = "expected the corrected wording"
			}
		}
		return jsjson.Obj("status", status, "exitCode", exit, "output", output)
	}
	value.Set("probes", probes)
	value.Set("receipts", mapped(probes, func(item any) any {
		return jsjson.Obj("scenarioId", str(item, "scenarioId"), "digest", digest(evidencePayload(item)),
			"base", run(probe.base), "candidate", run(probe.candidate))
	}))
	return value
}

// receiptRun is a probe run of an overridden outcome, its failure printing what failed where.
func receiptRun(status, scenarioID, side, prefix string) *jsjson.Object {
	exit, output := 0, ""
	if status != "passed" {
		exit, output = 1, fmt.Sprintf("%s%s failed on the %s", prefix, scenarioID, side)
	}
	return jsjson.Obj("status", status, "exitCode", exit, "output", output)
}
