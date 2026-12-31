//! What of an input reaches the runtime. The control service builds inputs from its own records, which hold more than
//! the runtime contract defines, and the contract refuses a member it does not know. So only the members it defines are
//! sent, at every depth. Values are never changed or completed and members stay in their order, so a value the contract
//! refuses is still refused by it, and an input's digest depends on nothing left out.

use jsjson::{Object, Value};

/// A code work input as the runtime contract defines it, run, project and review evidence included.
pub fn contract_work(work: Object) -> Object {
    pruned("runtimeWorkInput", work)
}

/// A pull request review task as the runtime contract defines an `assess` input, without its kind; its `scope` stays,
/// last, for the runner's own checks.
pub fn contract_review(review: Object) -> Object {
    contract_task("assess", review)
}

/// A development-check task for a fixed head as the runtime contract defines a `check` input, without its kind; its
/// `scope` stays, last.
pub fn contract_check(check: Object) -> Object {
    contract_task("check", check)
}

/// A workspace removal's hook as the runtime contract defines it.
pub fn contract_discard_hook(hook: Object) -> Object {
    pruned("discardHook", hook)
}

/// A whole runtime input as the runtime contract defines it, by its kind (`perform`, `assess` or `check`); an input of
/// another kind, or of none, is answered unchanged.
pub fn contract_runtime_input(mut input: Object) -> Object {
    let kind = input.text("kind");
    let Some(members) = members(&kind) else { return input };
    input.retain(|name, _| members.iter().any(|member| name == *member));
    pruned("runtimeInput", input)
}

fn contract_task(kind: &str, mut task: Object) -> Object {
    let scope = task.delete("scope");
    task.set("kind", kind);
    let mut task = contract_runtime_input(task);
    task.delete("kind");
    if let Some(scope) = scope {
        task.set("scope", scope);
    }
    task
}

/// The members of each kind of runtime input. The kinds share one document, whose pruning keeps what any of them
/// defines.
fn members(kind: &str) -> Option<&'static [&'static str]> {
    Some(match kind {
        "perform" => &["kind", "work"],
        "assess" => &["kind", "snapshot", "pull", "rubric", "ontology", "request", "behaviors", "remainingMs"],
        "check" => &["kind", "snapshot", "checks", "tools", "toolsTimeoutMs", "remainingMs"],
        _ => return None,
    })
}

fn pruned(document: &str, input: Object) -> Object {
    let mut value = Value::Object(input);
    cruntime::prune(document, &mut value);
    value.as_object_mut().map(std::mem::take).unwrap_or_default()
}
