//! The analysed scope a request's decisions rest on, and the part of it their basis fixes.

use std::collections::HashSet;

use base::Result;
use cstore::{Evidence, SStatus, SourceVerdict, TierFactsBoundariesSource, WorkScope, WorkUnit};
use domain::{Code, REQUEST_STATEMENT_PATH, fail};
use jsjson::{JsStr, Object, Value, obj};

use crate::input::contract_value;
use crate::order::canonical;

/// Whether the evidence cites the request statement.
pub(crate) fn cites_statement(evidence: &[Evidence]) -> bool {
    evidence.iter().any(|citation| citation.path == REQUEST_STATEMENT_PATH)
}

/// The analysed work scope a request's decisions rest on, from the request as stored. Only a controller-validated
/// analysis supplies it: a feature or contract change without questions, of known importance, recorded with its
/// baseline revision for the request's current source revision, whose scope [`is_complete`]. Anything else, a historical
/// record included, is `not_ready`.
pub(crate) fn decision_work_scope(request: &Object) -> Result<WorkScope> {
    let scope = request
        .object("analysis")
        .filter(|analysis| is_decidable(request, analysis))
        .and_then(|analysis| contract_value::<WorkScope>("workScope", analysis.member("workScope")).ok());
    match scope.filter(is_complete) {
        Some(scope) => Ok(scope),
        None => fail(Code::NotReady),
    }
}

fn is_decidable(request: &Object, analysis: &Object) -> bool {
    let is_kind = |kind| is_text(analysis, "kind", kind);
    let is_settled = analysis.array("uncertainties").is_some_and(<[Value]>::is_empty);
    let is_current = request.object("source").is_some_and(|source| {
        js::strict_equal(analysis.member("requestSourceRevision"), source.member("revision"))
    });
    (is_kind("feature") || is_kind("contract_change"))
        && is_settled
        && !is_text(analysis, "importance", "unknown")
        && analysis.has("baselineRevision")
        && is_current
}

fn is_text(object: &Object, key: &str, text: &str) -> bool {
    object.string(key).is_some_and(|member| member == text)
}

/// Whether the scope names contexts, rules, steps, work units and scenarios, has no unknown coverage, no unconfirmed or
/// conflicting element and no element without evidence, and its every work unit has a realizing contract or owns only
/// request statements awaiting the decision.
fn is_complete(scope: &WorkScope) -> bool {
    let is_named = !scope.contexts.is_empty()
        && !scope.rules.is_empty()
        && !scope.steps.is_empty()
        && !scope.work_units.is_empty()
        && !scope.scenarios.is_empty();
    let coverage = &scope.coverage;
    let areas = [coverage.contexts.status, coverage.rules.status, coverage.flows.status, coverage.handoffs.status];
    let contexts = scope.contexts.iter().map(|item| (item.source_verdict, &item.evidence));
    let rules = scope.rules.iter().map(|item| (item.source_verdict, &item.evidence));
    let steps = scope.steps.iter().map(|item| (item.source_verdict, &item.evidence));
    let handoffs = scope.handoffs.iter().map(|item| (item.source_verdict, &item.evidence));
    let units = scope.work_units.iter().map(|item| (item.source_verdict, &item.evidence));
    let mut elements = contexts.chain(rules).chain(steps).chain(handoffs).chain(units);
    is_named
        && scope.uncertainties.is_empty()
        && !areas.contains(&SStatus::Unknown)
        && elements.all(|(verdict, evidence)| {
            !matches!(verdict, SourceVerdict::Unconfirmed | SourceVerdict::Conflicting) && !evidence.is_empty()
        })
        && scope.work_units.iter().all(|unit| !unit.realizations.is_empty() || awaits_decision(scope, unit))
}

/// Whether a work unit may lack a realizing contract: every element it owns is a request statement awaiting this
/// decision.
fn awaits_decision(scope: &WorkScope, unit: &WorkUnit) -> bool {
    let rules = scope.rules.iter().filter(|rule| unit.rule_ids.contains(&rule.id));
    let steps = scope.steps.iter().filter(|step| unit.step_ids.contains(&step.id));
    let handoffs = scope
        .handoffs
        .iter()
        .filter(|handoff| unit.handoff_ids.contains(&handoff.id) && handoff.context_id == unit.context_id);
    let mut owned = rules
        .map(|rule| (&rule.realizations, &rule.evidence))
        .chain(steps.map(|step| (&step.realizations, &step.evidence)))
        .chain(handoffs.map(|handoff| (&handoff.realizations, &handoff.evidence)))
        .peekable();
    owned.peek().is_some()
        && owned.all(|(realizations, evidence)| realizations.is_empty() && cites_statement(evidence))
}

