//! The analysis of a request: the guide's wording changes, and the order contract stays.

use cruntime::AnalysisKind;
use jsjson::{Object, Value, arr, obj};

use super::{Candidates, order_concept};
use crate::repository::GUIDE_PATH;
use crate::tree::{citation, file, ids, items, text, unique};

/// What the guide says once the change is made.
const EXPECTED: &str = "Order lookup guide has a spelling error.";

/// The one scenario of the request.
const SCENARIO_ID: &str = "lookup-guide-wording";

impl Candidates {
    pub(super) fn analysis(
        &self,
        input: &Object,
        evidence: &Value,
        kind: AnalysisKind,
        ticket_review: Option<Object>,
    ) -> Object {
        let adopted = input.member("ontology");
        let is_modeled = input.member("project").member("ontologyEnabled") == &Value::Bool(true);
        let model = adopted.member("businessModel").as_object().filter(|_| is_modeled).cloned();
        let model = model.unwrap_or_else(|| self.business_model(evidence));
        let concepts = match adopted.as_object().filter(|_| is_modeled) {
            Some(adopted) => {
                let concepts = items(adopted.member("concepts")).iter();
                concepts.filter(|concept| !text(concept.member("contextId")).is_empty()).collect()
            }
            None => arr![order_concept(evidence, "inferred")],
        };
        let guide = file(input, |path| path == GUIDE_PATH);
        let wording = guide.map(|guide| text(guide.member("content"))).unwrap_or_default();
        let wording = wording.trim();
        let guide_evidence = match guide {
            Some(guide) if !wording.is_empty() => arr![citation(guide, wording)],
            _ => arr![],
        };

        let rules = items(model.member("rules"));
        let mut discrepancies = arr![];
        if kind == AnalysisKind::Bug {
            discrepancies = arr![obj! {
                "scenarioId" => SCENARIO_ID,
                "ruleIds" => ids(rules),
                "expected" => EXPECTED,
                "actual" => if wording.is_empty() { "Guide content is unavailable." } else { wording },
                "contract" => rules.iter().flat_map(|rule| items(rule.member("realizations"))).collect::<Value>(),
                "evidence" => &guide_evidence,
            }];
        }
        let units = items(model.member("contexts")).iter().map(|context| work_unit(&model, context));
        let work_units: Value = units.collect();
        let scenario = scenario(input, &model, evidence, &guide_evidence);
        let work_scope = model
            .clone()
            .with("basis", if is_modeled { "ontology" } else { "source" })
            .with("concepts", concepts)
            .with("workUnits", work_units)
            .with("sharedScope", shared_scope(&model))
            .with("scenarios", arr![scenario])
            .with("importanceEvidence", guide_evidence)
            .with("uncertainties", arr![]);

        let mut analysis = obj! {
            "kind" => kind.as_str(),
            "summary" => "Compared request with the fixed authorized order contract.",
            "affectedPaths" => arr![GUIDE_PATH],
            "checkCandidates" => arr!["Run node --test and verify the corrected wording."],
            "evidence" => evidence,
            "importance" => "low",
            "uncertainties" => arr![],
            "contractChanges" => matches!(kind, AnalysisKind::ContractChange | AnalysisKind::Feature),
            "workScope" => work_scope,
            "discrepancies" => discrepancies,
        };
        if let Some(review) = ticket_review {
            analysis.set("ticketReview", review);
        }
        obj! { "kind" => "analysis", "analysis" => analysis }
    }
}

