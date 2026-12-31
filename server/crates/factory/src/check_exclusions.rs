use cstore::FactoryCheckVerificationReason as Reason;

/// How the reason a verified check is left out of the definition Milo registers reads in the candidate definition and
/// on a management screen.
pub fn check_exclusion_label(reason: Reason) -> &'static str {
    match reason {
        Reason::ToolMissing => "도구 없음",
        Reason::Network => "네트워크·외부 서비스 필요",
        Reason::Failed => "실패",
        Reason::TimedOut => "시간 초과",
    }
}
