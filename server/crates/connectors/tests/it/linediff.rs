use connectors::linediff::{Patch, unified_patch};
use serde::Deserialize;

#[derive(Deserialize)]
struct Case {
    name: String,
    before: String,
    after: String,
    patch: Option<Recorded>,
}

#[derive(Deserialize)]
struct Recorded {
    additions: usize,
    deletions: usize,
    patch: String,
}

#[test]
fn makes_the_recorded_patches() {
    let cases: Vec<Case> = serde_json::from_str(include_str!("../../testdata/patches.json")).unwrap();
    assert_eq!(cases.len(), 14);
    for case in cases {
        let recorded =
            case.patch.map(|Recorded { additions, deletions, patch }| Patch { additions, deletions, patch });
        assert_eq!(unified_patch(&case.before, &case.after), recorded, "{}", case.name);
    }
}
