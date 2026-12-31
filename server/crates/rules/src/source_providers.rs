//! The rules of the source providers a project connects: which have pull request labels, the commit limits a change is
//! split by, and the shapes of a CodeCommit origin and of a role delegation.

use std::sync::LazyLock;

use cstore::Provider;
use regex::Regex;

/// Whether the provider has pull request labels. Without them Milo shows review tiers in a pull request comment only.
pub fn supports_labels(provider: Provider) -> bool {
    provider == Provider::Github
}

/// How many file entries CodeCommit takes at most in one commit made through its API.
pub const CODE_COMMIT_COMMIT_FILES: usize = 100;

/// How many bytes of one file CodeCommit takes at most in a commit made through its API.
pub const CODE_COMMIT_COMMIT_FILE_BYTES: usize = 6 * 1024 * 1024;

/// How many changed files one commit of the provider holds at most, which the work's analysis splits a change by; None
/// for a provider without such a limit.
pub fn commit_files(provider: Provider) -> Option<usize> {
    (provider == Provider::Codecommit).then_some(CODE_COMMIT_COMMIT_FILES)
}

static CODE_COMMIT_ORIGIN: LazyLock<Regex> =
    LazyLock::new(|| js::ascii_pattern(r"^https://codecommit\.([a-z]{2}(?:-[a-z]+)+-\d)\.amazonaws\.com$"));

static ROLE_ARN: LazyLock<Regex> =
    LazyLock::new(|| js::ascii_pattern(r"^arn:aws(?:-[a-z]+)*:iam::\d{12}:role/[\w+=,.@/-]{1,512}$"));

/// The Region of a CodeCommit API origin; None for a text that is no such origin.
pub fn code_commit_region(origin: &str) -> Option<&str> {
    CODE_COMMIT_ORIGIN.captures(origin)?.get(1).map(|region| region.as_str())
}

/// Whether the text is the ARN of an IAM role, which a role delegation names. CodeCommit stores no long-lived key: the
/// credential names a role the API and the control steps may assume.
pub fn is_role_arn(text: &str) -> bool {
    ROLE_ARN.is_match(text)
}

/// Whether the text is a role delegation's external ID: 8 to 1224 of ASCII word characters and `+=,.@:/-`. It is a
/// secret, kept out of every model input and screen by redaction, which only recognizes values of at least eight
/// characters; a shorter one could not be kept out, so it is refused before any provider call.
pub fn is_external_id(text: &str) -> bool {
    (8..=1224).contains(&text.len())
        && text.bytes().all(|byte| byte.is_ascii_alphanumeric() || b"_+=,.@:/-".contains(&byte))
}
