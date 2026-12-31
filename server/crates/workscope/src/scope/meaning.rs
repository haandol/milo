use std::collections::{HashMap, HashSet};

use cstore::{Evidence, Ontology, OntologyConcept, WorkScope, WorkScopeConcept};
use jsjson::{JsStr, Object, Value};
use serde::Serialize;

use super::model::{Element, Model};
use super::problems::MODEL_NOT_ADOPTED;
use crate::text::is_space;

/// The members a comparison of meaning leaves out at every depth.
const NO_MEANING: [&str; 4] = ["evidence", "realizations", "turtle", "coverage"];

/// The JSON value so that neither the order of an object's members nor that of a list carries meaning: members by the
/// root collation of their names, list elements by that of their JSON. Skipped members are left out at every depth.
fn canonical(value: &Value, skip: &[&str]) -> Value {
    match value {
        Value::Array(items) => {
            let items = items.iter().map(|item| canonical(item, skip));
            let mut items: Vec<(String, Value)> = items.map(|item| (item.to_json(), item)).collect();
            items.sort_by(|(a, _), (b, _)| js::locale_compare(a, b));
            items.into_iter().map(|(_, item)| item).collect()
        }
        Value::Object(object) => {
            let is_kept = |key: &JsStr| !skip.iter().any(|name| key == name);
            let mut members: Vec<(&JsStr, &Value)> = object.iter().filter(|(key, _)| is_kept(key)).collect();
            members.sort_by(|(a, _), (b, _)| js::locale_compare(a, b));
            members.into_iter().map(|(key, value)| (key, canonical(value, skip))).collect::<Object>().into()
        }
        _ => value.clone(),
    }
}

/// The contract value as canonical JSON, nothing left out.
fn canonical_value(value: &impl Serialize) -> Value {
    canonical(&contract_json(value), &[])
}

fn contract_json(value: &impl Serialize) -> Value {
    jsjson::to_value(value).expect("a contract value encodes")
}

/// Turtle with line endings unified and trailing white space and blank lines dropped. Every statement, identifier and
/// literal stays, so any change of the native model is a change of meaning.
fn canonical_turtle(turtle: &str) -> String {
    let lines =
        turtle.split(['\r', '\n']).map(|line| line.trim_end_matches(is_space)).filter(|line| !line.is_empty());
    lines.collect::<Vec<_>>().join("\n")
}

/// The business meaning a relocation must preserve exactly, as one comparable text: the concepts, relations and
/// business model with their identities, names, meanings, importance, verdicts, responsibilities, flows and mapping
/// reasons, plus the native Turtle. The order of elements and lists carries no meaning. Cited evidence and realizing
/// contracts are compared by [`same_ontology_evidence`]. Coverage is left out: in a reviewable model its status follows
/// from the element counts and its reason describes the analysis, while its citations are compared.
pub fn ontology_meaning(ontology: &Ontology) -> String {
    let model = Object::new()
        .with("concepts", contract_json(&ontology.concepts))
        .with("relations", contract_json(&ontology.relations))
        .with("businessModel", contract_json(&ontology.business_model));
    Object::new()
        .with("model", canonical(&model.into(), &NO_MEANING))
        .with("turtle", canonical_turtle(&ontology.turtle))
        .to_json()
}

/// Whether every element keeps the same cited bytes and quotations, so only file locations may differ. Each concept (by
/// id), relation (by its two concepts, kind, meaning and verdict), business context, rule, step and handoff (by area
/// and id) and coverage area is compared on its own, with evidence and realizing contracts kept apart. Moving a
/// citation from one element to another, or a contract from one rule to another, is therefore a change.
pub fn same_ontology_evidence(before: &Ontology, after: &Ontology) -> bool {
    references(before) == references(after)
}

/// The digests and quotations an element cites, in a fixed order.
type Cited<'a> = Vec<(&'a str, &'a str)>;

/// What an element is, then its evidence and its realizing contracts.
type Reference<'a> = (Vec<&'a str>, Cited<'a>, Cited<'a>);

fn cited(evidence: &[Evidence]) -> Cited<'_> {
    let mut cited: Cited =
        evidence.iter().map(|citation| (citation.digest.as_str(), citation.quote.as_str())).collect();
    cited.sort_unstable();
    cited
}

