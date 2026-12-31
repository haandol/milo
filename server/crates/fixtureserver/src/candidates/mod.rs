//! The candidates of the fixture's work: for each kind of run the one answer its input leads to.

mod analysis;
mod assessment;

use std::path::Path;

use base::{Result, ResultExt, err};
use cruntime::AnalysisKind;
use jsjson::{Object, Value, arr, obj};

use crate::repository::GUIDE_PATH;
use crate::tree::{citation, file, ids, items, text, unique};

pub use assessment::{assessment, evaluated};

/// The one sentence of the order contract every citation quotes.
const CONTRACT_QUOTE: &str = "Only authorized users may read orders.";

/// Makes the candidates from the business model and the ontology in the repository's `tests/fixtures`.
pub struct Candidates {
    model: Object,
    ontology: String,
}

impl Candidates {
    pub fn read(repository: &Path) -> Result<Candidates> {
        let read = |name: &str| {
            let path = repository.join("tests/fixtures").join(name);
            std::fs::read_to_string(&path).with_context(|| format!("read {}", path.display()))
        };
        let model = jsjson::parse(&read("business-model.json")?).ok().and_then(|model| model.as_object().cloned());
        Ok(Candidates {
            model: model.ok_or_else(|| err!("the business model of the fixture is no JSON object"))?,
            ontology: read("ontology.ttl")?,
        })
    }

    /// The candidate of the input's run. An analysis is of this kind and answers this review of the ticket.
    pub fn candidate(&self, input: &Object, analysis: AnalysisKind, ticket_review: Option<Object>) -> Object {
        let missing = Value::Undefined;
        let contract = file(input, |path| path.starts_with("docs/adr/orders/")).unwrap_or(&missing);
        let evidence = arr![citation(contract, CONTRACT_QUOTE)];
        match &*text(input.member("run").member("kind")) {
            "review" => review(input),
            "baseline" => baseline(input),
            "ontology" => self.ontology(&evidence),
            "analysis" => self.analysis(input, &evidence, analysis, ticket_review),
            "decision" => decision(input, contract.member("path")),
            _ => change(input),
        }
    }

    /// The fixture's business model, every element of which rests on the evidence.
    fn business_model(&self, evidence: &Value) -> Object {
        let mut model = self.model.clone();
        for kind in ["contexts", "rules", "steps", "handoffs"] {
            let elements = model.get_mut(kind).and_then(Value::as_array_mut);
            for element in elements.into_iter().flatten().filter_map(Value::as_object_mut) {
                element.set("evidence", evidence);
                if kind != "contexts" {
                    element.set("realizations", evidence);
                }
            }
        }
        if let Some(coverage) = model.object_mut("coverage") {
            for entry in coverage.values_mut().filter_map(Value::as_object_mut) {
                entry.set("evidence", evidence);
            }
        }
        model
    }

    fn ontology(&self, evidence: &Value) -> Object {
        obj! {
            "kind" => "ontology",
            "businessModel" => self.business_model(evidence),
            "turtle" => &self.ontology,
            "concepts" => arr![order_concept(evidence, "stated")],
            "relations" => arr![],
            "uncertainties" => arr![],
            "toolVersion" => "fixture",
        }
    }
}

/// The one concept of the order context.
fn order_concept(evidence: &Value, source_verdict: &str) -> Object {
    obj! {
        "id" => "order", "contextId" => "orders", "name" => "Order", "meaning" => "An authorized order lookup",
        "importance" => "low", "evidence" => evidence, "sourceVerdict" => source_verdict,
    }
}

fn review(input: &Object) -> Object {
    let review = input.member("review");
    let sessions = items(review.member("sessions"));
    let scopes: Vec<_> = sessions.iter().map(|session| session.member("analysis").member("workScope")).collect();
    let of_scopes = |kind: &str| -> Value {
        let found = scopes.iter().flat_map(|scope| items(scope.member(kind))).map(|item| item.member("id"));
        unique(found).into_iter().collect()
    };
    let finding = obj! {
        "id" => "observed-scope",
        "verdict" => "unknown",
        "summary" => "Inspect the linked public results before changing business meaning.",
        "contextIds" => of_scopes("contexts"),
        "ruleIds" => of_scopes("rules"),
        "handoffIds" => of_scopes("handoffs"),
        "scenarioIds" => ids(items(review.member("scenarios"))),
        "evidenceIds" => ids(items(review.member("observations"))),
    };
    let impacts = obj! {
        "ontology" => obj! {
            "status" => "unknown", "reason" => "Business meaning is not established by a fixture success flag.",
        },
        "workflow" => obj! {
            "status" => "unnecessary", "reason" => "Observed steps use the registered built-in handoffs.",
        },
    };
    obj! {
        "kind" => "review",
        "assessment" => obj! {
            "summary" => "Reviewed public scope, actual checks and workflow observations.",
            "findings" => arr![finding],
            "impacts" => impacts,
            "proposals" => arr![],
            "uncertainties" => arr![],
        },
    }
}

fn baseline(input: &Object) -> Object {
    let analyzed = |file: &Value| {
        obj! { "path" => file.member("path"), "status" => "analyzed", "reason" => "Fixed source inspected." }
    };
    obj! {
        "kind" => "baseline",
        "summary" => "Existing decisions and harness preserved.",
        "coverage" => items(input.member("snapshot").member("files")).iter().map(analyzed).collect::<Value>(),
        "changes" => arr![],
        "conflicts" => arr![],
        "toolVersion" => "fixture",
    }
}

fn decision(input: &Object, contract_path: &Value) -> Object {
    let scope = input.member("analysis").member("workScope");
    let owner = obj! {
        "path" => contract_path,
        "question" => "How does authorized order lookup fulfill the requested behavior?",
        "boundary" => "orders/order-lookup",
        "mode" => "amend",
        "rationale" => Value::Null,
        "branchOf" => Value::Null,
    };
    obj! {
        "kind" => "decision",
        "title" => "Requested order lookup change",
        "body" => format!("# Decision\n\n{}", text(input.member("request").member("body"))),
        "verification" => arr!["The requested order lookup result is visible."],
        "prerequisites" => arr![],
        "scope" => obj! {
            "contextIds" => ids(items(scope.member("contexts"))),
            "ruleIds" => ids(items(scope.member("rules"))),
            "handoffIds" => ids(items(scope.member("handoffs"))),
            "scenarioIds" => ids(items(scope.member("scenarios"))),
            "owner" => owner,
        },
        "adoptionPrerequisites" => arr![],
    }
}

/// The guide with its spelling corrected, and every check of the profile passed on it.
fn change(input: &Object) -> Object {
    let corrected = obj! {
        "path" => GUIDE_PATH, "content" => "Order lookup guide has a spelling error.\n", "encoding" => "utf8",
        "executable" => false,
    };
    obj! {
        "kind" => "change",
        "changes" => arr![corrected],
        "checks" => passed_checks(input.member("run").member("profile").member("checks")),
        "summary" => "Fixed the guide within the approved contract.",
        "scopeChanged" => false,
    }
}

/// These registered checks with the result of each: it passed.
pub fn passed_checks(checks: &Value) -> Value {
    let passed = |check: &Object| {
        let check = check.clone().with("status", "passed").with("exitCode", 0).with("durationMs", 1);
        check.with("summary", "Passed controlled fixture.")
    };
    items(checks).iter().filter_map(Value::as_object).map(passed).collect()
}
