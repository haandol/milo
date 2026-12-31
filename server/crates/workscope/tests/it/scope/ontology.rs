//! Reviewed business contexts and realizing contracts. An ontology candidate is recorded as one only when these
//! problems are empty.

use super::{OntologyAnswer, RECORDING, RelocationAnswer, has};

fn problems(name: &str) -> Vec<String> {
    RECORDING.answer::<OntologyAnswer>("ontology", name).problems()
}

/// Whether only file locations moved between the two ontologies.
fn is_relocation(name: &str) -> bool {
    let answer: RelocationAnswer = RECORDING.answer("relocation", name);
    answer.before == answer.after && answer.same_ontology_evidence
}

const NONE: [&str; 0] = [];

#[test]
fn a_complete_candidate_is_reviewable() {
    assert_eq!(problems("ontology/fixture"), NONE);
    // Concepts of the same name keep their own responsibility contexts, and their correspondence is evidence.
    let same_name: OntologyAnswer = RECORDING.answer("ontology", "ontology/same-name concepts");
    assert_eq!(same_name.business_model_problems, NONE);
}

#[test]
fn an_incomplete_business_model_is_not_reviewable() {
    for failure in [
        "concept-only",
        "unknown-context",
        "duplicate-context",
        "missing-rule-step",
        "wrong-realization",
        "conflicting-meaning",
        "unknown-flow",
    ] {
        assert_ne!(problems(&format!("ontology/{failure}")), NONE, "{failure}");
    }
}

#[test]
fn an_unresolved_contract_reaches_only_the_affected_context() {
    assert_ne!(problems("ontology/unresolved realization"), NONE);
    let unresolved = |name: &str| RECORDING.answer::<Vec<String>>("unresolvedBusinessContracts", name);
    assert!(has(
        &unresolved("ontology/unresolved realization orders"),
        "authorized-lookup: The rule owner needs a reviewed decision."
    ));
    assert_eq!(unresolved("ontology/unresolved realization unrelated"), NONE);
}

#[test]
fn a_new_source_is_compared_with_the_historical_model() {
    for (kind, relocation) in [("relocation", true), ("meaning", false)] {
        let name = format!("ontology/moved source {kind}");
        assert_eq!(problems(&name), NONE, "{kind}");
        assert_eq!(is_relocation(&name), relocation, "{kind}");
    }
}

#[test]
fn a_renamed_term_is_a_change_of_meaning_and_a_regenerated_model_is_none() {
    assert!(is_relocation("ontology/regenerated"));
    assert!(!is_relocation("ontology/renamed term"));
}

#[test]
fn a_candidate_names_its_one_unconfirmed_part() {
    for (failure, reason) in [
        ("a term citing words absent from the fixed source", "개념의 근거를 고정 소스에서 확인해야 합니다: order"),
        (
            "a relation citing an outdated digest",
            "관계의 근거를 고정 소스에서 확인해야 합니다: order -refersTo-> customer",
        ),
        ("a relation naming a missing term", "관계가 가리키는 개념이 없습니다: order -refersTo-> missing"),
        (
            "a relation stated twice for the same terms and kind",
            "관계 식별자가 중복됩니다: order -refersTo-> customer",
        ),
    ] {
        assert_eq!(problems(&format!("parts/{failure}")), [reason], "{failure}");
    }
}

#[test]
fn approval_claims_in_model_text_are_only_meaning() {
    assert_eq!(problems("ontology/claims"), NONE);
    assert!(!is_relocation("ontology/claims"));
}

#[test]
fn only_moved_files_and_reordered_elements_keep_the_meaning() {
    for (name, relocation) in [
        ("new file locations", true),
        ("swapped term citations", false),
        ("swapped realizations", false),
        ("citation moved to context", false),
        ("swapped relation citations", false),
        ("moved relation citations", true),
        ("turtle only", false),
        ("importance only", false),
        ("reordered", true),
    ] {
        assert_eq!(is_relocation(&format!("relocation/{name}")), relocation, "{name}");
    }
}
