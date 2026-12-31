use domain::FACTORY_HOOK_TIMEOUT_MS;
use jsjson::{Object, Value};

use crate::DEFAULT_INSTRUCTIONS;

/// The profile a run of the factory loop works under, as a record keeps it: the product's active profile as stored, whose
/// registered checks every improvement build still runs and whose definition the benchmark compares, with the loop's own
/// allowance, turn and retry limits and work template. The checks the loop adds are those whose names the product's lack,
/// required wherever the product workflow's change work requires its own.
///
/// The improvement build runs the product's registered checks, so it is prepared as the product's work is: each
/// workspace hook and the language tools the loop's definition leaves out are the product's.
///
/// `settings` is the active factory loop definition as stored, or the default settings.
pub fn loop_profile(product: &Object, settings: &Object) -> Object {
    let own = list(product, "checks");
    let is_own =
        |check: &Value| own.iter().any(|other| js::strict_equal(other.member("name"), check.member("name")));
    let added: Vec<Value> = list(settings, "checks").iter().filter(|check| !is_own(check)).cloned().collect();
    let instructions = settings.member("instructions");
    let instructions = if instructions.truthy() { instructions.clone() } else { DEFAULT_INSTRUCTIONS.into() };
    let mut profile = product.clone();
    if let Some(workflow) = profile.object_mut("workflow") {
        let steps: Vec<Value> = list(workflow, "steps").iter().map(|step| requiring(step, &added)).collect();
        workflow.set("steps", steps);
    }
    profile
        .with("limits", settings.member("limits"))
        .with("checks", [own, &added].concat())
        .with("harnessInstructions", instructions)
        .with("instructionsTemplate", true)
        .with("factory", factory_settings(product.object("factory"), settings))
}

/// The step, requiring `added` as well when it is one that makes a change.
fn requiring(step: &Value, added: &[Value]) -> Value {
    let Some(fields) = step.as_object() else { return step.clone() };
    let makes_change = list(fields, "outputs").iter().any(|output| is_text(output, "change_candidate"));
    if !makes_change || !is_text(fields.member("stage"), "change") {
        return step.clone();
    }
    fields.clone().with("requiredChecks", [list(fields, "requiredChecks"), added].concat()).into()
}

fn factory_settings(product: Option<&Object>, settings: &Object) -> Object {
    let product = product.cloned().unwrap_or_default();
    let hooks = loop_hooks(product.member("hooks"), settings.member("hooks"));
    let own_tools = settings.member("tools");
    let tools = if own_tools.is_nullish() { product.member("tools") } else { own_tools }.clone();
    product.with("agent", settings.member("agent")).with("hooks", hooks).with("tools", tools)
}

/// The workspace hooks of the loop's work: its own over the product's, key by key. A definition that states the default
/// hook time limit is one that states none, so the product's own limit, which its hooks were written for, stays.
fn loop_hooks(product: &Value, own: &Value) -> Value {
    if !product.truthy() && !own.truthy() {
        return Value::Undefined;
    }
    let mut hooks = Object::new();
    for (key, value) in [product, own].into_iter().filter_map(Value::as_object).flat_map(Object::iter) {
        let states_no_limit = key == "timeoutMs"
            && value.as_number() == Some(FACTORY_HOOK_TIMEOUT_MS.default as f64)
            && !hooks.member(key).is_nullish();
        if !value.is_undefined() && !states_no_limit {
            hooks.set(key, value);
        }
    }
    hooks.into()
}

fn is_text(value: &Value, text: &str) -> bool {
    value.as_js().is_some_and(|value| value == text)
}

/// A list member of a stored object; empty when it is none.
fn list<'a>(object: &'a Object, key: &str) -> &'a [Value] {
    object.array(key).unwrap_or_default()
}
