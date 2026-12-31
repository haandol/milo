use cstore::{Evidence, WorkScope};
use domain::REQUEST_STATEMENT_PATH;

/// Whether the evidence cites the fixed request text.
pub(super) fn cites_statement(evidence: &[Evidence]) -> bool {
    evidence.iter().any(|citation| citation.path == REQUEST_STATEMENT_PATH)
}

/// Whether the evidence is the fixed request text alone, with nothing of the repository beside it.
pub(super) fn is_statement_alone(evidence: &[Evidence]) -> bool {
    !evidence.is_empty() && evidence.iter().all(|citation| citation.path == REQUEST_STATEMENT_PATH)
}

/// The business boundaries the request proposes: contexts evidenced by the fixed request text. A proposed boundary
/// becomes work scope only through a confirmed decision that contains it; it never changes the adopted model.
pub fn proposed_context_ids(scope: Option<&WorkScope>) -> Vec<String> {
    let contexts = scope.iter().flat_map(|scope| &scope.contexts);
    contexts.filter(|context| cites_statement(&context.evidence)).map(|context| context.id.clone()).collect()
}

/// The business elements that cite the fixed request text as their business statement: contexts, rules, steps, handoffs
/// and scenarios, in that order.
pub fn stated_element_ids(scope: Option<&WorkScope>) -> Vec<String> {
    let Some(scope) = scope else { return Vec::new() };
    let contexts = scope.contexts.iter().map(|context| (&context.id, &context.evidence));
    let rules = scope.rules.iter().map(|rule| (&rule.id, &rule.evidence));
    let steps = scope.steps.iter().map(|step| (&step.id, &step.evidence));
    let handoffs = scope.handoffs.iter().map(|handoff| (&handoff.id, &handoff.evidence));
    let scenarios = scope.scenarios.iter().map(|scenario| (&scenario.id, &scenario.evidence));
    let elements = contexts.chain(rules).chain(steps).chain(handoffs).chain(scenarios);
    elements.filter(|(_, evidence)| cites_statement(evidence)).map(|(id, _)| id.clone()).collect()
}
