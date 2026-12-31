//! A tracker's API that is a function, behind the shipped connector.

use std::collections::HashMap;
use std::sync::{Arc, LazyLock, Mutex};

use base::Result;
use bytes::Bytes;
use connectors::providerhttp::Client;
use cstore::{EventConnection, EventPollSweep, EventProvider, Nullable};
use ctx::Ctx;
use domain::{Code, code_of};
use events::{
    BeforeTransition, Connector, Credential, PollOptions, PollResult, Port, TicketAccess, TicketEvent,
    TicketReviewOutcome, TicketReviewWrite, TicketWrite, TicketWriteOutcome, Unchanged,
};
use http::{Method, Request, Response};
use jsjson::{Value, obj, parse_bytes};
use regex::Regex;

pub const AT: &str = "2026-11-03T01:00:00.000Z";
pub const LATER: &str = "2026-11-04T01:00:00.000Z";

pub fn time(text: &str) -> f64 {
    js::date_parse(text)
}

/// The time so many seconds after [`AT`].
pub fn seconds(count: i32) -> String {
    js::iso_string(time(AT) + f64::from(count) * 1000.0)
}

/// A request the tracker was sent.
#[derive(Clone, Debug)]
pub struct Sent {
    pub method: Method,
    /// With the query.
    pub path: String,
    pub authorization: String,
    /// Null for a request without a body.
    pub body: Value,
}

impl Sent {
    pub fn line(&self) -> String {
        format!("{} {}", self.method, self.path)
    }

    /// The text of a GraphQL operation.
    pub fn query(&self) -> String {
        self.body.member("query").as_js().unwrap().to_string()
    }

    /// The name of a GraphQL operation.
    pub fn operation(&self) -> String {
        static NAME: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^(?:query|mutation) (\w+)").unwrap());
        NAME.captures(&self.query()).unwrap()[1].to_owned()
    }

    pub fn variable(&self, name: &str) -> &Value {
        self.body.member("variables").member(name)
    }

    /// The variables of a GraphQL operation as they were sent.
    pub fn variables(&self) -> String {
        self.body.member("variables").to_json()
    }

    /// The decoded value of a query parameter; empty for none.
    pub fn parameter(&self, name: &str) -> String {
        let (_, query) = self.path.split_once('?').unwrap_or_default();
        uri::parse_query(query).unwrap().get(name).unwrap_or_default().to_string()
    }
}

/// What the tracker answers: a status and a JSON value.
pub struct Answer(pub u16, pub Value);

pub fn ok(body: impl Into<Value>) -> Answer {
    Answer(200, body.into())
}

/// A connector to one tracker, with a connection of it.
pub struct Fake {
    pub connector: Connector,
    pub connection: EventConnection,
    pub credential: Credential,
    sent: Arc<Mutex<Vec<Sent>>>,
}

impl Fake {
    pub fn new(provider: EventProvider, answers: impl Fn(&Sent) -> Answer + Send + Sync + 'static) -> Fake {
        let sent = Arc::new(Mutex::new(Vec::new()));
        let seen = sent.clone();
        let http = move |request: Request<Bytes>| {
            let request = read(request);
            seen.lock().unwrap().push(request.clone());
            let Answer(status, body) = answers(&request);
            let answer = Response::builder().status(status).header("location", "https://elsewhere.example/");
            std::future::ready(Ok(answer.body(body.to_json().into_bytes().into()).unwrap()))
        };
        let (origin, scope) = match provider {
            EventProvider::Github => ("https://api.github.com", "team/repository"),
            EventProvider::Jira => ("https://example.atlassian.net", "ORD"),
            EventProvider::Linear => ("https://api.linear.app", "ABC"),
            EventProvider::Cloudwatch => ("https://monitoring.us-east-1.amazonaws.com", "orders"),
        };
        let client = Client::new(Arc::new(http), vec![origin.into()], false);
        let connection = EventConnection {
            id: "event".into(),
            origin: origin.into(),
            scope: scope.into(),
            ..EventConnection::new(provider)
        };
        let credential = Credential { token: "a-token".into(), username: None };
        Fake { connector: trackers::connector(Arc::new(client)).unwrap(), connection, credential, sent }
    }

    /// The same tracker, whose connection's cursor is at this time.
    pub fn at_cursor(mut self, cursor: &str) -> Fake {
        self.connection.cursor = Some(cursor.into());
        self
    }

