use cstore::{CheckKind, VerificationGap, VerificationStrength};

use crate::CHECK_KINDS;

/// Whether a project's active registered checks hold a static check (type or lint) and a test: the kinds they declare,
/// each once in [`CHECK_KINDS`] order, what they lack, static before test, and whether any of them declares a kind at
/// all.
pub fn verification_strength(checks: &[cstore::DevelopmentCheck]) -> VerificationStrength {
    let holds = |kind: CheckKind| checks.iter().any(|check| check.kind.unwrap_or(CheckKind::Other) == kind);
    let mut missing = Vec::new();
    if !holds(CheckKind::Type) && !holds(CheckKind::Lint) {
        missing.push(VerificationGap::Static);
    }
    if !holds(CheckKind::Test) {
        missing.push(VerificationGap::Test);
    }
    VerificationStrength {
        declared: Some(checks.iter().any(|check| check.kind.is_some())),
        kinds: CHECK_KINDS.into_iter().filter(|kind| holds(*kind)).collect(),
        missing,
    }
}

/// Whether a verification strength keeps the verification perspective above low: a check declares a kind and a static
/// check or a test is missing. A strength fixed before declarations were recorded, or one of a project that declares no
/// kind, is shown only.
pub fn strength_enforced(strength: Option<&VerificationStrength>) -> bool {
    strength.is_some_and(|strength| strength.declared == Some(true) && !strength.missing.is_empty())
}
