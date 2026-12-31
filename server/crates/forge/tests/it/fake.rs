//! What the substitutes of a provider have in common.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use base::Result;
use bytes::Bytes;
use connectors::providerhttp::Client;
use connectors::source::{Authority, Credential, Port, Target};
use cstore::{Provider, RemotePull, RemotePullState, SourceConnection};
use ctx::Ctx;
use domain::Code;
use forge::Connector;
use git::Repository;
use http::{HeaderMap, Method, Request, Response};
use httpc::Body;
use jsjson::{Object, Value, obj, parse_bytes};
use sha2::{Digest, Sha256};

/// A commit id that stands for `name`.
pub fn sha(name: &str) -> String {
    hex::encode(Sha256::digest(name))[..40].to_owned()
}

/// A request the provider was sent.
#[derive(Clone, Debug)]
pub struct Sent {
    pub method: Method,
    pub path: String,
    pub query: String,
    pub headers: HeaderMap,
    /// Null for a request without a body.
    pub body: Value,
}

impl Sent {
    pub fn line(&self) -> String {
        format!("{} {}", self.method, self.path)
    }

    /// The decoded value of a query parameter.
    pub fn parameter(&self, name: &str) -> String {
        uri::parse_query(&self.query).unwrap().get(name).unwrap_or_default().to_string()
    }
}

/// What the provider answers a request.
pub struct Answer {
    status: u16,
    scopes: Option<&'static str>,
    body: Value,
}

impl Answer {
    pub fn new(status: u16, body: impl Into<Value>) -> Answer {
        Answer { status, scopes: Some("repo"), body: body.into() }
    }

    pub fn ok(body: impl Into<Value>) -> Answer {
        Answer::new(200, body)
    }

    pub fn missing() -> Answer {
        Answer::new(404, Object::new())
    }

    pub fn denied() -> Answer {
        Answer::new(403, Object::new())
    }

    /// The answer with these scopes stated for the token, or none.
    pub fn with_scopes(self, scopes: Option<&'static str>) -> Answer {
        Answer { scopes, ..self }
    }
}

/// A connector whose provider is a function, with a connection to its one repository.
pub struct Fake {
    pub connector: Connector,
    pub connection: SourceConnection,
    sent: Arc<Mutex<Vec<Sent>>>,
}

impl Fake {
    /// None is an answer that was lost: the connection broke after the provider did what it was asked.
    pub fn new(
        provider: Provider,
        git: Repository,
        answers: impl Fn(&Sent) -> Option<Answer> + Send + Sync + 'static,
    ) -> Fake {
        let origin = if provider == Provider::Github { "https://api.github.com" } else { "https://gitlab.com" };
        let sent = Arc::new(Mutex::new(Vec::new()));
        let seen = sent.clone();
        let http = move |request: Request<Bytes>| {
            let request = read(request);
            seen.lock().unwrap().push(request.clone());
            std::future::ready(match answers(&request) {
                Some(answer) => Ok(written(answer)),
                None => Err(httpc::Error::unanswered(base::err!("the connection broke"))),
            })
        };
        let connection = SourceConnection {
            origin: origin.into(),
            repository: "team/repository".into(),
            repository_id: format!("{provider}:{origin}:1"),
            clone_url: format!("https://{provider}.com/team/repository.git"),
            branch: "main".into(),
            credential_id: "fixture".into(),
            ..SourceConnection::new(provider)
        };
        let client = Client::new(Arc::new(http), vec![origin.into()], false);
        Fake { connector: Connector::new(Arc::new(client), git), connection, sent }
    }

    /// A GitHub whose answer to each request is a value, or 404 for none.
    pub fn github(answers: impl Fn(&Sent) -> Option<Value> + Send + Sync + 'static) -> Fake {
        Fake::new(Provider::Github, Repository::new(Vec::new()), move |sent| {
            Some(answers(sent).map_or_else(Answer::missing, Answer::ok))
        })
    }

    pub fn target(&self) -> Target<'_> {
        Target::from(&self.connection)
    }

    pub async fn pull(&self) -> RemotePull {
        self.connector.pull(&ctx(), self.target(), &credential(), "1").await.unwrap()
    }

    pub fn sent(&self) -> Vec<Sent> {
        self.sent.lock().unwrap().clone()
    }

    pub fn lines(&self) -> Vec<String> {
        self.sent().iter().map(Sent::line).collect()
    }

    pub fn writes(&self) -> Vec<Sent> {
        self.sent().into_iter().filter(|sent| sent.method != Method::GET).collect()
    }

    pub fn written_lines(&self) -> Vec<String> {
        self.writes().iter().map(Sent::line).collect()
    }

    /// Forgets the requests so far.
    pub fn forget(&self) {
        self.sent.lock().unwrap().clear();
    }
}

fn read(request: Request<Bytes>) -> Sent {
    let (head, body) = request.into_parts();
    Sent {
        method: head.method,
        path: head.uri.path().into(),
        query: head.uri.query().unwrap_or_default().into(),
        headers: head.headers,
        body: if body.is_empty() { Value::Null } else { parse_bytes(&body).unwrap() },
    }
}

fn written(answer: Answer) -> Response<Body> {
    let mut response = Response::builder().status(answer.status);
    if let Some(scopes) = answer.scopes {
        response = response.header("x-oauth-scopes", scopes);
    }
    response.body(Body::from(answer.body.to_json())).unwrap()
}

pub fn ctx() -> Ctx {
    Ctx::background()
}

pub fn credential() -> Credential {
    Credential { token: "fixture-token".into(), username: None }
}

/// A pull request of which only its number and head are known.
pub fn pull_at(head: &str) -> RemotePull {
    RemotePull { remote_id: "1".into(), head_sha: head.into(), ..RemotePull::new(RemotePullState::Open) }
}

/// The code of a refusal.
#[track_caller]
pub fn refusal<T>(answered: Result<T>) -> Code {
    domain::code_of(&answered.err().expect("a refusal"))
}

/// An authority that allows every write and counts how often it was asked.
#[derive(Default)]
pub struct Counted(AtomicUsize);

impl Counted {
    pub fn count(&self) -> usize {
        self.0.load(Ordering::SeqCst)
    }
}

#[async_trait]
impl Authority for Counted {
    async fn check(&self, _: &Ctx) -> Result<()> {
        self.0.fetch_add(1, Ordering::SeqCst);
        Ok(())
    }
}

/// A GitHub account.
pub fn user(id: i64, login: &str) -> Object {
    obj! { "id" => id, "login" => login, "type" => "User" }
}
