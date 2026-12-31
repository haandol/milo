//! The schema every profile candidate passes wherever it is made: an administrator's revision, a repository definition,
//! or the bundle of a review or an improvement.
//!
//! People read the issues it finds, and records keep them, so their order, paths and wording are fixed.

mod schema;
mod validator;

use jsjson::{Object, Value};

pub use schema::UI_TEST_WITHOUT_PREVIEW;

/// One problem of a profile candidate.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CandidateIssue {
    /// The keys down to the value, joined with `.`; empty for the candidate itself.
    pub path: String,
    pub message: String,
}

/// Judges a profile candidate. Answers it as the schema takes it, its keys in the schema's order and the names of
/// ticket states and labels trimmed, or every issue found.
pub fn parse_candidate(candidate: &Value) -> Result<Object, Vec<CandidateIssue>> {
    let mut issues = Vec::new();
    match schema::CANDIDATE.judge(candidate, &mut issues) {
        Value::Object(candidate) if issues.is_empty() => Ok(candidate),
        _ => Err(issues.into_iter().map(CandidateIssue::from).collect()),
    }
}

impl From<validator::Issue> for CandidateIssue {
    fn from(issue: validator::Issue) -> CandidateIssue {
        let path: Vec<_> = issue.path.iter().map(|key| key.well_formed()).collect();
        CandidateIssue { path: path.join("."), message: issue.message }
    }
}
