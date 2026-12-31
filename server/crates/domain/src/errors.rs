//! Public failures: a fixed category and its fixed text, never a provider's payload or a credential.

use std::fmt;

use base::{Error, Result};

schemaset::text_enum! {
    /// The fixed category of a public failure. A failure states one of these and its fixed message to people, and
    /// nothing else.
    pub enum Code {
        Unauthenticated = "unauthenticated",
        Forbidden = "forbidden",
        NotFound = "not_found",
        Conflict = "conflict",
        InvalidInput = "invalid_input",
        NotReady = "not_ready",
        BudgetExhausted = "budget_exhausted",
        ProviderUnavailable = "provider_unavailable",
        ProviderDenied = "provider_denied",
        OutcomeUnknown = "outcome_unknown",
        ToolUnavailable = "tool_unavailable",
        Cancelled = "cancelled",
        InternalError = "internal_error",
    }
}

impl Code {
    /// The fixed text people read for a failure of this category.
    pub const fn message(self) -> &'static str {
        match self {
            Code::Unauthenticated => "로그인이 필요합니다.",
            Code::Forbidden => "이 작업을 수행할 현재 권한이 없습니다.",
            Code::NotFound => "요청한 항목을 찾을 수 없습니다.",
            Code::Conflict => "검토한 이후 내용이 변경되었습니다. 현재 개정을 확인해 주세요.",
            Code::InvalidInput => "입력 형식이나 범위를 확인해 주세요.",
            Code::NotReady => "필요한 준비 또는 확인이 완료되지 않았습니다.",
            Code::BudgetExhausted => "이 실행의 시간 또는 반복 한도를 모두 사용했습니다.",
            Code::ProviderUnavailable => "외부 서비스의 결과를 확인할 수 없습니다.",
            Code::ProviderDenied => "외부 서비스 접근 권한을 확인해 주세요.",
            Code::OutcomeUnknown => "외부 동작의 실제 결과를 확인하고 있습니다. 같은 쓰기를 반복하지 않습니다.",
            Code::ToolUnavailable => "필요한 실행 도구 또는 인증 설정을 확인해 주세요.",
            Code::Cancelled => "실행이 중단되었습니다.",
            Code::InternalError => "작업을 완료하지 못했습니다. 저장된 상태를 확인해 주세요.",
        }
    }

    /// The HTTP status a failure of this category answers with.
    pub const fn status(self) -> u16 {
        match self {
            Code::Unauthenticated => 401,
            Code::Forbidden | Code::ProviderDenied => 403,
            Code::NotFound => 404,
            Code::Conflict | Code::NotReady | Code::BudgetExhausted | Code::OutcomeUnknown | Code::Cancelled => 409,
            Code::InvalidInput => 400,
            Code::ProviderUnavailable => 502,
            Code::ToolUnavailable => 503,
            Code::InternalError => 500,
        }
    }

    /// The error that is the public failure of this category.
    pub fn error(self) -> Error {
        Failure { code: self }.into()
    }
}

/// A public failure: a category whose text is the category's message.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Failure {
    pub code: Code,
}

impl fmt::Display for Failure {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.code.message())
    }
}

impl std::error::Error for Failure {}

impl From<Code> for Error {
    fn from(code: Code) -> Error {
        code.error()
    }
}

/// Fails with the public failure of the category.
pub fn fail<T>(code: Code) -> Result<T> {
    Err(code.error())
}

/// Fails with the public failure of the category unless the condition holds.
pub fn ensure(condition: bool, code: Code) -> Result<()> {
    if condition { Ok(()) } else { fail(code) }
}

/// The error's public failure when it is or was caused by one, and an internal error otherwise, so no other
/// failure's text reaches people.
pub fn safe(error: &Error) -> Failure {
    error.find::<Failure>().copied().unwrap_or(Failure { code: Code::InternalError })
}

/// The category of the error's public failure (see [`safe`]).
pub fn code_of(error: &Error) -> Code {
    safe(error).code
}

/// The stage of work that ended on a model answer the control service refused as malformed (see
/// [`ModelOutputRejected`]).
pub const MODEL_OUTPUT_REJECTED_STAGE: &str = "model_output_rejected";

/// The stage of a ticket review that ended without a verdict because only Milo's own causes were left open (see
/// [`ModelOutputRejected::unverified`]).
pub const REVIEW_UNVERIFIED_STAGE: &str = "review_unverified";

/// A failure that is one of the public ones and says more to the server.
macro_rules! caused_by {
    ($name:ident, $code:expr) => {
        impl fmt::Display for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str($code.message())
            }
        }

        impl std::error::Error for $name {
            fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
                static CAUSE: Failure = Failure { code: $code };
                Some(&CAUSE)
            }
        }
    };
}

/// A model answer the control service refuses as malformed, such as a ticket review report that is missing or
/// contradicts itself. Nothing of it is recorded, never a verdict, and the work that got it ends failed in
/// [`MODEL_OUTPUT_REJECTED_STAGE`]; a later attempt draws on the same cumulative limits. It is an `invalid_input`
/// failure.
///
/// A ticket review whose only open points are Milo's own causes (fixed inputs that changed while it ran, evidence
/// the control service could not confirm, a business model not adopted) is refused the same way, never as the
/// requester's verdict: `unverified` names those causes, and the work ends failed in [`REVIEW_UNVERIFIED_STAGE`]
/// instead.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ModelOutputRejected {
    pub unverified: Vec<String>,
}

caused_by!(ModelOutputRejected, Code::InvalidInput);

/// A canonical write that lost every attempt to other writers: nothing of it was stored, and nothing it read is
/// known to have changed. Callers and people see a conflict, but it says nothing about the work the write belonged
/// to, so it is never recorded as why work ended; the same write is made again later.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct WriteContention;

caused_by!(WriteContention, Code::Conflict);

/// Whether the error is a canonical write lost to contention (see [`WriteContention`]).
pub fn contended(error: &Error) -> bool {
    error.has::<WriteContention>()
}

/// A publication refused because its request is held: nothing was sent, and the change may be published once the hold
/// ends. Callers and people see a conflict.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RequestHeld;

caused_by!(RequestHeld, Code::Conflict);

/// Why a publication past the source provider's commit limits was not delivered, as the run shows it.
pub const COMMIT_LIMIT_REASON: &str =
    "변경 파일이 공급자의 커밋 한도(파일 100개, 파일당 6MB)를 넘어 게시하지 않았습니다. 요청을 나눠 주세요.";

/// The stage of work that ended because its repository snapshot does not fit the work input even with every binary
/// file's content left out (see [`SnapshotTooLarge`]).
pub const SNAPSHOT_TOO_LARGE_STAGE: &str = "snapshot_too_large";

/// Why such work ended, as the run shows it.
pub const SNAPSHOT_TOO_LARGE_REASON: &str = "저장소의 텍스트 파일만으로 작업 입력의 스냅샷 한도(48 MiB)를 넘어 작업을 시작하지 않았습니다. \
     생성물이나 큰 텍스트 파일을 추적에서 빼거나 저장소를 나눠 주세요.";

/// A repository commit whose snapshot exceeds the snapshot limit with only its text files' content: no snapshot is
/// made, and work that needs it ends failed in [`SNAPSHOT_TOO_LARGE_STAGE`] instead of being retried, since reading
/// the same commit again answers the same. It is an `invalid_input` failure.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SnapshotTooLarge;

caused_by!(SnapshotTooLarge, Code::InvalidInput);
