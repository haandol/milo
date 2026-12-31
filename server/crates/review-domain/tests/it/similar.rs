//! Whether the review compared the change with existing code of the units it touches.

use cstore::{TierFactsSimilarUnit, TierFactsSimilarUnitStatus};

use crate::facts::{facts_of, facts_under};
use crate::support::texts;

const SECTION: &str = "difference from existing code > ";

#[test]
fn a_citation_absent_from_the_base_or_of_another_unit_verifies_nothing() {
    let test = "is high without a citation, or with one absent from the base or of another boundary and package";
    for facts in facts_of(&format!("{SECTION}{test}")) {
        assert!(facts.similar.verified.is_empty(), "{:?}", facts.similar);
    }
}

#[test]
fn packages_that_share_a_business_boundary_are_compared_apart() {
    let test = "verifies a package only by a citation inside it, even when packages share one business boundary";
    let facts = facts_of(&format!("{SECTION}{test}"));
    assert_eq!(facts[0].boundaries.contexts, texts(&["orders"]));
}

#[test]
fn a_citation_that_could_not_be_read_leaves_its_unit_unchecked_and_is_not_rejected() {
    let test = "leaves novelty unknown, and a validation case unknown, when a cited location could not be read";
    let facts = facts_of(&format!("{SECTION}{test}"));
    assert!(facts[0].similar.rejected.is_empty(), "{:?}", facts[0].similar);
    let unit = "packages/orders".to_owned();
    assert_eq!(
        facts[0].similar.units,
        [TierFactsSimilarUnit { unit, status: TierFactsSimilarUnitStatus::Unchecked }]
    );
}

#[test]
fn a_changed_file_neither_commit_holds_is_an_undetermined_unit() {
    let units = facts_under(&format!("{SECTION}package and service units of every ecosystem > "));
    let test = "leaves the perspective unconfirmed when a changed file’s unit cannot be determined";
    let facts = &units[test];
    assert!(facts[0].complete);
    let units = &facts.last().unwrap().similar.units;
    assert!(units.len() == 1 && units[0].status == TierFactsSimilarUnitStatus::Undetermined, "{units:?}");
}
