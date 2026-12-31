//! The contract a decision's scope makes of the analysis, and the decision's text that states it.

use std::collections::HashSet;

use base::Result;
use cstore::{
    BoundedContext, BusinessHandoff, BusinessRule, BusinessScenario, Decision, DecisionScope, DecisionScopeOwner,
    DecisionScopeOwnerMode, Evidence, WorkScope,
};
use domain::{Code, REQUEST_STATEMENT_PATH, ensure, fail};
use jsjson::{JsStr, JsString, Object, Value, obj};
use records::Entry;

use crate::contract_json::{evidence_list, scenario_list, scope_object};
use crate::decision_basis::{cites_statement, decision_work_scope};
use crate::input::contract_value;
use crate::order::same_selection;

/// What a decision's validated scope makes binding.
#[derive(Clone, Debug, PartialEq)]
pub struct Contract {
    /// The scope, each list of its ids sorted.
    pub scope: DecisionScope,
    /// The request's title, body and source.
    pub original_request: Object,
    /// The analysed scenarios the decision must satisfy.
    pub required_scenarios: Vec<BusinessScenario>,
    /// The contracts that own its rules, steps and handoffs.
    pub owning_contracts: Vec<Evidence>,
    /// The business boundaries only the request proposes, shown in the decision's body only.
    pub proposed_contexts: Vec<BoundedContext>,
}

impl Contract {
    /// The members a decision records: scope, originalRequest, requiredScenarios and owningContracts. The proposed
    /// boundaries are only shown in its body, from which a later revision recomputes them.
    pub fn recorded(&self) -> Object {
        obj! {
            "scope" => scope_object(&self.scope),
            "originalRequest" => &self.original_request,
            "requiredScenarios" => scenario_list(&self.required_scenarios),
            "owningContracts" => evidence_list(&self.owning_contracts),
        }
    }
}

/// The contract a decision scope makes of the analysed scope of the request as stored, which is `not_ready` without
/// one. A value that is no decision scope or breaks these rules is `invalid_input`.
///
/// - An existing owner (reuse or amend) owns an analysed work unit and is no branch. A new owner or a branch states its
///   rationale and is no analysed owner, and a branch branches from one.
/// - An existing owner or a branch takes the whole responsibility of the owner's units; a new owner takes the rules it
///   names, which the analysis has.
/// - The scope names exactly, each once, those rules, the handoffs from or to their steps, the contexts of both and
///   every scenario of them, of which there is at least one.
pub fn decision_contract(request: &Object, scope: &Value) -> Result<Contract> {
    let mut scope: DecisionScope = contract_value("decisionScope", scope)?;
    let work = decision_work_scope(request)?;
    let rule_ids = responsible_rule_ids(&scope, &work).ok_or(Code::InvalidInput)?;
    let responsibility = Responsibility::of(&rule_ids, &work);
    let is_stated = names_exactly(&scope.context_ids, &responsibility.context_ids)
        && names_exactly(&scope.rule_ids, &rule_ids)
        && names_exactly(&scope.handoff_ids, &responsibility.handoff_ids)
        && names_exactly(&scope.scenario_ids, &ids(&responsibility.scenarios));
    ensure(is_stated && !responsibility.scenarios.is_empty(), Code::InvalidInput)?;
    let ids = [&mut scope.context_ids, &mut scope.rule_ids, &mut scope.handoff_ids, &mut scope.scenario_ids];
    ids.into_iter().for_each(|ids| js::sort_utf16(ids));
    Ok(Contract {
        scope,
        original_request: ["title", "body", "source"].map(|key| (key, request.member(key))).into_iter().collect(),
        owning_contracts: responsibility.owning_contracts(&work),
        proposed_contexts: responsibility.proposed_contexts(&work),
        required_scenarios: responsibility.scenarios.into_iter().cloned().collect(),
    })
}

fn is_existing(mode: DecisionScopeOwnerMode) -> bool {
    matches!(mode, DecisionScopeOwnerMode::Reuse | DecisionScopeOwnerMode::Amend)
}

/// Whether a revised scope keeps the owner: its document, question, boundary and the document it branches from. An
/// existing owner may be reused instead of amended, or amended instead of reused.
pub(crate) fn keeps_owner(before: &DecisionScopeOwner, after: &DecisionScopeOwner) -> bool {
    after.path == before.path
        && after.question == before.question
        && after.boundary == before.boundary
        && after.branch_of == before.branch_of
        && (after.mode == before.mode || (is_existing(after.mode) && is_existing(before.mode)))
}

