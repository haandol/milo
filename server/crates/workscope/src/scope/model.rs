use std::collections::{HashMap, HashSet};

use cruntime::RuntimeSnapshot;
use cstore::{
    BoundedContext, BusinessHandoff, BusinessModel, BusinessRule, BusinessStep, Evidence, Ontology,
    OntologyRelation, OntologyRelationKind, SStatus, SourceVerdict, WorkScope,
};

use super::evidence::Sources;
use crate::repeats::{distinct, repeats};

/// A business context, rule, step or handoff as the rules read it. A context has no responsibility context,
/// realizations or unresolved reason.
pub(super) struct Element<'a> {
    pub(super) id: &'a str,
    pub(super) context_id: Option<&'a str>,
    pub(super) evidence: &'a [Evidence],
    pub(super) realizations: &'a [Evidence],
    verdict: SourceVerdict,
    unresolved_reason: Option<&'a str>,
}

impl<'a> From<&'a BoundedContext> for Element<'a> {
    fn from(context: &'a BoundedContext) -> Element<'a> {
        Element {
            id: &context.id,
            context_id: None,
            evidence: &context.evidence,
            realizations: &[],
            verdict: context.source_verdict,
            unresolved_reason: None,
        }
    }
}

macro_rules! contract_element {
    ($($element:ty),*) => {$(
        impl<'a> From<&'a $element> for Element<'a> {
            fn from(element: &'a $element) -> Element<'a> {
                Element {
                    id: &element.id,
                    context_id: Some(&element.context_id),
                    evidence: &element.evidence,
                    realizations: &element.realizations,
                    verdict: element.source_verdict,
                    unresolved_reason: element.unresolved_reason.as_deref(),
                }
            }
        }
    )*};
}

contract_element!(BusinessRule, BusinessStep, BusinessHandoff);

/// One analysis area of a business model: how many elements it has, and the status and evidence it is claimed with.
pub(super) struct Area<'a> {
    pub(super) name: &'static str,
    elements: usize,
    status: SStatus,
    pub(super) evidence: &'a [Evidence],
}

/// A business model, or the business meaning a work scope selects.
pub(super) struct Model<'a> {
    pub(super) contexts: &'a [BoundedContext],
    pub(super) rules: &'a [BusinessRule],
    pub(super) steps: &'a [BusinessStep],
    pub(super) handoffs: &'a [BusinessHandoff],
    pub(super) coverage: [Area<'a>; 4],
}

macro_rules! model {
    ($($source:ty),*) => {$(
        impl<'a> From<&'a $source> for Model<'a> {
            fn from(source: &'a $source) -> Model<'a> {
                let area = |name, elements, status, evidence| Area { name, elements, status, evidence };
                let coverage = &source.coverage;
                Model {
                    contexts: &source.contexts,
                    rules: &source.rules,
                    steps: &source.steps,
                    handoffs: &source.handoffs,
                    coverage: [
                        area("contexts", source.contexts.len(), coverage.contexts.status, &coverage.contexts.evidence),
                        area("rules", source.rules.len(), coverage.rules.status, &coverage.rules.evidence),
                        area("flows", source.steps.len(), coverage.flows.status, &coverage.flows.evidence),
                        area("handoffs", source.handoffs.len(), coverage.handoffs.status, &coverage.handoffs.evidence),
                    ],
                }
            }
        }
    )*};
}

model!(BusinessModel, WorkScope);

impl<'a> Model<'a> {
    /// The rules, steps and handoffs, which each realize a contract.
    pub(super) fn contract_elements(&self) -> impl Iterator<Item = Element<'a>> {
        let rules = self.rules.iter().map(Element::from);
        rules.chain(self.steps.iter().map(Element::from)).chain(self.handoffs.iter().map(Element::from))
    }

    fn elements(&self) -> impl Iterator<Item = Element<'a>> {
        self.contexts.iter().map(Element::from).chain(self.contract_elements())
    }
}

/// A business term: its id and, when it names one, its context.
pub(super) struct Term<'a> {
    pub(super) id: &'a str,
    pub(super) context_id: Option<&'a str>,
}

