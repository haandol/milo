use std::fmt;

use domain::{Code, Failure};
use jsjson::JsStr;

/// A commit past what the source provider takes, files to a commit or bytes to a file, refused before it was written or
/// by the provider itself. Nothing of it was written, so the refusal is certain and never an unknown outcome. It is an
/// `invalid_input` failure.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CommitLimitExceeded;

impl fmt::Display for CommitLimitExceeded {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(Code::InvalidInput.message())
    }
}

impl std::error::Error for CommitLimitExceeded {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        static CAUSE: Failure = Failure { code: Code::InvalidInput };
        Some(&CAUSE)
    }
}

/// A repository path that is not the contract's relative path. It is no public failure, so it reaches people only as an
/// internal error.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct NotRelativePath;

impl fmt::Display for NotRelativePath {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("not a relative repository path")
    }
}

impl std::error::Error for NotRelativePath {}

/// Accepts a relative repository path: 1 to 2000 UTF-16 code units, not absolute, without a backslash, an empty, `.` or
/// `..` segment and a control character.
pub fn check_path(path: &str) -> Result<(), NotRelativePath> {
    let accepted = (1..=2000).contains(&JsStr::new(path).length())
        && !path.bytes().any(|byte| byte == b'\\' || byte < 0x20)
        && path.split('/').all(|segment| !matches!(segment, "" | "." | ".."));
    if accepted { Ok(()) } else { Err(NotRelativePath) }
}

/// Whether the text is a full Git object id, SHA-1 or SHA-256.
pub fn is_sha(text: &str) -> bool {
    (40..=64).contains(&text.len()) && text.bytes().all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
}

/// Whether the text is a provider's numeric id.
pub fn is_digits(text: &str) -> bool {
    !text.is_empty() && text.bytes().all(|byte| byte.is_ascii_digit())
}

/// Whether the branch is one Milo publishes to.
pub fn is_milo_branch(branch: &str) -> bool {
    branch.strip_prefix("milo/").is_some_and(|name| {
        !name.is_empty() && name.bytes().all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
    })
}
