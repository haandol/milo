//! What a caller sends to connect a repository or to change its project. Whatever does not fit is `invalid_input`, and
//! so is a member of another name.
//!
//! These inputs carry credentials, so none of them can be printed.

use base::Result;
use cstore::{CheckKind, DevelopmentCheck, ProjectStatus, Provider};
use domain::{CHECK_KINDS, CHECK_TIMEOUT_MS, Code, ensure, fail};
use js::to_lower_case;
use jsjson::{JsStr, Object, Value, obj};
use records::input::{bounded_text, positive_integer, strict_object};
use rules::source_providers::{code_commit_region, is_external_id, is_role_arn};
use store::Credential;

const GITHUB_MEMBERS: [&str; 9] =
    ["name", "provider", "origin", "repository", "branch", "checks", "requiredCi", "ontologyEnabled", "token"];

const CODE_COMMIT_MEMBERS: [&str; 10] = [
    "name",
    "provider",
    "origin",
    "repository",
    "branch",
    "checks",
    "requiredCi",
    "ontologyEnabled",
    "roleArn",
    "externalId",
];

/// A new connection: GitHub with a token, or CodeCommit with a delegated role, and its external ID when the role
/// requires one.
pub(crate) struct ProjectInput {
    pub name: String,
    pub provider: Provider,
    /// The origin alone of the URL the caller sent, in its normal form (see [`url_origin`]). It is what the installation's
    /// allowed origins are compared with, what the provider is asked at and what is stored.
    pub origin: String,
    pub repository: String,
    pub branch: String,
    pub checks: Vec<DevelopmentCheck>,
    pub required_ci: Vec<String>,
    pub ontology_enabled: bool,
    pub credential: Credential,
}

impl ProjectInput {
    /// Only GitHub and CodeCommit are taken, each with exactly its own members.
    pub fn read(input: &Value) -> Result<ProjectInput> {
        let provider = input.member("provider").as_js().and_then(JsStr::to_str).and_then(Provider::parse);
        let provider = provider.ok_or(Code::InvalidInput)?;
        let (object, (origin, repository, credential)) = match provider {
            Provider::Github => {
                let object = strict_object(input, &GITHUB_MEMBERS)?;
                (object, github_source(object)?)
            }
            Provider::Codecommit => {
                let object = strict_object(input, &CODE_COMMIT_MEMBERS)?;
                (object, code_commit_source(object)?)
            }
            Provider::Gitlab => return fail(Code::InvalidInput),
        };
        Ok(ProjectInput {
            name: text(object.member("name"), 200)?,
            provider,
            origin,
            repository,
            branch: branch(object)?,
            checks: list(object.member("checks"), 30, check)?,
            required_ci: list(object.member("requiredCi"), 100, |name| text(name, 200))?,
            ontology_enabled: optional(object, "ontologyEnabled", boolean)?.unwrap_or(true),
            credential,
        })
    }
}

/// The origin, the repository and the credential of a connection to GitHub.
fn github_source(object: &Object) -> Result<(String, String, Credential)> {
    let origin = object.string("origin").and_then(|origin| url_origin(&origin.well_formed()));
    let repository = text(object.member("repository"), 500)?;
    let token = text(object.member("token"), 8000)?;
    Ok((origin.ok_or(Code::InvalidInput)?, repository, token_credential(token)))
}

/// The origin, which has only its normal form, the repository and the credential of a connection to CodeCommit.
fn code_commit_source(object: &Object) -> Result<(String, String, Credential)> {
    let origin = matching(object.member("origin"), |text| code_commit_region(text).is_some())?;
    let repository = code_commit_repository(object.member("repository"))?;
    let external_id = optional(object, "externalId", external_id)?;
    Ok((origin, repository, delegation_credential(&role_arn(object.member("roleArn"))?, external_id)))
}

/// An administrator's change of a project at its revision.
pub(crate) struct ProjectChange {
    pub revision: f64,
    pub status: Option<ProjectStatus>,
    pub ontology_enabled: Option<bool>,
}

impl ProjectChange {
    pub fn read(input: &Value) -> Result<ProjectChange> {
        let object = strict_object(input, &["revision", "status", "ontologyEnabled"])?;
        Ok(ProjectChange {
            revision: positive_integer(object, "revision")?,
            status: optional(object, "status", settable_status)?,
            ontology_enabled: optional(object, "ontologyEnabled", boolean)?,
        })
    }
}

/// The statuses an administrator sets; Milo itself sets any other.
fn settable_status(value: &Value) -> Result<ProjectStatus> {
    let status = value.as_js().and_then(JsStr::to_str).and_then(ProjectStatus::parse);
    let settable = [ProjectStatus::Active, ProjectStatus::Paused, ProjectStatus::Disconnected];
    Ok(status.filter(|status| settable.contains(status)).ok_or(Code::InvalidInput)?)
}

/// An administrator's reconnection of a project at its revision, with another branch, another credential or both.
pub(crate) struct Reconnection {
    pub revision: f64,
    pub branch: String,
    token: Option<String>,
    role_arn: Option<String>,
    external_id: Option<String>,
}

impl Reconnection {
    pub fn read(input: &Value) -> Result<Reconnection> {
        let object = strict_object(input, &["revision", "branch", "token", "roleArn", "externalId"])?;
        Ok(Reconnection {
            revision: positive_integer(object, "revision")?,
            branch: branch(object)?,
            token: optional(object, "token", |token| text(token, 8000))?,
            role_arn: optional(object, "roleArn", role_arn)?,
            external_id: optional(object, "externalId", external_id)?,
        })
    }

