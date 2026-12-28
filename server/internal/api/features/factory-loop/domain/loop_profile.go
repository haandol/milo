package factoryloopdomain

import (
	"slices"

	"github.com/haandol/milo/server/internal/domain"
	"github.com/haandol/milo/server/internal/jsjson"
)

// FactoryLoopProfile is the profile a run of the factory loop works under, as a record keeps it: the product's
// active profile as stored, whose registered checks every improvement build still runs and whose definition the
// benchmark compares, with the factory loop's allowance, added checks (those whose names the product's checks
// lack, required wherever the product workflow's change work requires its own), turn and retry limits, workspace
// hooks over the product's (see loopHooks), language tools (the product's when the loop names none) and work
// template. settings is the active factory loop definition as stored, or the default settings. Neither is changed.
func FactoryLoopProfile(product, settings *jsjson.Object) *jsjson.Object {
	names := map[any]bool{}
	own := listOf(product, "checks")
	for _, check := range own {
		names[memberOf(check, "name")] = true
	}
	var added []any
	for _, check := range listOf(settings, "checks") {
		if !names[memberOf(check, "name")] {
			added = append(added, check)
		}
	}
	profile := product.Clone()
	if workflow, ok := product.Object("workflow"); ok {
		steps := []any{}
		for _, value := range listOf(workflow, "steps") {
			step, ok := value.(*jsjson.Object)
			if ok && memberOf(step, "stage") == "change" && slices.Contains(listOf(step, "outputs"), any("change_candidate")) {
				value = step.Clone().Set("requiredChecks", slices.Concat(listOf(step, "requiredChecks"), added))
			}
			steps = append(steps, value)
		}
		profile.Set("workflow", workflow.Clone().Set("steps", steps))
	}
	instructions := memberOf(settings, "instructions")
	if !jsjson.Truthy(instructions) {
		instructions = DefaultFactoryLoopInstructions
	}
	checks := slices.Concat(own, added)
	if checks == nil {
		checks = []any{}
	}
	// The improvement build runs the product's registered checks, so it is prepared as the product's work is:
	// each workspace hook and the language tools the factory loop definition leaves out are the product's.
	factory := jsjson.NewObject()
	if stored, ok := product.Object("factory"); ok {
		factory = stored.Clone()
	}
	tools := memberOf(settings, "tools")
	if absentValue(tools) {
		tools = memberOf(factory, "tools")
	}
	factory.Set("agent", memberOf(settings, "agent")).
		Set("hooks", loopHooks(memberOf(factory, "hooks"), memberOf(settings, "hooks"))).Set("tools", tools)
	return profile.Set("limits", memberOf(settings, "limits")).Set("checks", checks).Set("harnessInstructions", instructions).
		Set("instructionsTemplate", true).Set("factory", factory)
}

// loopHooks are the workspace hooks of the factory loop's work: the loop's own over the product's, key by key. A
// definition that states the default hook time limit is one that states none, so the product's own limit, which its
// hooks were written for, stays.
func loopHooks(product, loop any) any {
	if !jsjson.Truthy(product) && !jsjson.Truthy(loop) {
		return jsjson.Undefined{}
	}
	merged := jsjson.NewObject()
	for _, source := range []any{product, loop} {
		hooks, ok := source.(*jsjson.Object)
		if !ok || hooks == nil {
			continue
		}
		for _, key := range hooks.Keys() {
			value, _ := hooks.Get(key)
			if _, undefined := value.(jsjson.Undefined); undefined {
				continue
			}
			if key == "timeoutMs" && value == any(float64(domain.FactoryHookTimeoutMS.Default)) && !absentValue(memberOf(merged, key)) {
				continue
			}
			merged.Set(key, value)
		}
	}
	return merged
}

func absentValue(value any) bool {
	_, undefined := value.(jsjson.Undefined)
	return undefined || value == nil
}

// memberOf is a member of an object as stored, undefined when value is no object or lacks it.
func memberOf(value any, key string) any {
	object, ok := value.(*jsjson.Object)
	if !ok || object == nil {
		return jsjson.Undefined{}
	}
	if member, ok := object.Get(key); ok {
		return member
	}
	return jsjson.Undefined{}
}

// listOf is a list member of an object as stored; nil when it is none.
func listOf(value any, key string) []any {
	list, _ := memberOf(value, key).([]any)
	return list
}
