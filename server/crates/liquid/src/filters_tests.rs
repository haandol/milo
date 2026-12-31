use std::collections::HashSet;

use super::{NAMES, implementation};

/// The names stand apart from what they run, so nothing but this keeps the two together.
#[test]
fn every_name_has_a_filter() {
    for name in NAMES {
        assert!(implementation(name).is_some(), "{name}");
    }
    assert_eq!(HashSet::from(NAMES).len(), NAMES.len());
}
