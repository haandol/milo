use cstore::ImprovementPointEnforcement::{Guidance, Registered};
use cstore::{Cause, ImprovementPoint, Review};
use factory_loop_domain::*;
use jsjson::{Value, obj};

use crate::support::*;

/// A pattern review that states only what the points are read from, with the members its record always has.
fn review(stated: &Value) -> Review {
    let evidence = over(stated.member("evidence"), obj! { "kind" => "pattern" });
    let mut assessment = stated.member("assessment").clone();
    if let Some(assessment) = assessment.as_object_mut() {
        let findings = assessment.array("findings").unwrap_or_default();
        let findings: Value =
            findings.iter().map(|finding| over(finding, obj! { "verdict" => "violated" })).collect();
        let impact = obj! { "status" => "unknown" };
        assessment.set("findings", findings).set("impacts", obj! { "ontology" => &impact, "workflow" => &impact });
    }
    completed(
        &obj! { "evidence" => evidence, "assessment" => assessment }.into(),
        obj! { "kind" => "pattern", "status" => "completed" },
    )
}

#[test]
fn a_finished_pattern_review_proposes_the_recorded_points() {
    for case in cases(&FACTORY_LOOP, "reviews") {
        let points = improvement_points(&review(case.member("review")));
        // The kind of enforcement came after the recording.
        for point in &points {
            let planned = proposed_enforcement(point.proposal.registered_check.as_deref());
            assert_eq!(point.enforcement, Some(planned), "{}", point.id);
        }
        let points: Vec<ImprovementPoint> =
            points.into_iter().map(|point| ImprovementPoint { enforcement: None, ..point }).collect();
        assert_eq!(content(&points), content_of(case.member("points")), "{}", case.to_json());
    }
}

/// A pattern review of an ignored instruction and an environment gap, whose evidence names the causes that need a check.
fn pattern_review(check_required: &[&str]) -> Review {
    let proposal = |id: &str, finding: &str, check: Option<&str>| {
        obj! {
            "id" => id,
            "target" => "profile",
            "findingIds" => [finding],
            "registeredCheck" => Value::or_null(check),
            "noCheckReason" => Value::or_null(check.is_none().then_some("Only a person sees it.")),
        }
    };
    let pattern = obj! {
        "causes" => ["instruction_ignored", "environment_gap"],
        "checkRequiredCauses" => check_required,
        "findings" => [
            obj! { "findingId" => "f1", "requestId" => "req-a", "cause" => "instruction_ignored" },
            obj! { "findingId" => "f2", "requestId" => "req-b", "cause" => "environment_gap" },
        ],
    };
    let assessment = obj! {
        "findings" => [
            obj! { "id" => "a", "cause" => "instruction_ignored" },
            obj! { "id" => "b", "cause" => "environment_gap" },
        ],
        "proposals" => [
            proposal("unchecked", "a", None),
            proposal("checked", "a", Some("lint")),
            proposal("other", "b", None),
        ],
    };
    review(&obj! { "evidence" => obj! { "pattern" => pattern }, "assessment" => assessment }.into())
}

#[test]
fn a_guidance_proposal_for_a_cause_needing_a_check_waits_for_the_administrator() {
    let review = pattern_review(&["instruction_ignored"]);
    let points: Vec<_> = improvement_points(&review)
        .into_iter()
        .map(|point| (point.id, point.check_required, point.enforcement))
        .collect();
    assert_eq!(
        points,
        [("checked".to_owned(), Some(true), Some(Registered)), ("other".to_owned(), None, Some(Guidance))]
    );
    assert_eq!(awaiting_administrator(&review), [Cause::InstructionIgnored]);
}

#[test]
fn a_guidance_proposal_is_an_ordinary_point_while_its_cause_needs_no_check() {
    let review = pattern_review(&[]);
    assert_eq!(improvement_points(&review).len(), 3);
    assert!(awaiting_administrator(&review).is_empty());
}
