use cstore::BusinessScenario;

/// Whether later scenarios keep every required one: for each required scenario one with the same id, success condition,
/// input and expected outcome, the same behavior marking when the required one is marked, and every rule, handoff and
/// check reference the required one names. Later iterations may add scenarios, references and a marking; the original
/// observable criteria cannot disappear or shrink.
pub fn scenarios_preserved(required: &[BusinessScenario], actual: &[BusinessScenario]) -> bool {
    required.iter().all(|old| actual.iter().any(|next| keeps(old, next)))
}

fn keeps(old: &BusinessScenario, next: &BusinessScenario) -> bool {
    let all_in = |ids: &[String], kept: &[String]| ids.iter().all(|id| kept.contains(id));
    next.id == old.id
        && next.criterion == old.criterion
        && next.input == old.input
        && next.expected_outcome == old.expected_outcome
        && (old.behavior.is_none() || next.behavior == old.behavior)
        && all_in(&old.rule_ids, &next.rule_ids)
        && all_in(&old.handoff_ids, &next.handoff_ids)
        && all_in(&old.check_refs, &next.check_refs)
}
