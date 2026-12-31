//! The business boundaries a change touches, and how important they are.

use cstore::{Importance, Ontology};
use review_domain::{Boundaries, business_boundaries};

use crate::facts::facts_of;
use crate::support::{cases, read, texts, whole_model};

#[test]
fn a_model_maps_paths_to_boundaries_by_its_evidence() {
    let recording = jsjson::parse(include_str!("../../testdata/check-changes.json")).unwrap();
    for case in cases(&recording, "boundaries") {
        let ontology: Option<Ontology> = read(&whole_model(case.member("ontology")));
        let paths: Vec<String> = read(case.member("paths"));
        let recorded =
            Boundaries { contexts: read(case.member("contexts")), unmapped: read(case.member("unmapped")) };
        assert_eq!(business_boundaries(paths.iter().map(String::as_str), ontology.as_ref()), recorded);
    }
}

#[test]
fn a_changed_file_touches_the_boundary_its_evidence_cites() {
    let facts = facts_of(
        "perspective judgments > makes business importance high for a core context or rule whatever the review says",
    );
    assert_eq!(facts.last().unwrap().boundaries.contexts, texts(&["payments"]));
}

#[test]
fn an_adopted_term_without_a_stated_importance_leaves_the_meaning_unconfirmed() {
    let facts = facts_of(
        "perspective judgments > keeps business importance unconfirmed for an adopted term of a touched boundary that states none, whatever file it cites",
    );
    let (stated, unstated) = facts.split_last().unwrap();
    for facts in unstated {
        assert_eq!(facts.boundaries.importance, Importance::Unknown);
        assert_eq!(facts.boundaries.unconfirmed, Some(true));
        assert!(!facts.ontology_ready);
    }
    assert_eq!(stated.boundaries.importance, Importance::Low);
    assert_eq!(stated.boundaries.unconfirmed, Some(false));
}
