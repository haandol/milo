package reviewdomain

import (
	"slices"
	"strings"

	"github.com/haandol/milo/server/internal/contract/runtime"
	cstore "github.com/haandol/milo/server/internal/contract/store"
	"github.com/haandol/milo/server/internal/domain"
	"github.com/haandol/milo/server/internal/domain/reviewtier"
	"github.com/haandol/milo/server/internal/domain/workscope"
	"github.com/haandol/milo/server/internal/js"
)

// FactInput is what the control service fixed for one judgment; every value comes from canonical state or
// the provider.
type FactInput struct {
	Remote cstore.RemotePull `json:"remote"`
	// Base is the fixed base commit the pull request targets.
	Base SourceSnapshot `json:"base"`
	// Head is the pull request's head commit.
	Head   SourceSnapshot     `json:"head"`
	Rubric *cstore.TierRubric `json:"rubric"`
	// HarnessPaths are the harness files the adopted baseline prepared; they are execution instructions.
	HarnessPaths []string `json:"harnessPaths"`
	// Ontology is the adopted business model of the base (its concepts and business model are read); nil when
	// the ontology is off or nothing is adopted for it.
	Ontology *cstore.Ontology `json:"ontology"`
	// WorkScope is the request's fixed analysis scope, mapping paths to the boundaries the approved revision
	// changes.
	WorkScope *cstore.WorkScope         `json:"workScope"`
	Behaviors cstore.TierFactsBehaviors `json:"behaviors"`
	Checks    []cstore.DevelopmentCheck `json:"checks"`
	// RequiredCi are the required external CI check names.
	RequiredCi []string `json:"requiredCi"`
	// Similar are the locations the review cited as the existing code the change follows.
	Similar []cstore.SimilarLocation `json:"similar"`
	// WeakeningEvidence is the evidence the review cites that the change does not weaken; it counts only where
	// base or head holds it.
	WeakeningEvidence []cstore.Evidence `json:"weakeningEvidence"`
	// Defects are the review's suspected defects, whose pre-existing claims the facts confirm or not.
	Defects       []cstore.ReviewDefect `json:"defects,omitzero"`
	OntologyReady bool                  `json:"ontologyReady"`
	// Repaired are the paths a finished CI repair round of the pull request changed.
	Repaired []string `json:"repaired,omitzero"`
	// Unread is why the base or head snapshot could not be read; the facts then treat the diff as incomplete.
	Unread *string `json:"unread,omitzero"`
}

var (
	packageJSON = js.MustRegexp(`(^|\/)package\.json$`, "")
	addedPin    = js.MustRegexp(`^\+Subproject commit [0-9a-f]{40,64}(-dirty)?$`, "")
	removedPin  = js.MustRegexp(`^\-Subproject commit [0-9a-f]{40,64}(-dirty)?$`, "")
)

// factConcept is an adopted or scoped business term as the boundary facts read it.
type factConcept struct {
	context       string
	evidence      []cstore.Evidence
	importance    cstore.Importance
	sourceVerdict cstore.SourceVerdict
}

