use cruntime::ProbeReceiptBaseStatus;
use domain::{CheckResult, DevelopmentCheck};

pub fn check(name: &str, command: &[&str]) -> DevelopmentCheck {
    DevelopmentCheck { name: name.to_owned(), command: texts(command), ..Default::default() }
}

/// The one check of most profiles here.
pub fn unit_check() -> DevelopmentCheck {
    check("test", &["node", "--test"])
}

/// A passed result of each check, in their order.
pub fn passed_results(checks: &[DevelopmentCheck]) -> Vec<CheckResult> {
    checks
        .iter()
        .map(|check| CheckResult {
            name: check.name.clone(),
            command: check.command.clone(),
            exit_code: Some(0),
            duration_ms: 1.0,
            ..CheckResult::new(ProbeReceiptBaseStatus::Passed)
        })
        .collect()
}

pub fn texts(values: &[&str]) -> Vec<String> {
    values.iter().map(|value| (*value).to_owned()).collect()
}
