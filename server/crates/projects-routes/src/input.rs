//! The bodies and queries these routes read themselves. Whatever does not fit is `invalid_input`.

use std::sync::LazyLock;

use base::Result;
use connectors::values::js_number;
use cstore::Role;
use domain::{Code, ensure};
use jsjson::{Object, Value};
use profile_candidate::parse_candidate;
use projects::ReviewerInput;
use records::input::{bounded_text, positive_integer, strict_object};
use regex::Regex;
use routes::input::{boolean, list, name, optional, text, trimmed_text};

/// The largest integer a JavaScript number holds exactly.
const MAX_SAFE_INTEGER: f64 = 9_007_199_254_740_991.0;

/// The most commit emails of one reviewer.
const COMMIT_EMAILS_MAX: usize = 10;

/// The longest commit email, in code points.
const EMAIL_MAX: usize = 254;

static EMAIL: LazyLock<Regex> = LazyLock::new(|| {
    js::ascii_pattern(concat!(
        r"^(?:[A-Za-z0-9_'+\-]+\.)*[A-Za-z0-9_'+\-]*[A-Za-z0-9_+-]",
        r"@(?:[A-Za-z0-9][A-Za-z0-9\-]*\.)+[A-Za-z]{2,}$",
    ))
});

/// The provider identity to link to a member, null to remove the link, and the emails of the member's commits.
pub(crate) fn reviewer_input(body: &Value) -> Result<ReviewerInput> {
    let body = strict_object(body, &["identity", "commitEmails"])?;
    let commit_emails = optional(body, "commitEmails", |emails| list(emails, email))?.unwrap_or_default();
    ensure(commit_emails.len() <= COMMIT_EMAILS_MAX, Code::InvalidInput)?;
    let identity = match body.member("identity") {
        Value::Null => None,
        identity => Some(trimmed_text(identity, 2048)?),
    };
    Ok(ReviewerInput { identity, commit_emails })
}

fn email(value: &Value) -> Result<String> {
    let email = bounded_text(value.as_js(), 1, EMAIL_MAX)?.to_str().filter(|text| EMAIL.is_match(text));
    Ok(email.ok_or(Code::InvalidInput)?.to_owned())
}

/// The role to give a user in the project, None to remove the member, and whether the member is a designated domain
/// expert.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct MemberChange {
    pub role: Option<Role>,
    pub domain_expert: Option<bool>,
}

impl MemberChange {
    pub fn read(body: &Value) -> Result<MemberChange> {
        let body = strict_object(body, &["role", "domainExpert"])?;
        let role = match body.member("role") {
            Value::Null => None,
            role => Some(name(role, Role::parse)?),
        };
        Ok(MemberChange { role, domain_expert: optional(body, "domainExpert", boolean)? })
    }
}

/// A revision of the project's profile at the project's revision. It names what an administrator may set, which excludes
/// what comes from the repository's definition.
pub(crate) struct ProfileRevision {
    pub revision: f64,
    pub profile: Object,
}

impl ProfileRevision {
    pub fn read(body: &Value) -> Result<ProfileRevision> {
        let body = strict_object(
            body,
            &[
                "revision",
                "name",
                "checks",
                "requiredCi",
                "limits",
                "stages",
                "harnessInstructions",
                "extensions",
                "parentId",
                "workflow",
            ],
        )?;
        let revision = positive_integer(body, "revision")?;
        let mut profile = body.clone();
        profile.delete("revision");
        let profile = parse_candidate(&profile.into()).map_err(|_| Code::InvalidInput)?;
        Ok(ProfileRevision { revision, profile })
    }
}

/// Where a page of records starts: after the record with the id `after`, at the first one without it.
pub(crate) fn after_id(query: &Object) -> Result<String> {
    Ok(optional(query, "after", text)?.unwrap_or_default())
}

/// Where a page of numbered records starts: after the number `after`, read as JavaScript's `Number` does, at the first one
/// without it.
pub(crate) fn after_number(query: &Object) -> Result<i64> {
    let after = optional(query, "after", |after| Ok(js_number(after)))?.unwrap_or(0.0);
    let is_count = after.fract() == 0.0 && (0.0..=MAX_SAFE_INTEGER).contains(&after);
    ensure(is_count, Code::InvalidInput)?;
    Ok(after as i64)
}