// ReviewFacts are the control service's own findings for one pull request, established from the actual diff
// against the fixed base and head: fixed-category and rubric locations, new external dependencies (declared,
// or brought in by code without a declaration), new package or service paths, business boundaries and their
// importance, the verification of locations the review cited, the request's changed behaviors, deterministic
// and presumed weakening signals, and whether the review's evidence that nothing weakens is at the fixed base
// or head. A review claim never adds to or removes from these findings; it is combined with them only in the
// tier synthesis. read parses the pipelines and factory definitions the change touches.
func ReviewFacts(input *FactInput, read Readers) cstore.TierFacts {
	remote, base, head, rubric := &input.Remote, &input.Base, &input.Head, input.Rubric
	files := remote.Files
	unread := input.Unread != nil && *input.Unread != ""
	complete := !unread && remote.Complete && base.Complete && head.Complete && base.SHA == remote.BaseSHA &&
		head.SHA == remote.HeadSHA && len(files) > 0 &&
		!slices.ContainsFunc(files, func(file cstore.DiffFile) bool { return file.Kind == cstore.KindUnknown })
	changed := newOrderedSet()
	for _, file := range files {
		changed.add(file.Path)
		if file.PreviousPath != nil && *file.PreviousPath != "" {
			changed.add(*file.PreviousPath)
		}
	}
	paths := changed.list()

	var categories []cstore.FixedCategory
	fixed := map[cstore.FixedCategory]*orderedSet{}
	mark := func(category cstore.FixedCategory, path string) {
		if fixed[category] == nil {
			fixed[category] = newOrderedSet()
			categories = append(categories, category)
		}
		fixed[category].add(path)
	}
	for _, path := range paths {
		for _, category := range reviewtier.BuiltInFixedCategories(path) {
			mark(category, path)
		}
		if rubric != nil {
			for _, category := range reviewtier.FixedCategories {
				if matchesAny(path, fixedPaths(&rubric.FixedPaths, category)) {
					mark(category, path)
				}
			}
		}
		if slices.Contains(input.HarnessPaths, path) {
			mark(cstore.Instructions, path)
		}
	}
	extraHigh := []cstore.TierFactsExtraHigh{}
	if rubric != nil {
		for _, item := range rubric.ExtraHigh {
			matched := []string{}
			for _, path := range paths {
				if matchesAny(path, item.Paths) {
					matched = append(matched, path)
				}
			}
			if len(matched) > 0 {
				extraHigh = append(extraHigh, cstore.TierFactsExtraHigh{Name: item.Name, Paths: matched})
			}
		}
	}

	added := newOrderedSet()
	unknownManifests := newOrderedSet()
	changedManifestDirs := map[string]bool{}
	included := IncludedDeclarations([]SourceSnapshot{*base, *head})
	for i := range files {
		file := &files[i]
		// A submodule the change adds, and a line added to the submodule declarations, may bring in any
		// repository's code: either is an unconfirmed dependency. A submodule moved to another commit is not new.
		submodule := func(snapshot *SourceSnapshot) bool {
			return slices.ContainsFunc(snapshot.Files, func(item SourceFile) bool {
				return item.Path == file.Path && item.Kind == runtime.Submodule
			})
		}
		pointer := func(pin *js.Regexp) bool {
			return file.Patch != nil && slices.ContainsFunc(strings.Split(*file.Patch, "\n"), pin.Test)
		}
		if IsSubmoduleDeclaration(file.Path) {
			if file.Additions > 0 || (Has(head, file.Path) && Text(head, file.Path) == nil) {
				unknownManifests.add(file.Path)
			}
			continue
		}
		if (submodule(head) || pointer(addedPin)) && !submodule(base) && !pointer(removedPin) {
			unknownManifests.add(file.Path)
			continue
		}
		if !IsManifest(file.Path, included) {
			// Code that brings in external code by itself declares a dependency no manifest records.
			if BringsExternalCode(file, base, head) {
				unknownManifests.add(file.Path)
			}
			continue
		}
		changedManifestDirs[Directory(file.Path)] = true
		before := Text(base, file.Path)
		after := Text(head, file.Path)
		// A declaration file the base or head holds but that cannot be read never declares nothing new.
		if (Has(head, file.Path) && after == nil) || (Has(base, file.Path) && before == nil) {
			unknownManifests.add(file.Path)
			continue
		}
		if !IsCompared(file.Path, included) {
			// These formats are not compared declaration by declaration: an added line may be a dependency.
			if file.Additions > 0 {
				unknownManifests.add(file.Path)
			}
			continue
		}
		requirements := IsRequirements(file.Path, included)
		declaredBy := func(content *string) (Declared, bool) {
			if content == nil {
				return Declared{Names: map[string]bool{}, Sources: map[string]bool{}}, true
			}
			return DeclaredIn(file.Path, *content, requirements)
		}
		previous, readPrevious := declaredBy(before)
		next, readNext := declaredBy(after)
		// A manifest that cannot be parsed, or that gains a source other than a registry name, is unconfirmed.
		if !readPrevious || !readNext {
			unknownManifests.add(file.Path)
			continue
		}
		for _, dependency := range next.Order {
			if !previous.Names[dependency] {
				added.add(dependency)
			}
		}
		for source := range next.Sources {
			if !previous.Sources[source] {
				unknownManifests.add(file.Path)
				break
			}
		}
	}
	for _, file := range files {
		if IsLockfile(file.Path) && !changedManifestDirs[Directory(file.Path)] {
			unknownManifests.add(file.Path)
		}
	}

	newPaths := newOrderedSet()
	headUnit := PackageUnits(head)
	for _, file := range files {
		if Has(base, file.Path) || !Has(head, file.Path) {
			continue
		}
		unit, _ := headUnit(file.Path)
		if unit != "" && !slices.ContainsFunc(base.Files, func(item SourceFile) bool {
			return strings.HasPrefix(item.Path, unit+"/")
		}) {
			newPaths.add(unit)
		}
	}

	boundaryOf := NewBoundaryIndex(input.Ontology, input.WorkScope)
	contexts := newOrderedSet()
	rules := newOrderedSet()
	unmapped := []string{}
	for _, file := range files {
		found := boundaryOf(file.Path)
		if len(found.Contexts.items) == 0 {
			unmapped = append(unmapped, file.Path)
		}
		contexts.addAll(found.Contexts.items)
		rules.addAll(found.Rules.items)
	}
	// The touched elements are the terms of every touched boundary and the terms citing a changed file.
	touches := func(concept factConcept) bool {
		return concept.context != "" && contexts.has[concept.context] ||
			slices.ContainsFunc(concept.evidence, func(item cstore.Evidence) bool { return changed.has[item.Path] })
	}
	var adopted, all []factConcept
	if input.Ontology != nil {
		for _, concept := range input.Ontology.Concepts {
			context := ""
			if concept.ContextID != nil {
				context = *concept.ContextID
			}
			adopted = append(adopted, factConcept{context, concept.Evidence, concept.Importance, concept.SourceVerdict})
		}
	}
	all = append(all, adopted...)
	if input.WorkScope != nil {
		for _, concept := range input.WorkScope.Concepts {
			all = append(all, factConcept{concept.ContextID, concept.Evidence, concept.Importance, concept.SourceVerdict})
		}
	}
	var concepts []factConcept
	for _, concept := range all {
		if touches(concept) {
			concepts = append(concepts, concept)
		}
	}
	// An adopted term of a touched element that states no importance, or whose source is conflicting or
	// unconfirmed, leaves the meaning unconfirmed whatever file it cites: no review claim establishes it.
	unconfirmed := slices.ContainsFunc(adopted, func(concept factConcept) bool {
		return touches(concept) && (concept.importance == cstore.ImportanceUnknown ||
			concept.sourceVerdict == cstore.Conflicting || concept.sourceVerdict == cstore.SourceVerdictUnconfirmed)
	})
	importance := cstore.ImportanceLow
	if unconfirmed || len(concepts) == 0 || slices.ContainsFunc(concepts, func(concept factConcept) bool {
		return concept.importance == cstore.ImportanceUnknown
	}) {
		importance = cstore.ImportanceUnknown
	} else {
		for _, concept := range concepts {
			if ImportanceRank[concept.importance] > ImportanceRank[importance] {
				importance = concept.importance
			}
		}
	}

	similar := SimilarCitations(input, boundaryOf)

	weakening := cstore.TierFactsWeakening{
		DeletedTests: []string{}, RemovedAssertions: []string{}, ChangedAssertions: []string{},
		RemovedChecks: []string{}, RepairedChecks: []string{},
	}
	repaired := map[string]bool{}
	for _, path := range input.Repaired {
		repaired[path] = true
	}
	for i := range files {
		file := &files[i]
		deleted := Has(base, file.Path) && !Has(head, file.Path)
		// Test code inside a file no test path names counts as a test: Rust and Zig unit tests, doctests,
		// in-source and marked test functions, inline snapshots.
		movedOut := file.PreviousPath != nil && *file.PreviousPath != "" && domain.IsTestPath(*file.PreviousPath)
		testPath := domain.IsTestPath(file.Path) || movedOut
		inSource := TestCodeUnchanged
		if !testPath {
			inSource = TestCodeChangeOf(file, base, head)
		}
		manifest := packageJSON.Test(file.Path)
		// A CI repair round's own change to a CI definition, a check script or a test is never cleared by a
		// review; a manifest counts when its scripts changed.
		if repaired[file.Path] {
			scriptsChanged := false
			if manifest {
				before, _ := ScriptsText(Text(base, file.Path))
				after, read := ScriptsText(headText(head, file.Path))
				if !read {
					after = "\u0000"
				}
				scriptsChanged = before != after
			}
			if domain.IsTestPath(file.Path) || inSource != TestCodeUnchanged ||
				(domain.IsCheckConfigurationPath(file.Path) && (!manifest || scriptsChanged)) {
				weakening.RepairedChecks = append(weakening.RepairedChecks, file.Path)
			}
		}
		// A test moved out of the test paths no longer runs as one: it counts as deleted.
		switch {
		case !domain.IsTestPath(file.Path) && movedOut:
			weakening.DeletedTests = append(weakening.DeletedTests, *file.PreviousPath)
		case domain.IsTestPath(file.Path):
			switch {
			case deleted:
				weakening.DeletedTests = append(weakening.DeletedTests, file.Path)
			case file.Patch != nil && *file.Patch != "":
				// Fewer recognised assertions is weakening. Any other deleted or rewritten line of a test is
				// presumed so until reviewed, whatever its assertion syntax: Milo cannot tell an assertion of
				// every framework from other code.
				if AssertionLines(*file.Patch, '-') > AssertionLines(*file.Patch, '+') {
					weakening.RemovedAssertions = append(weakening.RemovedAssertions, file.Path)
				} else if DeletedLines(*file.Patch) > 0 {
					weakening.ChangedAssertions = append(weakening.ChangedAssertions, file.Path)
				}
			case Has(base, file.Path):
				weakening.ChangedAssertions = append(weakening.ChangedAssertions, file.Path)
			}
		case inSource == TestCodeDeleted:
			weakening.DeletedTests = append(weakening.DeletedTests, file.Path)
		case inSource == TestCodeAssertions:
			weakening.RemovedAssertions = append(weakening.RemovedAssertions, file.Path)
		case inSource == TestCodeChanged:
			weakening.ChangedAssertions = append(weakening.ChangedAssertions, file.Path)
		}
		if manifest {
			before, _ := PackageScripts(Text(base, file.Path))
			after, read := PackageScripts(headText(head, file.Path))
			for _, script := range before {
				if read && !slices.Contains(after, script) && slices.ContainsFunc(input.Checks,
					func(check cstore.DevelopmentCheck) bool {
						return len(check.Command) > 1 && slices.Contains(check.Command[1:], script)
					}) {
					weakening.RemovedChecks = append(weakening.RemovedChecks, file.Path+" scripts."+script)
				}
			}
		}
		if file.Path == domain.FactoryPath {
			weakening.RemovedChecks = append(weakening.RemovedChecks, RemovedDefinitionGates(Text(base, file.Path),
				Text(head, file.Path), Has(head, file.Path), read.Definition)...)
		}
		if domain.IsCheckConfigurationPath(file.Path) && !manifest {
			if deleted {
				weakening.RemovedChecks = append(weakening.RemovedChecks, file.Path)
			} else {
				weakening.RemovedChecks = append(weakening.RemovedChecks, RemovedRequiredCi(file, Text(base, file.Path),
					Text(head, file.Path), input.RequiredCi, read.YAML)...)
			}
		}
	}
	// Review evidence that the change does not weaken counts only where the fixed base or head holds it.
	matched := len(input.WeakeningEvidence) > 0 && !slices.ContainsFunc(input.WeakeningEvidence,
		func(item cstore.Evidence) bool {
			cited := []cstore.Evidence{item}
			return !workscope.ValidEvidence(cited, *head) && !workscope.ValidEvidence(cited, *base)
		})
	weakening.EvidenceMatched = &matched

	// The test files the change adds that the base lacks: a code change must add one, so size bounds skip them.
	addedTests := &cstore.TierFactsAddedTests{Paths: []string{}}
	special := []cstore.TierFactsSpecial{}
	lines := 0.0
	for _, file := range files {
		lines += file.Additions + file.Deletions
		if file.Kind == cstore.PurpleText && file.PreviousPath == nil && file.Deletions == 0 && domain.IsTestPath(file.Path) &&
			!domain.IsCheckConfigurationPath(file.Path) && !Has(base, file.Path) {
			addedTests.Paths = append(addedTests.Paths, file.Path)
			addedTests.Lines += file.Additions
		}
		switch file.Kind {
		case cstore.Renamed, cstore.Binary, cstore.Generated, cstore.KindUnknown:
			special = append(special, cstore.TierFactsSpecial{Path: file.Path, Kind: file.Kind})
		}
	}
	fixedFacts := []cstore.TierFactsFixed{}
	for _, category := range categories {
		fixedFacts = append(fixedFacts, cstore.TierFactsFixed{Category: category, Paths: fixed[category].list()})
	}
	var source *cstore.TierFactsBoundariesSource
	if input.Ontology != nil {
		source = ptrTo(cstore.TierFactsBoundariesSourceOntology)
	} else if input.WorkScope != nil {
		source = ptrTo(cstore.Source)
	}
	facts := cstore.TierFacts{
		Complete:   complete,
		Lines:      lines,
		Files:      float64(len(files)),
		Paths:      paths,
		AddedTests: addedTests,
		Special:    special,
		Fixed:      fixedFacts,
		ExtraHigh:  extraHigh,
		Dependencies: cstore.TierFactsDependencies{
			Added: added.list(), Unknown: unknownManifests.list(),
		},
		NewPaths: newPaths.list(),
		Boundaries: cstore.TierFactsBoundaries{
			Contexts: contexts.list(), Rules: rules.list(), Unmapped: unmapped, Importance: importance,
			Unconfirmed: &unconfirmed, Source: source,
		},
		Similar:       similar,
		Behaviors:     input.Behaviors,
		Weakening:     weakening,
		OntologyReady: input.OntologyReady && !unconfirmed,
	}
	if unread {
		facts.Unread = input.Unread
	}
	facts.PreExistingDefects = PreExistingDefects(input.Defects, base, head)
	return facts
}

