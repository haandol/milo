package factory

import (
	"math"
	"slices"
	"strconv"
	"strings"

	cstore "github.com/haandol/milo/server/internal/contract/store"
	"github.com/haandol/milo/server/internal/domain"
	"github.com/haandol/milo/server/internal/jsjson"
)

// sectionOf is a copy of the mapping under top, to change, or nil when there is none.
func sectionOf(value *jsjson.Object, top string) *jsjson.Object {
	nested, ok := value.Get(top)
	if !ok || !isMapping(nested) {
		return nil
	}
	return spread(nested)
}

// putSection puts a changed section back. A section that removing keys left empty goes with them, so it
// inherits like an absent key rather than reading as written empty to clear the inherited settings.
func putSection(value *jsjson.Object, top string, section *jsjson.Object) {
	if section.Len() > 0 {
		value.Set(top, section)
	} else {
		value.Delete(top)
	}
}

// WithoutIgnoredKeys removes from parsed front matter the Symphony keys Milo does not take and the keys only
// the other goal takes, and names the ones that were present, in IgnoredKeys order and then the goal's.
func WithoutIgnoredKeys(value *jsjson.Object, goal cstore.FactoryGoal) (*jsjson.Object, []string) {
	copy := value.Clone()
	ignored := []string{}
	for _, key := range append(append([]string{}, IgnoredKeys...), goalIgnoredKeys[goal]...) {
		top, child, nested := strings.Cut(key, ".")
		if !copy.Has(top) {
			continue
		}
		if !nested {
			copy.Delete(top)
			ignored = append(ignored, key)
			continue
		}
		section := sectionOf(copy, top)
		if section == nil || !section.Has(child) {
			continue
		}
		section.Delete(child)
		putSection(copy, top, section)
		ignored = append(ignored, key)
	}
	return copy, ignored
}

// withoutUnknownKeys copies front matter without the keys the schema does not know, at every level, naming
// each one left out.
func withoutUnknownKeys(value any, shape []field, prefix string, unknown *[]string) *jsjson.Object {
	copy := jsjson.NewObject()
	for _, key := range ownKeys(value) {
		item := member(value, key)
		known := fieldOf(shape, key)
		if known == nil {
			*unknown = append(*unknown, prefix+key)
			continue
		}
		inner, items, entries := known.shapeOf(), known.itemShapeOf(), known.entryShapeOf()
		list, isList := item.([]any)
		_, isObject := item.(*jsjson.Object)
		switch {
		case inner != nil && isMapping(item) && len(ownKeys(item)) > 0:
			putSection(copy, key, withoutUnknownKeys(item, inner, prefix+key+".", unknown))
		case entries != nil && isObject:
			// A record's keys are its own names; within each object value the shape's keys are known.
			record := jsjson.NewObject()
			for _, name := range ownKeys(item) {
				entry := member(item, name)
				if _, object := entry.(*jsjson.Object); object {
					entry = withoutUnknownKeys(entry, entries, prefix+key+"."+name+".", unknown)
				}
				record.Set(name, entry)
			}
			copy.Set(key, record)
		case items != nil && isList:
			entries := make([]any, len(list))
			for i, entry := range list {
				if isMapping(entry) {
					entries[i] = withoutUnknownKeys(entry, items, prefix+key+"."+strconv.Itoa(i)+".", unknown)
				} else {
					entries[i] = entry
				}
			}
			copy.Set(key, entries)
		default:
			copy.Set(key, item)
		}
	}
	return copy
}

// validByState removes each per-state concurrency entry Symphony ignores (a state that is no state name, a
// limit that is no positive integer) and moves a limit past the service cap to it. A map left with no entry
// goes, so the per-state limits are the installation's.
func validByState(value *jsjson.Object, ignored *[]string, adjusted *[]cstore.FactoryAdjustment) {
	agent := sectionOf(value, "agent")
	if agent == nil {
		return
	}
	limits, _ := agent.Get(byState)
	if !isMapping(limits) || len(ownKeys(limits)) == 0 {
		return
	}
	kept := jsjson.NewObject()
	state := stateName()
	for _, name := range ownKeys(limits) {
		key := "agent." + byState + "." + name
		number, whole := isInteger(integerOf(member(limits, name)))
		checked := &payload{value: name}
		state.run(checked)
		if len(checked.issues) > 0 || !whole || number <= 0 {
			*ignored = append(*ignored, key)
			continue
		}
		if number > MaxConcurrency {
			*adjusted = append(*adjusted, cstore.FactoryAdjustment{Key: key, Value: MaxConcurrency})
		}
		kept.Set(name, math.Min(number, MaxConcurrency))
	}
	if kept.Len() > 0 {
		agent.Set(byState, kept)
	} else {
		agent.Delete(byState)
	}
	putSection(value, "agent", agent)
}