fn references(ontology: &Ontology) -> Vec<Reference<'_>> {
    let mut references: Vec<Reference> = Vec::new();
    for concept in &ontology.concepts {
        references.push((vec!["concept", &concept.id], cited(&concept.evidence), Vec::new()));
    }
    for relation in &ontology.relations {
        let verdict = relation.source_verdict.as_str();
        let identity =
            vec!["relation", &relation.from, relation.kind.as_str(), &relation.to, &relation.meaning, verdict];
        references.push((identity, cited(&relation.evidence), Vec::new()));
    }
    if let Some(model) = &ontology.business_model {
        let model = Model::from(model);
        let contexts = model.contexts.iter().map(|element| ("contexts", Element::from(element)));
        let rules = model.rules.iter().map(|element| ("rules", Element::from(element)));
        let steps = model.steps.iter().map(|element| ("steps", Element::from(element)));
        let handoffs = model.handoffs.iter().map(|element| ("handoffs", Element::from(element)));
        for (area, element) in contexts.chain(rules).chain(steps).chain(handoffs) {
            references.push((vec![area, element.id], cited(element.evidence), cited(element.realizations)));
        }
        for area in &model.coverage {
            references.push((vec!["coverage", area.name], cited(area.evidence), Vec::new()));
        }
    }
    references.sort_unstable();
    references
}

/// Lists the selected business meaning that an adopted model does not state the same way: a context, rule, step or
/// handoff whose identity, meaning, responsibility or citations differ, changed terms of the selected contexts, or a
/// handoff of a selected step that the selection lacks.
///
/// A rule, step or handoff whose evidence `proposed` holds for is a meaning change still to be confirmed through its
/// decision and is not compared, and so is a proposed context the adopted model does not have, with its terms. A
/// proposed context that reuses an adopted identity is a difference.
pub fn adopted_meaning_differences(
    scope: &WorkScope,
    adopted: &Ontology,
    proposed: impl Fn(&[Evidence]) -> bool,
) -> Vec<String> {
    let Some(model) = &adopted.business_model else { return vec![MODEL_NOT_ADOPTED.to_owned()] };
    let adopted_contexts: HashSet<&str> = model.contexts.iter().map(|context| context.id.as_str()).collect();
    let new_contexts: HashSet<&str> = scope
        .contexts
        .iter()
        .filter(|context| proposed(&context.evidence) && !adopted_contexts.contains(context.id.as_str()))
        .map(|context| context.id.as_str())
        .collect();
    let is_new = |context_id: &str| new_contexts.contains(context_id);

    let mut problems = Vec::new();
    let contexts = scope.contexts.iter().filter(|context| !is_new(&context.id));
    problems.extend(area_differences("contexts", contexts, &model.contexts, |context| &context.id));
    let rules = scope.rules.iter().filter(|rule| !proposed(&rule.evidence));
    problems.extend(area_differences("rules", rules, &model.rules, |rule| &rule.id));
    let steps = scope.steps.iter().filter(|step| !proposed(&step.evidence));
    problems.extend(area_differences("steps", steps, &model.steps, |step| &step.id));
    let handoffs = scope.handoffs.iter().filter(|handoff| !proposed(&handoff.evidence));
    problems.extend(area_differences("handoffs", handoffs, &model.handoffs, |handoff| &handoff.id));

    let selected: Vec<&WorkScopeConcept> =
        scope.concepts.iter().filter(|concept| !is_new(&concept.context_id)).collect();
    let terms: Vec<&OntologyConcept> = adopted
        .concepts
        .iter()
        .filter(|concept| {
            let context_id = concept.context_id.as_deref().unwrap_or_default();
            !is_new(context_id) && scope.contexts.iter().any(|context| context.id == context_id)
        })
        .collect();
    if canonical_value(&selected) != canonical_value(&terms) {
        problems.push("영향받는 업무 경계의 용어·중요도·근거가 채택 모델과 다릅니다.".to_owned());
    }
    let selects_step = |id: &str| scope.steps.iter().any(|step| step.id == id);
    for handoff in &model.handoffs {
        if (selects_step(&handoff.from_step_id) || selects_step(&handoff.to_step_id))
            && !scope.handoffs.iter().any(|selected| selected.id == handoff.id)
        {
            problems.push(format!("영향받는 업무 단계의 인계가 빠졌습니다: {}", handoff.id));
        }
    }
    problems
}

/// The selected elements of one area that the adopted model does not state the same way. A later adopted element of a
/// repeated id wins.
fn area_differences<'a, T: Serialize + 'a>(
    area: &str,
    selected: impl Iterator<Item = &'a T>,
    adopted: &'a [T],
    id: impl Fn(&T) -> &str,
) -> Vec<String> {
    let adopted: HashMap<&str, &T> = adopted.iter().map(|element| (id(element), element)).collect();
    selected
        .filter(|element| {
            adopted.get(id(element)).is_none_or(|adopted| canonical_value(element) != canonical_value(adopted))
        })
        .map(|element| format!("채택 업무 모델의 식별자·의미·책임·근거와 다릅니다: {area} {}", id(element)))
        .collect()
}