/// The part of a request's analysed scope its decisions and work rest on, with the adopted model's relevant meaning, in
/// an order that carries no meaning; None when the scope cannot be resolved. The request and the ontology are the
/// records as stored. It is the [`DecisionBasis`](platform::DecisionBasis) rule.
///
/// It pins the relevant meaning as well as its citations, and the split the analysis proposed, so a re-analysis that
/// only splits the request changes what its decisions and work rest on. A source-based scope rests on the analysis
/// alone. An ontology-based scope needs the project's adopted, complete model of the analysed baseline and source, and
/// adds what that model says about the scope's contexts and steps.
pub fn relevant_decision_basis(request: &Object, ontology: Option<&Object>) -> Option<Value> {
    let scope = decision_work_scope(request).ok()?;
    let analysis = request.object("analysis")?;
    let meaning = match scope.basis {
        TierFactsBoundariesSource::Source => Value::Null,
        TierFactsBoundariesSource::Ontology => {
            let ontology = ontology.filter(|ontology| is_current_model(request, analysis, ontology))?;
            relevant_meaning(&scope, ontology)?.into()
        }
    };
    Some(canonical(&obj! { "analysis" => analysis_basis(analysis), "ontology" => meaning }.into()))
}

/// The analysis members decisions and work rest on.
fn analysis_basis(analysis: &Object) -> Object {
    const PINNED: [&str; 8] = [
        "kind",
        "contractChanges",
        "baselineId",
        "sourceSha",
        "requestSourceRevision",
        "affectedPaths",
        "importance",
        "evidence",
    ];
    let split = analysis.member("subtasks");
    let split = if split.is_undefined() { &Value::Null } else { split };
    PINNED
        .into_iter()
        .map(|key| (key, analysis.member(key)))
        .collect::<Object>()
        .with("scope", analysis.member("workScope"))
        .with("split", split)
}

/// Whether the ontology is the project's adopted, complete model of the analysed baseline and source.
fn is_current_model(request: &Object, analysis: &Object, ontology: &Object) -> bool {
    let coverage = ontology.member("businessModel").member("coverage").as_object();
    let is_unknown = |area: &Value| area.as_object().is_some_and(|area| is_text(area, "status", "unknown"));
    let is_same = |key: &str, of: &Object| js::strict_equal(ontology.member(key), of.member(key));
    is_same("projectId", request)
        && is_same("baselineId", analysis)
        && is_same("sourceSha", analysis)
        && is_text(ontology, "status", "adopted")
        && ontology.truthy("adoptedBy")
        && ontology.array("uncertainties").is_some_and(<[Value]>::is_empty)
        && !coverage.is_some_and(|coverage| coverage.values().any(is_unknown))
}

/// The model's contexts, rules and steps of the scope's contexts, its handoffs of them or from or to one of the scope's
/// steps, the terms of those contexts and the relations of those terms; None when the model does not list them.
fn relevant_meaning(scope: &WorkScope, ontology: &Object) -> Option<Object> {
    let model = ontology.object("businessModel")?;
    let contexts: HashSet<&JsStr> = scope.contexts.iter().map(|context| JsStr::new(&context.id)).collect();
    let steps: HashSet<&JsStr> = scope.steps.iter().map(|step| JsStr::new(&step.id)).collect();
    let in_context = |item: &Object| names_one(item, "contextId", &contexts);
    let concepts = selected(ontology.member("concepts"), in_context)?;
    let terms: HashSet<&JsStr> = concepts.iter().filter_map(|concept| concept.string("id")).collect();
    let relations = selected(ontology.member("relations"), |relation| {
        names_one(relation, "from", &terms) || names_one(relation, "to", &terms)
    })?;
    let handoffs = selected(model.member("handoffs"), |handoff| {
        in_context(handoff) || names_one(handoff, "fromStepId", &steps) || names_one(handoff, "toStepId", &steps)
    })?;
    Some(obj! {
        "contexts" => listed(&selected(model.member("contexts"), |context| names_one(context, "id", &contexts))?),
        "rules" => listed(&selected(model.member("rules"), in_context)?),
        "steps" => listed(&selected(model.member("steps"), in_context)?),
        "handoffs" => listed(&handoffs),
        "concepts" => listed(&concepts),
        "relations" => listed(&relations),
    })
}

/// Whether the object's member is one of the names.
fn names_one(object: &Object, key: &str, names: &HashSet<&JsStr>) -> bool {
    object.string(key).is_some_and(|name| names.contains(name))
}

/// The objects of the list that `keep` holds for; None for a value that is no list of objects.
fn selected(list: &Value, keep: impl Fn(&Object) -> bool) -> Option<Vec<&Object>> {
    let items: Option<Vec<&Object>> = list.as_array()?.iter().map(Value::as_object).collect();
    items.map(|items| items.into_iter().filter(|item| keep(item)).collect())
}

fn listed(items: &[&Object]) -> Value {
    items.iter().copied().collect()
}