// checkKinds are the kinds a check may declare (Milo's own key, not Symphony's).
var checkKinds = domain.CheckKindNames()

// validCheckKinds removes a check's kind that names none of checkKinds and names it in ignored, so the check
// reads as declaring no kind: other. A kind never changes how a check runs or is judged.
func validCheckKinds(value *jsjson.Object, ignored *[]string) {
	raw, ok := value.Get("checks")
	list, isList := raw.([]any)
	if !ok || !isList {
		return
	}
	entries := make([]any, len(list))
	changed := false
	for i, entry := range list {
		entries[i] = entry
		check, isCheck := entry.(*jsjson.Object)
		if !isCheck || !check.Has("kind") {
			continue
		}
		kind, _ := check.Get("kind")
		if text, isText := kind.(string); isText && slices.Contains(checkKinds, text) {
			continue
		}
		kept := check.Clone()
		kept.Delete("kind")
		entries[i] = kept
		changed = true
		*ignored = append(*ignored, "checks."+strconv.Itoa(i)+".kind")
	}
	if changed {
		value.Set("checks", entries)
	}
}

// withinRanges moves each Symphony integer setting that Symphony takes but Milo's range does not to the
// nearest bound. A stall time of 0 or less turns quiet-time stall judgement off, as in Symphony, and reads as 0.
// A value Symphony refuses (not an integer, or not positive) is left for validation to reject.
func withinRanges(value *jsjson.Object, adjusted *[]cstore.FactoryAdjustment) {
	for _, r := range symphonyRanges {
		top, child, _ := strings.Cut(r.key, ".")
		section := sectionOf(value, top)
		if section == nil {
			continue
		}
		raw, ok := section.Get(child)
		if !ok {
			continue
		}
		number, whole := isInteger(integerOf(raw))
		if !whole {
			continue
		}
		switch {
		case r.key == "codex.stall_timeout_ms" && number <= 0:
			section.Set(child, 0.0)
		case number > 0 && (number < float64(r.bounds.Min) || number > float64(r.bounds.Max)):
			bound := math.Min(math.Max(number, float64(r.bounds.Min)), float64(r.bounds.Max))
			section.Set(child, bound)
			*adjusted = append(*adjusted, cstore.FactoryAdjustment{Key: r.key, Value: bound})
		default:
			continue
		}
		value.Set(top, section)
	}
}

// Readable is parsed front matter as Milo validates it, read the way Symphony reads a workflow file: the
// Symphony keys Milo does not take and every key it does not know are removed with no effect and named in
// Ignored, and so are a per-state concurrency entry Symphony ignores and a check kind naming none of Milo's
// kinds (the check then reads as other); a Symphony number Milo's range does not
// take is moved to the nearest bound and named with that bound in Adjusted. At most 50 of each are named,
// each key cut to 200 code points.
type Readable struct {
	Value    *jsjson.Object
	Ignored  []string
	Adjusted []cstore.FactoryAdjustment
}

// ReadableDefinition reads parsed front matter (a mapping) for a goal; see Readable.
func ReadableDefinition(value any, goal cstore.FactoryGoal) Readable {
	taken, ignored := WithoutIgnoredKeys(spread(value), goal)
	known := withoutUnknownKeys(taken, definitionSchema.shapeOf(), "", &ignored)
	adjusted := []cstore.FactoryAdjustment{}
	validByState(known, &ignored, &adjusted)
	validCheckKinds(known, &ignored)
	withinRanges(known, &adjusted)
	if len(ignored) > reportedMax {
		ignored = ignored[:reportedMax]
	}
	for i := range ignored {
		ignored[i] = prefixCodePoints(ignored[i], reportedKeyMax)
	}
	if len(adjusted) > reportedMax {
		adjusted = adjusted[:reportedMax]
	}
	for i := range adjusted {
		adjusted[i].Key = prefixCodePoints(adjusted[i].Key, reportedKeyMax)
	}
	return Readable{Value: known, Ignored: ignored, Adjusted: adjusted}
}