// PreExistingDefects are the positions, in the review's defects, of the ones it claims are pre-existing whose
// claim the control service confirms: the defect quotes code, and every quote is in the head's file with the
// cited digest and in the fixed base commit's file of the same path. A claim it cannot confirm, a snapshot it
// could not read included, stays the change's own defect. Nil when none is confirmed.
func PreExistingDefects(defects []cstore.ReviewDefect, base, head *SourceSnapshot) []float64 {
	var confirmed []float64
	for i, defect := range defects {
		if defect.PreExisting == nil || !*defect.PreExisting || !workscope.ValidEvidence(defect.Evidence, *head) {
			continue
		}
		held := true
		for _, item := range defect.Evidence {
			if content := Text(base, item.Path); content == nil || !strings.Contains(*content, item.Quote) {
				held = false
				break
			}
		}
		if held {
			confirmed = append(confirmed, float64(i))
		}
	}
	return confirmed
}

// headText is the head's text of path, or nil when the head no longer has the file.
func headText(head *SourceSnapshot, path string) *string {
	if !Has(head, path) {
		return nil
	}
	return Text(head, path)
}

// fixedPaths are the rubric's locations of one fixed category.
func fixedPaths(paths *cstore.TierRubricFixedPaths, category cstore.FixedCategory) []string {
	switch category {
	case cstore.Permissions:
		return paths.Permissions
	case cstore.Instructions:
		return paths.Instructions
	case cstore.Ci:
		return paths.Ci
	case cstore.FixedCategoryPolicy:
		return paths.Policy
	case cstore.Contracts:
		return paths.Contracts
	case cstore.Infrastructure:
		return paths.Infrastructure
	case cstore.FixedCategoryStorage:
		return paths.Storage
	}
	return nil
}

func ptrTo[T any](value T) *T { return &value }