    /// The credential that replaces the connection's; None when it stays. It must be one of the connection's provider, and
    /// an external ID alone is none.
    pub fn replacement(self, provider: Provider) -> Result<Option<Credential>> {
        let Reconnection { token, role_arn, external_id, .. } = self;
        let is_of_provider = match provider {
            Provider::Codecommit => token.is_none() && (role_arn.is_some() || external_id.is_none()),
            _ => role_arn.is_none() && external_id.is_none(),
        };
        ensure(is_of_provider, Code::InvalidInput)?;
        let delegation = role_arn.map(|role_arn| delegation_credential(&role_arn, external_id));
        Ok(token.map(token_credential).or(delegation))
    }
}

/// An operator's stop of the installation agent, or its permission to act again, at the agent user's revision.
pub(crate) struct AgentChange {
    pub is_enabled: bool,
    pub revision: f64,
}

impl AgentChange {
    pub fn read(input: &Value) -> Result<AgentChange> {
        let object = strict_object(input, &["enabled", "revision"])?;
        Ok(AgentChange {
            is_enabled: boolean(object.member("enabled"))?,
            revision: positive_integer(object, "revision")?,
        })
    }
}

/// The origin of an absolute URL as the WHATWG URL standard serializes it; `null` for a scheme that has none, and None for a
/// text that is no absolute URL.
pub(crate) fn url_origin(text: &str) -> Option<String> {
    let url = uri::parse(text).ok()?;
    if url.scheme().is_empty() || !url.opaque().is_empty() {
        return None;
    }
    let default_port = match url.scheme() {
        "http" | "ws" => "80",
        "https" | "wss" => "443",
        "ftp" => "21",
        _ => return Some("null".to_owned()),
    };
    if url.host().is_empty() {
        return None;
    }
    let mut host = to_lower_case(&url.hostname());
    if host.contains(':') {
        host = format!("[{host}]");
    }
    let origin = format!("{}://{host}", url.scheme());
    Some(match url.port() {
        "" => origin,
        port if port == default_port => origin,
        port => format!("{origin}:{port}"),
    })
}

fn token_credential(token: String) -> Credential {
    Credential { token, ..Credential::default() }
}

/// The sealed credential of a role delegation: the serialized role, kept in the credential store so redaction covers its
/// values.
fn delegation_credential(role_arn: &str, external_id: Option<String>) -> Credential {
    let mut delegation = obj! { "roleArn" => role_arn };
    if let Some(external_id) = external_id {
        delegation.set("externalId", external_id);
    }
    token_credential(delegation.to_json())
}

fn branch(object: &Object) -> Result<String> {
    text(object.member("branch"), 200)
}

fn role_arn(value: &Value) -> Result<String> {
    text(value, 2048)?;
    matching(value, is_role_arn)
}

fn external_id(value: &Value) -> Result<String> {
    matching(value, is_external_id)
}

fn code_commit_repository(value: &Value) -> Result<String> {
    text(value, 100)?;
    matching(value, |name| name.bytes().all(|byte| byte.is_ascii_alphanumeric() || b"_.-".contains(&byte)))
}

fn check(value: &Value) -> Result<DevelopmentCheck> {
    let object = strict_object(value, &["name", "command", "kind", "timeoutMs"])?;
    let command = list(object.member("command"), 100, |part| {
        Ok(bounded_text(part.as_js(), 0, 4000)?.well_formed().into_owned())
    })?;
    ensure(!command.is_empty(), Code::InvalidInput)?;
    Ok(DevelopmentCheck {
        command,
        kind: optional(object, "kind", check_kind)?,
        name: text(object.member("name"), 200)?,
        timeout_ms: optional(object, "timeoutMs", time_limit)?,
    })
}

fn check_kind(value: &Value) -> Result<CheckKind> {
    let kind = value.as_js().and_then(JsStr::to_str).and_then(CheckKind::parse);
    Ok(kind.filter(|kind| CHECK_KINDS.contains(kind)).ok_or(Code::InvalidInput)?)
}

fn time_limit(value: &Value) -> Result<f64> {
    let limit = value.as_number();
    let is_limit = |limit: &f64| limit.fract() == 0.0 && CHECK_TIMEOUT_MS.within(*limit as i64);
    Ok(limit.filter(is_limit).ok_or(Code::InvalidInput)?)
}

/// A text of 1 to `max` code points.
fn text(value: &Value, max: usize) -> Result<String> {
    Ok(bounded_text(value.as_js(), 1, max)?.well_formed().into_owned())
}

/// A text that `is_valid` takes.
fn matching(value: &Value, is_valid: impl FnOnce(&str) -> bool) -> Result<String> {
    let text = value.as_js().and_then(JsStr::to_str).filter(|text| is_valid(text));
    Ok(text.ok_or(Code::InvalidInput)?.to_owned())
}

fn boolean(value: &Value) -> Result<bool> {
    Ok(value.as_bool().ok_or(Code::InvalidInput)?)
}

/// A list of at most `max` items, each as `read` reads it.
fn list<T>(value: &Value, max: usize, read: impl Fn(&Value) -> Result<T>) -> Result<Vec<T>> {
    let items = value.as_array().filter(|items| items.len() <= max).ok_or(Code::InvalidInput)?;
    items.iter().map(read).collect()
}

/// The member as `read` reads it; None when the object has none.
fn optional<T>(object: &Object, key: &str, read: impl FnOnce(&Value) -> Result<T>) -> Result<Option<T>> {
    match object.member(key) {
        Value::Undefined => Ok(None),
        value => read(value).map(Some),
    }
}
