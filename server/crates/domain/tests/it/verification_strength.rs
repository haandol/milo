use cstore::CheckKind::{Architecture, Build, Lint, Other, Test, Type};
use cstore::{CheckKind, DevelopmentCheck, VerificationGap, VerificationStrength};
use domain::{strength_enforced, verification_strength};

fn kinded(kinds: &[Option<CheckKind>]) -> Vec<DevelopmentCheck> {
    kinds
        .iter()
        .map(|kind| DevelopmentCheck {
            name: "check".to_owned(),
            command: vec!["x".to_owned()],
            kind: *kind,
            timeout_ms: None,
        })
        .collect()
}

#[test]
fn a_project_needs_a_static_check_and_a_test() {
    let both = [VerificationGap::Static, VerificationGap::Test];
    let cases: [(&str, &[Option<CheckKind>], &[CheckKind], &[VerificationGap], bool); 7] = [
        ("no checks", &[], &[], &both, false),
        ("undeclared kinds read as other", &[None, None], &[Other], &both, false),
        ("an explicit other is a declaration", &[Some(Other), None], &[Other], &both, true),
        ("type and test", &[Some(Test), Some(Type)], &[Type, Test], &[], true),
        ("lint and test", &[Some(Lint), Some(Test), Some(Lint)], &[Lint, Test], &[], true),
        ("a static check only", &[Some(Type), Some(Build)], &[Type, Build], &[VerificationGap::Test], true),
        (
            "a test only",
            &[Some(Test), Some(Architecture), None],
            &[Test, Architecture, Other],
            &[VerificationGap::Static],
            true,
        ),
    ];
    for (name, checks, kinds, missing, declared) in cases {
        let strength = verification_strength(&kinded(checks));
        assert_eq!(
            (&*strength.kinds, &*strength.missing, strength.declared),
            (kinds, missing, Some(declared)),
            "{name}"
        );
        assert_eq!(strength_enforced(Some(&strength)), declared && !missing.is_empty(), "{name}");
    }
}

#[test]
fn a_strength_without_a_recorded_declaration_keeps_nothing_above_low() {
    assert!(!strength_enforced(None));
    let before = VerificationStrength { declared: None, kinds: vec![Lint], missing: vec![VerificationGap::Test] };
    assert!(!strength_enforced(Some(&before)));
}
