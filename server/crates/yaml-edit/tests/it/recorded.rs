use std::sync::LazyLock;

use cstore::{DevelopmentCheck, FactoryCheckVerificationReason};
use serde::Deserialize;
use yaml_edit::verified_definition;

use crate::excluded;

/// A draft and the definition that was proposed from it.
#[derive(Deserialize)]
pub struct Case {
    pub name: String,
    pub text: String,
    pub passed: Vec<DevelopmentCheck>,
    excluded: Vec<Excluded>,
    definition: Option<String>,
}

#[derive(Deserialize)]
struct Excluded {
    name: String,
    reason: Option<FactoryCheckVerificationReason>,
}

impl Case {
    pub fn propose(&self) -> Option<String> {
        let excluded: Vec<_> = self.excluded.iter().map(|check| excluded(&check.name, check.reason)).collect();
        verified_definition(&self.text, &self.passed, &excluded)
    }
}

/// The recorded behaviour: written drafts first, then generated ones.
pub static CASES: LazyLock<Vec<Case>> = LazyLock::new(|| {
    serde_json::from_str(include_str!("../../testdata/typescript-verified.json")).expect("the recorded cases")
});

/// Drafts with YAML the editor does not print, for which nothing is proposed although a definition is recorded.
const NOT_PRINTED: [&str; 4] =
    ["a document end marker", "an anchor and an alias of an empty map", "a tag", "an explicit key"];

#[test]
fn a_verified_draft_is_proposed_in_the_recorded_text() {
    assert!(CASES.len() >= 600, "only {} cases", CASES.len());
    let mut not_printed = Vec::new();
    for case in CASES.iter() {
        let proposed = case.propose();
        if NOT_PRINTED.contains(&case.name.as_str()) {
            assert!(case.definition.is_some() && proposed.is_none(), "{}: {proposed:?}", case.name);
            not_printed.push(case.name.as_str());
        } else {
            assert_eq!(proposed, case.definition, "{} from {:?}", case.name, case.text);
        }
    }
    assert_eq!(not_printed, NOT_PRINTED);
}

/// Generated drafts for what the recorded ones leave out of the editor: the first 93 reach it line by line, the others
/// combine it. A draft without a definition is one the editor or the check of its result refuses.
#[test]
fn a_draft_with_any_other_notation_is_proposed_in_its_fixed_text() {
    let cases: Vec<Case> =
        serde_json::from_str(include_str!("../../testdata/edited.json")).expect("the drafts and their texts");
    for case in &cases {
        assert_eq!(case.propose(), case.definition, "{} from {:?}", case.name, case.text);
    }
}