/// Lists the concepts and relations of an ontology that cannot be reviewed as stated: a concept whose evidence is not
/// exactly in the fixed source, a relation stated more than once for the same two concepts and kind, a relation that
/// names a missing concept, or one whose evidence is not in the fixed source. Duplicate concept ids are reported once,
/// a repeated relation once per concept pair and kind.
pub fn concept_evidence_problems(ontology: &Ontology, snapshot: &RuntimeSnapshot) -> Vec<String> {
    let sources = Sources::new(&snapshot.files);
    let ids: HashSet<&str> = ontology.concepts.iter().map(|concept| concept.id.as_str()).collect();
    let mut problems = Vec::new();
    if ids.len() != ontology.concepts.len() {
        problems.push("개념 식별자가 중복됩니다.".to_owned());
    }
    for concept in &ontology.concepts {
        if !sources.valid(&concept.evidence) {
            problems.push(format!("개념의 근거를 고정 소스에서 확인해야 합니다: {}", concept.id));
        }
    }
    let mut times_stated: HashMap<String, usize> = HashMap::new();
    for relation in &ontology.relations {
        let label = format!("{} -{}-> {}", relation.from, relation.kind.as_str(), relation.to);
        let times = times_stated.entry(label.clone()).or_default();
        *times += 1;
        if *times == 2 {
            problems.push(format!("관계 식별자가 중복됩니다: {label}"));
        }
        if !ids.contains(relation.from.as_str()) || !ids.contains(relation.to.as_str()) {
            problems.push(format!("관계가 가리키는 개념이 없습니다: {label}"));
        } else if !sources.valid(&relation.evidence) {
            problems.push(format!("관계의 근거를 고정 소스에서 확인해야 합니다: {label}"));
        }
    }
    problems
}

/// The question asked when the cited code and approved documents state a business meaning differently. Unlike a meaning
/// that merely lacks evidence, no code work may settle it before the decision it asks for.
pub fn conflicting_meaning(label: &str) -> String {
    format!(
        "코드와 승인 문서가 이 업무 의미를 서로 다르게 말합니다. 어느 의미를 따를지 결정으로 확인해야 합니다: {label}"
    )
}

/// Lists what keeps an ontology's business model from being reviewed, each problem once: a missing model, missing or
/// repeated identities, evidence not exactly in the fixed source, conflicting or unconfirmed meaning, terms outside a
/// known context, a correspondence within one meaning, rules, steps and handoffs without a responsibility context or an
/// Accepted realizing contract, mismatched rules, steps, flows and handoffs, and an analysis area whose coverage is
/// unknown or contradicts its elements. Names and directory structure never fill a missing boundary or mapping.
pub fn business_model_problems(ontology: &Ontology, snapshot: &RuntimeSnapshot) -> Vec<String> {
    let Some(model) = &ontology.business_model else {
        return vec!["업무 경계·규칙·흐름·인계의 검토 범위를 확인해야 합니다.".to_owned()];
    };
    let terms: Vec<Term> = ontology
        .concepts
        .iter()
        .map(|concept| Term { id: &concept.id, context_id: concept.context_id.as_deref() })
        .collect();
    model_problems(&model.into(), &terms, &ontology.relations, &Sources::new(&snapshot.files), |_| false)
}

/// Judges a model. `pending` marks the rules, steps and handoffs whose realizing contract waits for an approved
/// decision rather than an existing one.
pub(super) fn model_problems(
    model: &Model,
    terms: &[Term],
    relations: &[OntologyRelation],
    sources: &Sources,
    pending: impl Fn(&Element) -> bool,
) -> Vec<String> {
    let contexts: HashSet<&str> = model.contexts.iter().map(|context| context.id.as_str()).collect();
    let mut problems = Vec::new();
    if contexts.is_empty() || contexts.len() != model.contexts.len() {
        problems.push("업무 경계 식별자가 없거나 중복됩니다.".to_owned());
    }
    if repeats(model.elements().map(|element| element.id)) {
        problems.push("업무 요소 식별자가 중복됩니다.".to_owned());
    }
    for element in model.elements() {
        if !sources.valid(element.evidence) || element.verdict == SourceVerdict::Unconfirmed {
            problems.push(format!("업무 의미의 근거 확인이 필요합니다: {}", element.id));
        }
        if element.verdict == SourceVerdict::Conflicting {
            problems.push(conflicting_meaning(element.id));
        }
    }
    term_problems(&contexts, terms, relations, &mut problems);
    for element in model.contract_elements() {
        if !element.context_id.is_some_and(|context| contexts.contains(context)) {
            problems.push(format!("책임 업무 경계가 없습니다: {}", element.id));
        }
        if !pending(&element) {
            problems.extend(realization_problem(&element, sources));
        }
    }
    flow_problems(model, &mut problems);
    problems.extend(
        model
            .coverage
            .iter()
            .filter(|area| !is_covered(area, sources))
            .map(|area| format!("업무 모델의 분석 범위가 미확인입니다: {}", area.name)),
    );
    distinct(problems)
}

