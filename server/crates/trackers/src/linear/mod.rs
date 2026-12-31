//! Linear issues, read and written through Linear's GraphQL API: taken in by polling, read again by id, and written back by
//! comment and workflow state. Milo's ticket review section goes at the end of the issue's description and its ticket
//! review label on the issue.

mod read;
mod review;
mod write;

use std::sync::Arc;

use base::Result;
use connectors::providerhttp::{Client, Options};
use connectors::values::child;
use cstore::{EventConnection, EventProvider};
use ctx::Ctx;
use domain::{Code, code_of, ensure, fail};
use events::{Adapter, Capabilities, Credential, IssueFetcher, Poller, Sweeper, TicketReviewer, TicketWriter};
use http::Method;
use jsjson::{Object, Value, obj};

use crate::api::{Api, into_object};

/// The adapter for Linear.
pub struct Linear {
    http: Arc<Client>,
}

impl Linear {
    pub fn new(http: Arc<Client>) -> Linear {
        Linear { http }
    }

    fn graphql<'a>(
        &'a self,
        ctx: &'a Ctx,
        connection: &'a EventConnection,
        credential: &Credential,
    ) -> Graphql<'a> {
        let headers = vec![("authorization", credential.token.clone())];
        Graphql(Api { http: &self.http, ctx, connection, headers })
    }
}

/// Linear's GraphQL API. An error that refuses the credential, because it is not authenticated or may not perform the
/// operation, is `provider_denied`, whether Linear answers it with 200 or 400. Any other error names a missing or refused
/// object: `conflict` for a mutation, which is never a confirmed write, and `provider_unavailable` for a query. Only an
/// answer's errors name one: a status such as 409 or 422 says nothing about an object and is as unclear as a lost answer.
struct Graphql<'a>(Api<'a>);

impl Graphql<'_> {
    /// Sends a query and answers its data.
    async fn query(&self, query: &str, variables: Object) -> Result<Object> {
        self.request(query, variables, false, Code::ProviderUnavailable).await
    }

    /// Sends a mutation and answers its data.
    async fn mutate(&self, mutation: &str, variables: Object) -> Result<Object> {
        self.request(mutation, variables, true, Code::Conflict).await
    }

    async fn request(&self, operation: &str, variables: Object, mutating: bool, failure: Code) -> Result<Object> {
        let options = Options {
            method: Method::POST,
            body: Some(obj! { "query" => operation, "variables" => variables }.into()),
            mutating: Some(mutating),
            denied: Some(refuses_credential),
            ..Options::default()
        };
        let unclear = if mutating { Code::OutcomeUnknown } else { Code::ProviderUnavailable };
        let answer = self.0.request("/graphql", options).await;
        let answer =
            answer.map_err(|error| if code_of(&error) == Code::Conflict { unclear.error() } else { error })?;
        ensure(!refuses_credential(&answer), Code::ProviderDenied)?;
        let answer = into_object(answer).map_err(|_| unclear.error())?;
        ensure(!answer.truthy("errors"), failure)?;
        Ok(child(&answer, "data").map_err(|_| unclear.error())?.clone())
    }
}

/// What a mutation answered under its name, once it says that it was done: `conflict` when it says that it was not, and
/// `outcome_unknown` when it says neither, whatever else it is.
fn confirmed<'a>(data: &'a Object, mutation: &str) -> Result<&'a Value> {
    let answer = data.member(mutation);
    match answer.member("success") {
        Value::Bool(true) => Ok(answer),
        Value::Bool(false) => fail(Code::Conflict),
        _ => fail(Code::OutcomeUnknown),
    }
}

/// Whether an answer's errors include Linear refusing the credential, by their type or code.
fn refuses_credential(answer: &Value) -> bool {
    let is_refusal = |word: &Value| {
        let word = word.as_js().and_then(|word| word.to_str());
        matches!(word, Some("forbidden" | "authentication error" | "FORBIDDEN" | "AUTHENTICATION_ERROR"))
    };
    answer.member("errors").as_array().unwrap_or_default().iter().any(|error| {
        let extensions = error.member("extensions");
        is_refusal(extensions.member("type")) || is_refusal(extensions.member("code"))
    })
}

impl Adapter for Linear {
    fn provider(&self) -> EventProvider {
        EventProvider::Linear
    }

    fn capabilities(&self) -> Capabilities {
        Capabilities {
            creatable: true,
            intake: true,
            poll: true,
            tickets: true,
            reread: true,
            write_back: true,
            label_progress: false,
            ticket_review_section: true,
            ticket_review_label: true,
        }
    }

    fn poller(&self) -> Option<&dyn Poller> {
        Some(self)
    }

    fn sweeper(&self) -> Option<&dyn Sweeper> {
        Some(self)
    }

    fn issue_fetcher(&self) -> Option<&dyn IssueFetcher> {
        Some(self)
    }

    fn ticket_writer(&self) -> Option<&dyn TicketWriter> {
        Some(self)
    }

    fn ticket_reviewer(&self) -> Option<&dyn TicketReviewer> {
        Some(self)
    }
}
