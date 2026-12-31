//! The ontology candidates that the model proposes: one that says what its model says, and one that does not.

use jsjson::{Object, Value, arr, obj};

/// The Turtle model of the fixture's one answer.
const MODEL: &str = include_str!("../data/ontology.ttl");

/// A candidate of the model whose concept has this meaning.
fn candidate(meaning: &str) -> Object {
    let inferred = |members: Object| {
        let mut finding = obj! { "evidence" => arr![], "sourceVerdict" => "inferred" };
        finding.extend(members);
        finding
    };
    let context = inferred(obj! {
        "id" => "answers", "name" => "Answers", "meaning" => "Answer behavior.",
        "responsibility" => "Return the required answer.",
    });
    let rule = inferred(obj! {
        "id" => "answer-rule", "name" => "Answer rule", "meaning" => "The answer becomes after.",
        "contextId" => "answers", "stepIds" => arr!["ask-answer", "update-answer"], "realizations" => arr![],
        "unresolvedReason" => Value::Null,
    });
    let step = |id: &str, name: &str, meaning: &str, predecessors: Value| {
        inferred(obj! {
            "id" => id, "name" => name, "meaning" => meaning, "contextId" => "answers", "processId" => "answering",
            "inputs" => arr!["before"], "outputs" => arr!["after"], "predecessors" => predecessors,
            "ruleIds" => arr!["answer-rule"], "realizations" => arr![], "unresolvedReason" => Value::Null,
        })
    };
    let steps = arr![
        step("ask-answer", "Ask for the answer", "The reader asks for the required answer.", arr![]),
        step("update-answer", "Update answer", "Return the required answer.", arr!["ask-answer"]),
    ];
    let covered = |status: &str| {
        obj! { "status" => status, "reason" => "The single answer is represented.", "evidence" => arr![] }
    };
    let coverage = obj! {
        "contexts" => covered("complete"), "rules" => covered("complete"), "flows" => covered("complete"),
        "handoffs" => covered("not_applicable"),
    };
    let concept = inferred(obj! {
        "id" => "answer", "contextId" => "answers", "name" => "Answer", "meaning" => meaning, "importance" => "low",
    });
    obj! {
        "kind" => "ontology",
        "turtle" => MODEL,
        "businessModel" => obj! {
            "contexts" => arr![context], "rules" => arr![rule], "steps" => steps, "handoffs" => arr![],
            "coverage" => coverage,
        },
        "concepts" => arr![concept],
        "relations" => arr![],
        "uncertainties" => arr![],
        // A model has to name one; the runner puts the tool's own in its place.
        "toolVersion" => "untrusted-model-version",
    }
}

/// A candidate that says what its model says.
pub fn sound() -> Object {
    candidate("The stored answer.")
}

/// A candidate that keeps the contract, but gives its concept another meaning than its model does.
pub fn unsound() -> Object {
    candidate("The question that was asked.")
}