fn term_problems(
    contexts: &HashSet<&str>,
    terms: &[Term],
    relations: &[OntologyRelation],
    problems: &mut Vec<String>,
) {
    for term in terms {
        if !term.context_id.is_some_and(|context| !context.is_empty() && contexts.contains(context)) {
            problems.push(format!("개념의 소속 업무 경계가 미확인입니다: {}", term.id));
        }
    }
    // An unknown term and one without a context both have none, so they correspond within one meaning too.
    let context_of: HashMap<&str, Option<&str>> = terms.iter().map(|term| (term.id, term.context_id)).collect();
    let context_of = |id: &str| context_of.get(id).copied().flatten();
    for relation in relations {
        if relation.kind == OntologyRelationKind::CorrespondsTo
            && context_of(&relation.from) == context_of(&relation.to)
        {
            problems.push(format!("대응 관계의 서로 다른 업무 의미를 확인해야 합니다: {}", relation.from));
        }
    }
}

/// What is wrong with the contracts that realize the element.
fn realization_problem(element: &Element, sources: &Sources) -> Option<String> {
    let id = element.id;
    let unresolved = element.unresolved_reason.filter(|reason| !reason.is_empty());
    match unresolved {
        Some(reason) if element.realizations.is_empty() => {
            Some(format!("실현할 계약을 확인해야 합니다: {id} · {reason}"))
        }
        None if element.realizations.is_empty() => Some(format!("실현할 계약 또는 미확인 이유가 없습니다: {id}")),
        None if all_accepted(element.realizations, sources) => None,
        _ => Some(format!("관련 ADR의 정확한 계약과 현재 근거를 확인해야 합니다: {id}")),
    }
}

/// Whether each citation on its own is evidence from an Accepted decision.
pub(super) fn all_accepted(evidence: &[Evidence], sources: &Sources) -> bool {
    evidence.iter().all(|citation| sources.accepted_contract(citation))
}

fn flow_problems(model: &Model, problems: &mut Vec<String>) {
    let rules = rules_by_id(model.rules);
    let steps = steps_by_id(model.steps);
    for rule in model.rules {
        if rule.step_ids.is_empty() || rule.step_ids.iter().any(|id| !steps.contains_key(id.as_str())) {
            problems.push(format!("규칙이 적용되는 업무 단계가 미확인입니다: {}", rule.id));
        }
    }
    for step in model.steps {
        let applies = |id: &String| rules.get(id.as_str()).is_some_and(|rule| rule.step_ids.contains(&step.id));
        if !step.rule_ids.iter().all(applies) {
            problems.push(format!("업무 단계와 규칙의 대응이 맞지 않습니다: {}", step.id));
        }
        let precedes =
            |id: &String| steps.get(id.as_str()).is_some_and(|earlier| earlier.process_id == step.process_id);
        if !step.predecessors.iter().all(precedes) {
            problems.push(format!("업무 흐름의 선행 단계가 맞지 않습니다: {}", step.id));
        }
    }
    for handoff in model.handoffs {
        let from = steps.get(handoff.from_step_id.as_str());
        let owned = from.is_some_and(|from| from.context_id == handoff.context_id);
        if !owned || !steps.contains_key(handoff.to_step_id.as_str()) {
            problems.push(format!("사건 인계의 책임과 대상이 미확인입니다: {}", handoff.id));
        }
    }
}

/// The rules by id, a later rule of a repeated id winning.
pub(super) fn rules_by_id(rules: &[BusinessRule]) -> HashMap<&str, &BusinessRule> {
    rules.iter().map(|rule| (rule.id.as_str(), rule)).collect()
}

/// The steps by id, a later step of a repeated id winning.
pub(super) fn steps_by_id(steps: &[BusinessStep]) -> HashMap<&str, &BusinessStep> {
    steps.iter().map(|step| (step.id.as_str(), step)).collect()
}

/// Whether the area's status is known, evidenced and fits its elements. A model always has contexts.
fn is_covered(area: &Area, sources: &Sources) -> bool {
    sources.valid(area.evidence)
        && match area.status {
            SStatus::Complete => area.elements > 0,
            SStatus::NotApplicable => area.elements == 0 && area.name != "contexts",
            SStatus::Unknown => false,
        }
}

/// Lists the affected contexts' rules, steps and handoffs whose realizing contract is missing or unresolved, as
/// `id: reason`, so a consumer cannot infer an execution grant from an adopted model.
pub fn unresolved_business_contracts(model: &BusinessModel, context_ids: &[String]) -> Vec<String> {
    let affected = |element: &Element| {
        element.context_id.is_some_and(|context| context_ids.iter().any(|affected| affected == context))
    };
    let unresolved = |element: &Element| {
        element.realizations.is_empty() || element.unresolved_reason.is_some_and(|reason| !reason.is_empty())
    };
    Model::from(model)
        .contract_elements()
        .filter(|element| affected(element) && unresolved(element))
        .map(|element| format!("{}: {}", element.id, element.unresolved_reason.unwrap_or("실현 계약 미확인")))
        .collect()
}
