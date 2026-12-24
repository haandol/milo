package reviewdomain

import (
	"strings"

	cstore "github.com/haandol/milo/server/internal/contract/store"
	"github.com/haandol/milo/server/internal/domain"
)

// orderedSet is a set of strings that keeps the order they were first added in, as a JavaScript Set does.
type orderedSet struct {
	items []string
	has   map[string]bool
}

func newOrderedSet() *orderedSet { return &orderedSet{items: []string{}, has: map[string]bool{}} }

func (s *orderedSet) add(item string) {
	if !s.has[item] {
		s.has[item] = true
		s.items = append(s.items, item)
	}
}

func (s *orderedSet) addAll(items []string) {
	for _, item := range items {
		s.add(item)
	}
}

// list is the set's items in order, never nil.
func (s *orderedSet) list() []string { return append([]string{}, s.items...) }

// PathBoundaries are the business boundaries and rules a path maps to, in the order the evidence names them.
type PathBoundaries struct {
	Contexts *orderedSet
	Rules    *orderedSet
}

// BoundaryIndex maps a repository path to the business boundaries and rules the adopted model or the
// decision scope relates it to, by their evidence and realizations, their concepts' evidence, and the allowed
// paths of the scope's work units and shared scope. ontology and scope may be nil.
type BoundaryIndex func(path string) PathBoundaries

type boundaryPattern struct {
	paths    []string
	contexts []string
	rules    []string
}

// NewBoundaryIndex maps repository paths to business boundaries and rules by adopted-model or decision-scope
// evidence only.
func NewBoundaryIndex(ontology *cstore.Ontology, scope *cstore.WorkScope) BoundaryIndex {
	exact := map[string]PathBoundaries{}
	add := func(path, context, rule string) {
		entry, ok := exact[path]
		if !ok {
			entry = PathBoundaries{Contexts: newOrderedSet(), Rules: newOrderedSet()}
			exact[path] = entry
		}
		if context != "" {
			entry.Contexts.add(context)
		}
		if rule != "" {
			entry.Rules.add(rule)
		}
	}
	type model struct {
		contexts []cstore.BoundedContext
		rules    []cstore.BusinessRule
		steps    []cstore.BusinessStep
		handoffs []cstore.BusinessHandoff
	}
	var models []model
	if ontology != nil && ontology.BusinessModel != nil {
		m := ontology.BusinessModel
		models = append(models, model{m.Contexts, m.Rules, m.Steps, m.Handoffs})
	}
	if scope != nil {
		models = append(models, model{scope.Contexts, scope.Rules, scope.Steps, scope.Handoffs})
	}
	for _, m := range models {
		for _, context := range m.contexts {
			for _, item := range context.Evidence {
				add(item.Path, context.ID, "")
			}
		}
		for _, rule := range m.rules {
			for _, item := range append(append([]cstore.Evidence{}, rule.Evidence...), rule.Realizations...) {
				add(item.Path, rule.ContextID, rule.ID)
			}
		}
		for _, step := range m.steps {
			for _, item := range append(append([]cstore.Evidence{}, step.Evidence...), step.Realizations...) {
				add(item.Path, step.ContextID, "")
			}
		}
		for _, handoff := range m.handoffs {
			for _, item := range append(append([]cstore.Evidence{}, handoff.Evidence...), handoff.Realizations...) {
				add(item.Path, handoff.ContextID, "")
			}
		}
	}
	if ontology != nil {
		for _, concept := range ontology.Concepts {
			context := ""
			if concept.ContextID != nil {
				context = *concept.ContextID
			}
			for _, item := range concept.Evidence {
				add(item.Path, context, "")
			}
		}
	}
	var patterns []boundaryPattern
	if scope != nil {
		for _, concept := range scope.Concepts {
			for _, item := range concept.Evidence {
				add(item.Path, concept.ContextID, "")
			}
		}
		for _, unit := range scope.WorkUnits {
			patterns = append(patterns, boundaryPattern{unit.AllowedPaths, []string{unit.ContextID}, unit.RuleIDS})
		}
		for _, shared := range scope.SharedScope {
			patterns = append(patterns, boundaryPattern{shared.AllowedPaths, shared.ContextIDS, shared.RuleIDS})
		}
	}
	return func(path string) PathBoundaries {
		found := PathBoundaries{Contexts: newOrderedSet(), Rules: newOrderedSet()}
		if entry, ok := exact[path]; ok {
			found.Contexts.addAll(entry.Contexts.items)
			found.Rules.addAll(entry.Rules.items)
		}
		for _, pattern := range patterns {
			for _, glob := range pattern.paths {
				if domain.MatchesPath(path, glob) {
					found.Contexts.addAll(pattern.contexts)
					found.Rules.addAll(pattern.rules)
					break
				}
			}
		}
		return found
	}
}

