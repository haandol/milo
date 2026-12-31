//! Requests to a connection's tracker.

use base::Result;
use connectors::providerhttp::{Client, Options};
use connectors::values::WrongShape;
use cstore::EventConnection;
use ctx::Ctx;
use http::{Method, StatusCode};
use jsjson::{Object, Value};

/// The tracker's API as one operation on a connection uses it.
pub struct Api<'a> {
    pub http: &'a Client,
    pub ctx: &'a Ctx,
    pub connection: &'a EventConnection,
    /// Sent with every request, the credential among them.
    pub headers: Vec<(&'static str, String)>,
}

impl Api<'_> {
    /// What the tracker answers for `path`; null for nothing.
    pub async fn request(&self, path: &str, options: Options<'_>) -> Result<Value> {
        self.http.request(self.ctx, &self.connection.origin, path, &self.headers, options).await
    }

    /// Sends a change of something that may be gone, and answers whether it was still there: only a 404 says that it is gone.
    pub async fn update(&self, method: Method, path: &str, body: Object) -> Result<bool> {
        let options = Options { method, body: Some(body.into()), missing: true, ..Options::default() };
        let answer = self.http.answer(self.ctx, &self.connection.origin, path, &self.headers, options).await?;
        Ok(answer.status != StatusCode::NOT_FOUND)
    }

    /// The object at `path`.
    pub async fn read(&self, path: &str) -> Result<Object> {
        Ok(into_object(self.request(path, Options::default()).await?)?)
    }

    /// Sends one write and answers what the tracker did.
    pub async fn write(&self, method: Method, path: &str, body: Object) -> Result<Value> {
        self.request(path, Options { method, body: Some(body.into()), ..Options::default() }).await
    }
}

/// An answer that is an object.
pub fn into_object(answer: Value) -> Result<Object, WrongShape> {
    if let Value::Object(object) = answer { Ok(object) } else { Err(WrongShape) }
}