/// The change of the guide as one context of the model takes part in it.
fn work_unit(model: &Object, context: &Value) -> Object {
    let id = context.member("id");
    let steps = items(model.member("steps"));
    let own = |kind: &str| -> Vec<&Value> {
        items(model.member(kind)).iter().filter(|element| element.member("contextId") == id).collect()
    };
    let (own_rules, own_steps) = (own("rules"), own("steps"));
    let is_own = |step_id: &Value| own_steps.iter().any(|step| step.member("id") == step_id);
    let handoffs: Vec<&Value> = items(model.member("handoffs"))
        .iter()
        .filter(|handoff| is_own(handoff.member("fromStepId")) || is_own(handoff.member("toStepId")))
        .collect();

    let owned_handoffs = handoffs.iter().copied().filter(|handoff| handoff.member("contextId") == id);
    let owned = own_rules.iter().chain(&own_steps).copied().chain(owned_handoffs);
    let realizations: Value = owned.flat_map(|element| items(element.member("realizations"))).collect();

    let entering = handoffs.iter().filter(|handoff| is_own(handoff.member("toStepId")));
    let before = own_steps.iter().flat_map(|step| items(step.member("predecessors")));
    let before = unique(before.chain(entering.map(|handoff| handoff.member("fromStepId"))));
    let precondition = |step_id: &Value| {
        let step = steps.iter().find(|step| step.member("id") == step_id).unwrap_or(&Value::Undefined);
        let handoff = handoffs.iter().find(|handoff| handoff.member("fromStepId") == step_id);
        let condition = handoff.map_or_else(
            || items(step.member("outputs")).iter().map(text).collect::<Vec<_>>().join(", "),
            |handoff| text(handoff.member("condition")),
        );
        obj! {
            "stepId" => step_id, "condition" => condition,
            "evidence" => items(step.member("evidence")),
        }
    };
    obj! {
        "id" => format!("{}-guide", text(id)),
        "contextId" => id,
        "responsibility" => context.member("responsibility"),
        "ruleIds" => ids(own_rules.iter().copied()),
        "stepIds" => ids(own_steps.iter().copied()),
        "handoffIds" => ids(handoffs.iter().copied()),
        "allowedPaths" => arr![GUIDE_PATH],
        "realizations" => realizations,
        "preconditions" => before.into_iter().map(precondition).collect::<Value>(),
        "evidence" => context.member("evidence"),
        "sourceVerdict" => context.member("sourceVerdict"),
    }
}

/// What the contexts of the model change together; nothing when there is one.
fn shared_scope(model: &Object) -> Value {
    let contexts = items(model.member("contexts"));
    if contexts.len() < 2 {
        return arr![];
    }
    arr![obj! {
        "id" => "shared-guide",
        "responsibility" => "Describe each participating context without changing its lookup or handoff rules.",
        "contextIds" => ids(contexts),
        "ruleIds" => ids(items(model.member("rules"))),
        "allowedPaths" => arr![GUIDE_PATH],
        "evidence" => contexts.iter().flat_map(|context| items(context.member("evidence"))).collect::<Value>(),
        "sourceVerdict" => "inferred",
    }]
}

fn scenario(input: &Object, model: &Object, evidence: &Value, guide_evidence: &Value) -> Object {
    let checks = items(input.member("run").member("profile").member("checks"));
    let names: Vec<String> = checks.iter().map(|check| text(check.member("name"))).collect();
    let (verified_by, detail) = match names.is_empty() {
        true => ("new_test", GUIDE_PATH.to_owned()),
        false => ("registered_check", names.join(", ")),
    };
    let verification = obj! {
        "source" => "supplemented",
        "kind" => verified_by,
        "detail" => detail,
        "evidence" => if items(guide_evidence).is_empty() { evidence } else { guide_evidence },
    };
    obj! {
        "id" => SCENARIO_ID,
        "source" => "request",
        "criterion" => "The guide uses correct wording while preserving authorized lookup and the permitted result.",
        "input" => "Read the order lookup guide as a customer requesting an authorized lookup.",
        "expectedOutcome" => EXPECTED,
        "behavior" => "changed",
        "ruleIds" => ids(items(model.member("rules"))),
        "handoffIds" => ids(items(model.member("handoffs"))),
        "checkRefs" => names,
        "evidence" => items(evidence).iter().chain(items(guide_evidence)).collect::<Value>(),
        "verification" => verification,
    }
}
