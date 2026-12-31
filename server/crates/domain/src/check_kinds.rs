use cstore::CheckKind;

use crate::DevelopmentCheck;

/// The kinds a registered check may declare, in the order the verification strength names them. A check that declares
/// none counts as [`CheckKind::Other`]; the kind never changes how a check runs or is judged.
pub const CHECK_KINDS: [CheckKind; 6] = [
    CheckKind::Type,
    CheckKind::Lint,
    CheckKind::Test,
    CheckKind::Architecture,
    CheckKind::Build,
    CheckKind::Other,
];

/// A stored registered check as the runtime contract carries it, its kind and time limit included.
pub fn registered_check(check: &cstore::DevelopmentCheck) -> DevelopmentCheck {
    DevelopmentCheck {
        command: check.command.clone(),
        kind: check.kind.and_then(|kind| cruntime::CheckKind::parse(kind.as_str())),
        name: check.name.clone(),
        timeout_ms: check.timeout_ms.map(|limit| limit as i64),
    }
}

/// A registered check as the canonical store keeps it, its kind and time limit included.
pub fn stored_check(check: &DevelopmentCheck) -> cstore::DevelopmentCheck {
    cstore::DevelopmentCheck {
        command: check.command.clone(),
        kind: check.kind.and_then(|kind| CheckKind::parse(kind.as_str())),
        name: check.name.clone(),
        timeout_ms: check.timeout_ms.map(|limit| limit as f64),
    }
}