    /// The same tracker, whose connection is in this sweep.
    pub fn in_sweep(mut self, from: &str, to: &str, after: Option<&str>) -> Fake {
        let sweep = EventPollSweep { from: from.into(), to: to.into(), after: after.map(str::to_owned) };
        self.connection.poll_sweep = Nullable::Value(sweep);
        self
    }

    /// Takes over the cursor and sweep of a poll, as the server records them.
    pub fn record(&mut self, polled: &PollResult) {
        self.connection.cursor = polled.cursor.clone();
        self.connection.poll_sweep = polled.sweep.clone();
    }

    /// Polls well after the times the tests use.
    pub async fn poll(&self) -> Result<PollResult> {
        self.poll_at(time("2026-12-01T00:00:00.000Z") as i64).await
    }

    pub async fn poll_at(&self, now: i64) -> Result<PollResult> {
        let options = PollOptions { now, timeout_ms: None };
        self.connector.poll(&ctx(), &self.connection, &self.credential, options).await
    }

    pub async fn fetch(&self, ids: &[&str], identifiers: &[(&str, &str)]) -> Result<Vec<TicketEvent>> {
        let ids: Vec<String> = ids.iter().map(|id| (*id).to_owned()).collect();
        let identifiers: HashMap<String, String> =
            identifiers.iter().map(|(id, key)| ((*id).to_owned(), (*key).to_owned())).collect();
        self.connector.fetch_issues(&ctx(), &self.connection, &self.credential, &ids, &identifiers, None).await
    }

    pub async fn access(&self) -> Result<TicketAccess> {
        self.connector.ticket_access(&ctx(), &self.connection, &self.credential).await
    }

    pub async fn write(&self, input: &TicketWrite) -> Result<TicketWriteOutcome> {
        self.connector.ticket_write(&ctx(), &self.connection, &self.credential, input, None).await
    }

    pub async fn write_announced(
        &self,
        input: &TicketWrite,
        before: &dyn BeforeTransition,
    ) -> Result<TicketWriteOutcome> {
        self.connector.ticket_write(&ctx(), &self.connection, &self.credential, input, Some(before)).await
    }

    /// Writes a review's marks on a ticket that did not change.
    pub async fn review(&self, input: &TicketReviewWrite) -> Result<TicketReviewOutcome> {
        self.review_if(input, &|_, _| true).await
    }

    pub async fn review_if(
        &self,
        input: &TicketReviewWrite,
        unchanged: &Unchanged<'_>,
    ) -> Result<TicketReviewOutcome> {
        self.connector.ticket_review(&ctx(), &self.connection, &self.credential, input, unchanged).await
    }

    pub fn sent(&self) -> Vec<Sent> {
        self.sent.lock().unwrap().clone()
    }

    /// The requests so far, which are forgotten.
    pub fn take(&self) -> Vec<Sent> {
        std::mem::take(&mut self.sent.lock().unwrap())
    }

    pub fn last(&self) -> Sent {
        self.sent().pop().unwrap()
    }
}

fn read(request: Request<Bytes>) -> Sent {
    let (head, body) = request.into_parts();
    let authorization = head.headers.get("authorization").map(|value| value.to_str().unwrap().to_owned());
    Sent {
        method: head.method,
        path: head.uri.path_and_query().unwrap().to_string(),
        authorization: authorization.unwrap_or_default(),
        body: if body.is_empty() { Value::Null } else { parse_bytes(&body).unwrap() },
    }
}

pub fn lines(sent: &[Sent]) -> Vec<String> {
    sent.iter().map(Sent::line).collect()
}

pub fn operations(sent: &[Sent]) -> Vec<String> {
    sent.iter().map(Sent::operation).collect()
}

pub fn ctx() -> Ctx {
    Ctx::background()
}

/// The category of the failure something ended with.
pub fn code<T: std::fmt::Debug>(result: Result<T>) -> Code {
    code_of(&result.unwrap_err())
}

pub fn ids(events: &[TicketEvent]) -> Vec<&str> {
    events.iter().map(|event| event.object_id.as_str()).collect()
}

/// The data of a GraphQL answer.
pub fn data(field: &str, value: impl Into<Value>) -> Answer {
    ok(obj! { "data" => obj! { field => value } })
}
