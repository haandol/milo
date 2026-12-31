//! Requests to a connection's provider, and typed reads of what it answers.

use base::Result;
use connectors::providerhttp::{Client, Options};
use connectors::source::{Authority, Credential};
use connectors::values::{WrongShape, child, js_number, objects, text};
use cstore::{Provider, SourceConnection};
use ctx::Ctx;
use domain::{Code, code_of, ensure};
use http::Method;
use js::{UriError, encode_uri_component, try_encode_uri_component};
use jsjson::{JsStr, Object, Value};

/// The provider's API as one operation on a connection uses it. What is not GitHub is GitLab.
#[derive(Clone, Copy)]
pub(crate) struct Api<'a> {
    pub http: &'a Client,
    pub ctx: &'a Ctx,
    pub connection: &'a SourceConnection,
    pub credential: &'a Credential,
}

impl Api<'_> {
    pub fn is_github(&self) -> bool {
        self.connection.provider == Provider::Github
    }

    /// Refuses an operation that is only for GitHub on another provider.
    pub fn require_github(&self) -> Result<()> {
        ensure(self.is_github(), Code::NotReady)
    }

    /// The repository's path: `/repos/<owner>/<name>` on GitHub, `/api/v4/projects/<encoded path>` on GitLab.
    pub fn repository(&self) -> String {
        let name = &self.connection.repository;
        if self.is_github() {
            format!("/repos/{}", encoded_segments(name))
        } else {
            format!("/api/v4/projects/{}", encode_uri_component(name))
        }
    }

    /// The path of one of the repository's branches.
    pub fn branch_path(&self, branch: impl AsRef<JsStr>) -> Result<String, UriError> {
        let collection = if self.is_github() { "branches" } else { "repository/branches" };
        Ok(format!("{}/{collection}/{}", self.repository(), try_encode_uri_component(branch.as_ref())?))
    }

    /// The commit a branch the provider answered points to.
    pub fn tip(&self, branch: &Object) -> Result<String, WrongShape> {
        text(child(branch, "commit")?.member(if self.is_github() { "sha" } else { "id" }))
    }

    pub fn headers(&self) -> Vec<(&'static str, String)> {
        let token = &self.credential.token;
        if self.is_github() {
            vec![("authorization", format!("Bearer {token}")), ("x-github-api-version", "2022-11-28".into())]
        } else {
            vec![("private-token", token.clone())]
        }
    }

    /// What the provider answers for `path`; null for nothing.
    pub async fn request(&self, path: &str, options: Options<'_>) -> Result<Value> {
        self.http.request(self.ctx, &self.connection.origin, path, &self.headers(), options).await
    }

    /// The object at `path`; None when the provider answers nothing.
    pub async fn read(&self, path: &str) -> Result<Option<Object>> {
        Ok(object_or_none(self.request(path, Options::default()).await?)?)
    }

    /// The object at `path`; None when there is none too.
    pub async fn find(&self, path: &str) -> Result<Option<Object>> {
        let options = Options { missing: true, ..Options::default() };
        Ok(object_or_none(self.request(path, options).await?)?)
    }

    /// The object at `path`; None when there is none or the credential may not read it, so what it says is not known.
    pub async fn find_readable(&self, path: &str) -> Result<Option<Object>> {
        match self.find(path).await {
            Err(error) if code_of(&error) == Code::ProviderDenied => Ok(None),
            found => found,
        }
    }

    /// The items of every page of the list at `path`.
    pub async fn pages(&self, path: &str) -> Result<Vec<Value>> {
        self.http.pages(self.ctx, &self.connection.origin, path, &self.headers()).await
    }

    /// Sends one write, with the authority checked right before it is sent, and answers what the provider did.
    pub async fn write(
        &self,
        method: Method,
        path: &str,
        body: Option<Object>,
        authority: &dyn Authority,
    ) -> Result<Value> {
        let options =
            Options { method, body: body.map(Value::from), authority: Some(authority), ..Options::default() };
        self.request(path, options).await
    }

    /// The id of the account the token authenticates as.
    pub async fn viewer(&self) -> Result<String> {
        let path = if self.is_github() { "/user" } else { "/api/v4/user" };
        let viewer = self.read(path).await?.ok_or(Code::ProviderUnavailable)?;
        Ok(id(viewer.member("id")).ok_or(Code::ProviderUnavailable)?)
    }
}

/// Each segment of a path encoded, with the slashes between them kept.
pub(crate) fn encoded_segments(path: &str) -> String {
    path.split('/').map(encode_uri_component).collect::<Vec<_>>().join("/")
}

/// An answer as an object; None for null.
pub(crate) fn object_or_none(answer: Value) -> Result<Option<Object>, WrongShape> {
    match answer {
        Value::Null => Ok(None),
        Value::Object(object) => Ok(Some(object)),
        _ => Err(WrongShape),
    }
}

/// The word a provider uses for a state; empty for a value that is no string.
pub(crate) fn word(value: &Value) -> &str {
    value.as_js().and_then(JsStr::to_str).unwrap_or_default()
}

/// An id a provider gave as a number or a string, as text; None for anything else.
pub(crate) fn id(value: &Value) -> Option<String> {
    matches!(value, Value::Number(_) | Value::String(_)).then(|| written(value))
}

/// A value as JavaScript's `String(value)` writes it.
pub(crate) fn written(value: &Value) -> String {
    js::string(value).well_formed().into_owned()
}

/// A number a provider may leave out, which then is 0. A value that is no number is NaN, which no comparison accepts.
pub(crate) fn count(value: &Value) -> f64 {
    if value.is_nullish() { 0.0 } else { js_number(value) }
}

/// A list of objects a provider may leave out.
pub(crate) fn listed(value: &Value) -> Result<Vec<&Object>, WrongShape> {
    if value.is_nullish() { Ok(Vec::new()) } else { objects(value) }
}

/// The objects of a value that is a list; none when it is something else.
pub(crate) fn listed_if_any(value: &Value) -> Result<Vec<&Object>, WrongShape> {
    if value.as_array().is_some() { objects(value) } else { Ok(Vec::new()) }
}
