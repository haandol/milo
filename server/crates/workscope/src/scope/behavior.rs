use std::collections::HashSet;

use cruntime::RuntimeSnapshot;
use cstore::{Analysis, BusinessRule, ContractDiscrepancy, Evidence, TicketReviewScenarioBehavior};

use super::evidence::Sources;
use super::model::all_accepted;
use super::statement::is_statement_alone;
use crate::repeats::{distinct, repeats};
use crate::text::is_space;

/// Lists the scenarios whose expected outcome the request changes but that are marked as preserved behavior: a
/// scenario a discrepancy names, which the bug fix restores, and one on a business rule or handoff that only the
/// request states, which the new feature or contract change creates. A preserved marking would let a probe that
/// already passes on the unchanged base count as executed evidence for them. A rule that the repository shows too is
/// behavior the request may keep. An unmarked scenario keeps no executed evidence and is no problem here.
pub fn preserved_change_problems(analysis: &Analysis) -> Vec<String> {
    let Some(scope) = &analysis.work_scope else { return Vec::new() };
    let rules = scope.rules.iter().map(|rule| (rule.id.as_str(), &rule.evidence));
    let handoffs = scope.handoffs.iter().map(|handoff| (handoff.id.as_str(), &handoff.evidence));
    let created: HashSet<&str> =
        rules.chain(handoffs).filter(|(_, evidence)| is_statement_alone(evidence)).map(|(id, _)| id).collect();
    let restored: HashSet<&str> =
        analysis.discrepancies.iter().flatten().map(|discrepancy| discrepancy.scenario_id.as_str()).collect();
    scope
        .scenarios
        .iter()
        .filter(|scenario| scenario.behavior == Some(TicketReviewScenarioBehavior::Preserved))
        .filter(|scenario| {
            restored.contains(scenario.id.as_str())
                || scenario.rule_ids.iter().chain(&scenario.handoff_ids).any(|id| created.contains(id.as_str()))
        })
        .map(|scenario| {
            format!(
                "복구하거나 새로 만드는 동작을 유지되는 동작으로 표시한 시나리오입니다. 바뀌는 동작으로 표시해야 합니다: {}",
                scenario.id
            )
        })
        .collect()
}

/// Lists what keeps an analysis from establishing a bug. Ticket labels and small plans do not establish one: each
/// discrepancy must name a scenario of the scope and its distinct owned rules, expect the scenario's outcome while
/// observing a different one, cite the rules' Accepted realizing contracts, and cite affected code outside them that
/// shows the observed behavior.
pub fn bug_discrepancy_problems(analysis: &Analysis, snapshot: &RuntimeSnapshot) -> Vec<String> {
    let discrepancies = analysis.discrepancies.as_deref().unwrap_or_default();
    if discrepancies.is_empty() {
        return vec!["채택된 계약과 실제 동작의 차이에 대한 근거가 없습니다.".to_owned()];
    }
    let sources = Sources::new(&snapshot.files);
    let unproven = discrepancies.iter().filter(|discrepancy| {
        !names_owned_rules(discrepancy, analysis)
            || !cites_contract(discrepancy, analysis, &sources)
            || !shows_behavior(discrepancy, analysis, &sources)
    });
    distinct(unproven.map(|discrepancy| {
        format!("계약과 실제 동작의 차이 및 복구 시나리오를 확인해야 합니다: {}", discrepancy.scenario_id)
    }))
}

/// The scope's rules the discrepancy names.
fn named_rules<'a>(
    discrepancy: &'a ContractDiscrepancy,
    analysis: &'a Analysis,
) -> impl Iterator<Item = &'a BusinessRule> {
    let rules = analysis.work_scope.iter().flat_map(|scope| &scope.rules);
    rules.filter(|rule| discrepancy.rule_ids.contains(&rule.id))
}

/// Whether the discrepancy names a scenario and distinct rules of it that the scope has, and states an outcome other
/// than the scenario's as the actual one.
fn names_owned_rules(discrepancy: &ContractDiscrepancy, analysis: &Analysis) -> bool {
    let mut scenarios = analysis.work_scope.iter().flat_map(|scope| &scope.scenarios);
    let Some(scenario) = scenarios.find(|scenario| scenario.id == discrepancy.scenario_id) else { return false };
    let rule_ids = &discrepancy.rule_ids;
    !rule_ids.is_empty()
        && !repeats(rule_ids)
        && named_rules(discrepancy, analysis).count() == rule_ids.len()
        && rule_ids.iter().all(|id| scenario.rule_ids.contains(id))
        && discrepancy.expected == scenario.expected_outcome
        && discrepancy.expected.trim_matches(is_space) != discrepancy.actual.trim_matches(is_space)
}

/// Whether the discrepancy cites Accepted contracts only, every contract its rules realize among them.
fn cites_contract(discrepancy: &ContractDiscrepancy, analysis: &Analysis, sources: &Sources) -> bool {
    sources.valid(&discrepancy.contract)
        && all_accepted(&discrepancy.contract, sources)
        && named_rules(discrepancy, analysis).all(|rule| {
            !rule.realizations.is_empty() && includes_evidence(&discrepancy.contract, &rule.realizations)
        })
}

/// Whether the discrepancy cites affected code, no contract, that quotes the actual behavior.
fn shows_behavior(discrepancy: &ContractDiscrepancy, analysis: &Analysis, sources: &Sources) -> bool {
    sources.valid(&discrepancy.evidence)
        && discrepancy.evidence.iter().any(|citation| {
            analysis.affected_paths.contains(&citation.path)
                && !sources.accepted_contract(citation)
                && citation.quote.contains(&discrepancy.actual)
        })
}

/// Whether `actual` cites every citation of `required`.
pub(super) fn includes_evidence(actual: &[Evidence], required: &[Evidence]) -> bool {
    required.iter().all(|citation| actual.contains(citation))
}