/// The analysed rules the scope's owner answers for, each once unless a new owner repeats one; None when the owner is
/// none the analysis allows, or answers for no rule or for one it does not have.
fn responsible_rule_ids<'a>(scope: &'a DecisionScope, work: &'a WorkScope) -> Option<Vec<&'a str>> {
    let owner = &scope.owner;
    let owners: HashSet<&str> =
        work.work_units.iter().flat_map(|unit| &unit.realizations).map(|owner| owner.path.as_str()).collect();
    let is_owner = |path: &str| owners.contains(path);
    let is_new = || {
        let states_rationale =
            owner.rationale.as_deref().is_some_and(|rationale| !JsStr::new(rationale).trim().is_empty());
        states_rationale && !is_owner(&owner.path)
    };
    let owned_by = |path: &str| {
        let units = work.work_units.iter().filter(|unit| unit.realizations.iter().any(|item| item.path == path));
        unique(units.flat_map(|unit| &unit.rule_ids).map(String::as_str))
    };
    let branch_of = owner.branch_of.as_deref();
    let rule_ids: Vec<&str> = match owner.mode {
        DecisionScopeOwnerMode::Reuse | DecisionScopeOwnerMode::Amend
            if branch_of.is_none() && is_owner(&owner.path) =>
        {
            owned_by(&owner.path)
        }
        DecisionScopeOwnerMode::Branch if is_new() => owned_by(branch_of.filter(|path| is_owner(path))?),
        DecisionScopeOwnerMode::New if is_new() && branch_of.is_none() => {
            scope.rule_ids.iter().map(String::as_str).collect()
        }
        _ => return None,
    };
    let is_analysed = |id: &&str| work.rules.iter().any(|rule| rule.id == *id);
    (!rule_ids.is_empty() && rule_ids.iter().all(is_analysed)).then_some(rule_ids)
}

/// What answering for a set of analysed rules takes in.
struct Responsibility<'a> {
    rules: Vec<&'a BusinessRule>,
    step_ids: HashSet<&'a str>,
    handoffs: Vec<&'a BusinessHandoff>,
    handoff_ids: Vec<&'a str>,
    context_ids: Vec<&'a str>,
    scenarios: Vec<&'a BusinessScenario>,
}

impl<'a> Responsibility<'a> {
    fn of(rule_ids: &[&str], work: &'a WorkScope) -> Responsibility<'a> {
        let rules: Vec<&BusinessRule> =
            work.rules.iter().filter(|rule| rule_ids.contains(&rule.id.as_str())).collect();
        let step_ids: HashSet<&str> = rules.iter().flat_map(|rule| &rule.step_ids).map(String::as_str).collect();
        let handoffs: Vec<&BusinessHandoff> = work
            .handoffs
            .iter()
            .filter(|handoff| {
                step_ids.contains(handoff.from_step_id.as_str()) || step_ids.contains(handoff.to_step_id.as_str())
            })
            .collect();
        let handoff_ids: Vec<&str> = handoffs.iter().map(|handoff| handoff.id.as_str()).collect();
        let joined = handoffs.iter().flat_map(|handoff| {
            work.steps.iter().filter(|step| step.id == handoff.from_step_id || step.id == handoff.to_step_id)
        });
        let context_ids =
            rules.iter().map(|rule| rule.context_id.as_str()).chain(joined.map(|step| step.context_id.as_str()));
        let context_ids = unique(context_ids);
        let scenarios = work.scenarios.iter().filter(|scenario| {
            scenario.rule_ids.iter().any(|id| rule_ids.contains(&id.as_str()))
                || scenario.handoff_ids.iter().any(|id| handoff_ids.contains(&id.as_str()))
        });
        Responsibility { scenarios: scenarios.collect(), rules, step_ids, handoffs, handoff_ids, context_ids }
    }

    fn owning_contracts(&self, work: &WorkScope) -> Vec<Evidence> {
        let rules = self.rules.iter().flat_map(|rule| &rule.realizations);
        let steps = work.steps.iter().filter(|step| self.step_ids.contains(step.id.as_str()));
        let handoffs = self.handoffs.iter().flat_map(|handoff| &handoff.realizations);
        let mut owning: Vec<Evidence> = Vec::new();
        for reference in rules.chain(steps.flat_map(|step| &step.realizations)).chain(handoffs) {
            if !owning.contains(reference) {
                owning.push(reference.clone());
            }
        }
        owning
    }

    /// Those of the contexts only the request proposes: each is shown in full, so confirming the decision confirms it
    /// too.
    fn proposed_contexts(&self, work: &WorkScope) -> Vec<BoundedContext> {
        let is_proposed = |context: &&BoundedContext| {
            cites_statement(&context.evidence) && self.context_ids.contains(&context.id.as_str())
        };
        work.contexts.iter().filter(is_proposed).cloned().collect()
    }
}

fn ids<'a>(scenarios: &[&'a BusinessScenario]) -> Vec<&'a str> {
    scenarios.iter().map(|scenario| scenario.id.as_str()).collect()
}