// BusinessBoundaries are the business boundaries an adopted model maps paths to by its evidence, and the
// paths it maps to none; without a model every path is unmapped.
func BusinessBoundaries(paths []string, ontology *cstore.Ontology) Boundaries {
	boundaryOf := NewBoundaryIndex(ontology, nil)
	found := newOrderedSet()
	unmapped := []string{}
	for _, path := range paths {
		boundaries := boundaryOf(path)
		if len(boundaries.Contexts.items) == 0 {
			unmapped = append(unmapped, path)
		}
		found.addAll(boundaries.Contexts.items)
	}
	return Boundaries{Contexts: found.list(), Unmapped: unmapped}
}

// changeUnit is one package or service unit the change touches, with the business boundaries its changed
// files map to.
type changeUnit struct {
	label string
	// unit is the package directory; "" for a unit of files outside every package.
	unit     string
	contexts *orderedSet
	verified bool
	// unchecked: only citations the control service could not read cover it.
	unchecked bool
	// undetermined: a changed file whose unit the control service could not determine; no citation verifies it.
	undetermined bool
}

// SimilarCitations verifies the review's similar-implementation citations at the fixed base, unit by unit.
// Each changed path (a renamed file's earlier path included) touches its package or service unit (the
// nearest project manifest directory or a conventional monorepo unit) or, outside every package, each
// business boundary it maps to, or itself when it maps to none. A changed path whose unit cannot be determined
// — neither snapshot holds it, or the snapshot that does was read incompletely — is an undetermined unit no
// citation verifies. A package or service unit is verified only by a citation that lies in that same unit at
// the base, so one citation never covers two packages, whatever boundary they share; a boundary unit of files
// outside every package is verified by a citation the boundary maps to. Either needs the base to hold the
// cited lines. A citation of a file the base holds but could not read, or that a base read incompletely may
// hold or place in another unit, leaves its units unchecked instead of refused.
func SimilarCitations(input *FactInput, boundaryOf BoundaryIndex) cstore.TierFactsSimilar {
	base, head := &input.Base, &input.Head
	baseUnit := PackageUnits(base)
	headUnit := PackageUnits(head)
	var order []string
	units := map[string]*changeUnit{}
	touch := func(key, label, unit string, contexts []string) {
		entry, ok := units[key]
		if !ok {
			entry = &changeUnit{
				label: label, unit: unit, contexts: newOrderedSet(),
				undetermined: strings.HasPrefix(key, "undetermined:"),
			}
			units[key] = entry
			order = append(order, key)
		}
		entry.contexts.addAll(contexts)
	}
	for i := range input.Remote.Files {
		file := &input.Remote.Files[i]
		paths := []string{file.Path}
		if file.PreviousPath != nil && *file.PreviousPath != "" {
			paths = append(paths, *file.PreviousPath)
		}
		for _, path := range paths {
			contexts := boundaryOf(path).Contexts.items
			// The head places a path it holds; the base places a deleted file and a renamed file's earlier path.
			unit, determined := "", false
			switch {
			case path == file.Path && Has(head, path):
				unit, determined = headUnit(path)
			case Has(base, path):
				unit, determined = baseUnit(path)
			}
			switch {
			case !determined:
				touch("undetermined:"+path, path, "", nil)
			case unit != "":
				touch("package:"+unit, unit, unit, contexts)
			case len(contexts) > 0:
				for _, id := range contexts {
					touch("context:"+id, "업무 경계 "+id, "", []string{id})
				}
			default:
				touch("file:"+path, path, "", nil)
			}
		}
	}
	similar := cstore.TierFactsSimilar{
		Verified:  []cstore.SimilarLocation{},
		Rejected:  []cstore.TierFactsSimilarRejected{},
		Unchecked: []cstore.TierFactsSimilarUnchecked{},
		Units:     []cstore.TierFactsSimilarUnit{},
	}
	reject := func(path, reason string) {
		similar.Rejected = append(similar.Rejected, cstore.TierFactsSimilarRejected{Path: path, Reason: reason})
	}
	uncheck := func(path, reason string, entries []*changeUnit) {
		similar.Unchecked = append(similar.Unchecked, cstore.TierFactsSimilarUnchecked{Path: path, Reason: reason})
		for _, entry := range entries {
			entry.unchecked = true
		}
	}
	for _, cited := range input.Similar {
		held := Has(base, cited.Path)
		if !held && base.Complete {
			reject(cited.Path, "기준 커밋에 없는 위치입니다.")
			continue
		}
		citedUnit, placed := baseUnit(cited.Path)
		citedContexts := boundaryOf(cited.Path).Contexts.items
		overlaps := func(entry *changeUnit) bool {
			for _, id := range citedContexts {
				if entry.contexts.has[id] {
					return true
				}
			}
			return false
		}
		if !placed {
			// A base read incompletely cannot place the cited file in a unit: it verifies none it may lie in.
			var possible []*changeUnit
			for _, key := range order {
				if entry := units[key]; !entry.undetermined && (entry.unit != "" || overlaps(entry)) {
					possible = append(possible, entry)
				}
			}
			if len(possible) == 0 {
				reject(cited.Path, "변경 파일과 다른 업무 경계·패키지의 위치입니다.")
				continue
			}
			uncheck(cited.Path, "기준 커밋을 모두 읽지 못했습니다.", possible)
			continue
		}
		var matching []*changeUnit
		for _, key := range order {
			entry := units[key]
			if entry.unit != "" && entry.unit == citedUnit || entry.unit == "" && overlaps(entry) {
				matching = append(matching, entry)
			}
		}
		if len(matching) == 0 {
			reject(cited.Path, "변경 파일과 다른 업무 경계·패키지의 위치입니다.")
			continue
		}
		content := Text(base, cited.Path)
		if content == nil {
			reason := "기준 커밋을 모두 읽지 못했습니다."
			if held {
				reason = "기준 커밋의 내용을 읽지 못했습니다."
			}
			uncheck(cited.Path, reason, matching)
			continue
		}
		if cited.StartLine > cited.EndLine || cited.EndLine > float64(strings.Count(*content, "\n")+1) {
			reject(cited.Path, "기준 커밋의 파일에 없는 행 범위입니다.")
			continue
		}
		similar.Verified = append(similar.Verified, cited)
		for _, entry := range matching {
			entry.verified = true
		}
	}
	for _, key := range order {
		entry := units[key]
		status := cstore.TierFactsSimilarUnitStatusMissing
		switch {
		case entry.undetermined:
			status = cstore.Undetermined
		case entry.verified:
			status = cstore.TierFactsSimilarUnitStatusVerified
		case entry.unchecked:
			status = cstore.Unchecked
		}
		similar.Units = append(similar.Units, cstore.TierFactsSimilarUnit{Unit: entry.label, Status: status})
	}
	return similar
}

// ImportanceRank orders the stated importances; unknown has no rank.
var ImportanceRank = map[cstore.Importance]int{cstore.ImportanceLow: 0, cstore.ImportanceMedium: 1, cstore.ImportanceHigh: 2}
