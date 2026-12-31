use jsjson::Object;
use profile_candidate::{CandidateIssue, parse_candidate};

use crate::{cases, input};

#[test]
fn every_candidate_is_judged_as_recorded() {
    let mut count = 0;
    for case in cases() {
        count += 1;
        let label = case.text("label");
        let judged = parse_candidate(case.member("input"));
        if case.has("output") {
            let candidate = judged.unwrap_or_else(|issues| panic!("{label}: refused with {issues:?}"));
            assert_eq!(candidate.to_json(), case.member("output").to_json(), "{label}");
        } else {
            let issue =
                |issue: &Object| CandidateIssue { path: issue.text("path"), message: issue.text("message") };
            let recorded = case.array("issues").expect("the issues of a refused candidate");
            let recorded: Vec<_> = recorded.iter().map(|recorded| issue(recorded.as_object().unwrap())).collect();
            assert_eq!(judged, Err(recorded), "{label}");
        }
    }
    assert!(count >= 100, "{count} cases");
}

#[test]
fn a_candidate_is_answered_in_the_order_of_the_schema_with_its_names_trimmed() {
    let candidate = parse_candidate(input("keys in another order")).unwrap();
    let keys: Vec<_> = candidate.keys().collect();
    assert_eq!((*keys[0]).to_str(), Some("name"));
    assert_eq!((*keys[keys.len() - 1]).to_str(), Some("instructionsTemplate"));
    let states = candidate.member("factory").member("tracker").member("states");
    assert_eq!(states.member("ticketReviewed").as_js().unwrap(), "Reviewed");
}