fn unique<'a>(ids: impl Iterator<Item = &'a str>) -> Vec<&'a str> {
    ids.collect::<indexmap::IndexSet<&str>>().into_iter().collect()
}

/// Whether the stated ids are the expected ones, each once and in any order.
fn names_exactly(stated: &[String], expected: &[&str]) -> bool {
    let distinct: HashSet<&str> = stated.iter().map(String::as_str).collect();
    distinct.len() == stated.len()
        && stated.len() == expected.len()
        && stated.iter().all(|id| expected.contains(&id.as_str()))
}

/// Refuses a contract that silently discards criteria the decision already recorded: another original request is a
/// `conflict`; a decision without required scenarios, or a required scenario the contract lacks, states differently or
/// covers fewer rules, handoffs or checks of, is `not_ready`. Analysing again may add obligations.
pub fn assert_preserved_decision_criteria(previous: &Entry<Decision>, contract: &Contract) -> Result<()> {
    let recorded = previous.object().member("originalRequest");
    ensure(same_selection(recorded, &contract.original_request.clone().into()), Code::Conflict)?;
    let required = previous.value.required_scenarios.as_deref().unwrap_or_default();
    let is_preserved = |required: &BusinessScenario| {
        let current = contract.required_scenarios.iter().find(|current| current.id == required.id);
        current.is_some_and(|current| {
            current.criterion == required.criterion
                && current.input == required.input
                && current.expected_outcome == required.expected_outcome
                && includes(&current.rule_ids, &required.rule_ids)
                && includes(&current.handoff_ids, &required.handoff_ids)
                && includes(&current.check_refs, &required.check_refs)
        })
    };
    ensure(!required.is_empty() && required.iter().all(is_preserved), Code::NotReady)
}

fn includes(current: &[String], required: &[String]) -> bool {
    required.iter().all(|id| current.contains(id))
}

/// Separates a decision's prose from the required contract Milo appends to it.
const CONTRACT_MARKER: &str = "\n\n<!-- milo:required-contract -->\n";

/// The decision body that keeps the original request and the analysis's mandatory observation criteria: the body
/// followed by the marker and the contract's text (the original request, the proposed business boundaries and the
/// required scenarios). A body that already carries the marker is kept when what follows it is exactly that text and is
/// `invalid_input` otherwise, so supplemental prose cannot erase it.
pub fn preserve_decision_criteria(body: impl AsRef<JsStr>, contract: &Contract) -> Result<JsString> {
    let body = body.as_ref();
    let required = required_text(contract);
    let Some(at) = body.find(CONTRACT_MARKER) else {
        let mut stated = JsString::from(body);
        stated.push_str(CONTRACT_MARKER);
        stated.push_str(&required);
        return Ok(stated);
    };
    if body.slice_bytes(at + CONTRACT_MARKER.len(), body.byte_len()).well_formed() != required {
        return fail(Code::InvalidInput);
    }
    Ok(body.into())
}

fn well_formed(text: &Value) -> String {
    text.as_js().map(|text| text.well_formed().into_owned()).unwrap_or_default()
}

/// The original request, the proposed business boundaries with their request statements, and each required scenario. A
/// title or body that holds half a character states it as U+FFFD, as every reader of the decision's body sees it.
fn required_text(contract: &Contract) -> String {
    let request = &contract.original_request;
    let mut sections = vec!["## Original request".to_owned()];
    sections.extend(["title", "body"].map(|key| well_formed(request.member(key))));
    if !contract.proposed_contexts.is_empty() {
        sections.push("## Proposed business boundaries".to_owned());
    }
    for context in &contract.proposed_contexts {
        sections.push(format!("### {}: {}", context.id, context.name));
        sections.push(format!("Meaning: {}", context.meaning));
        sections.push(format!("Responsibility: {}", context.responsibility));
        let statements = context.evidence.iter().filter(|citation| citation.path == REQUEST_STATEMENT_PATH);
        sections.extend(statements.map(|citation| format!("Request statement: {}", citation.quote)));
    }
    sections.push("## Required scenarios".to_owned());
    for scenario in &contract.required_scenarios {
        sections.push(format!("### {}", scenario.id));
        sections.push(scenario.criterion.clone());
        sections.push(format!("Input: {}", scenario.input));
        sections.push(format!("Expected outcome: {}", scenario.expected_outcome));
    }
    sections.join("\n\n")
}
