testmods::dir!("tests/it");

use std::sync::{Arc, Mutex};

use base::system_now;
use base64::Engine;
use base64::prelude::BASE64_STANDARD;
use bytes::Bytes;
use cruntime::{Record, RuntimeStart, RuntimeStartInput, RuntimeStartOperation, RuntimeStartOutput};
use domain::{Code, code_of};
use http::{Method, Request, Response};
use httpc::Body;
use httpc::testing::Server;
use jsjson::{Object, Value, arr};
use rt_grants::{DevelopmentObjectStore, Options};
use sha2::{Digest, Sha256};

const REVISION: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";

const HOUR: i64 = 3_600_000;

fn digest(bytes: impl AsRef<[u8]>) -> String {
    hex::encode(Sha256::digest(bytes))
}

/// The registered checks of one fixed head, a valid runtime input.
fn payload() -> String {
    let file = Object::new()
        .with("path", "answer.txt")
        .with("content", "before")
        .with("digest", digest("before"))
        .with("encoding", "utf8")
        .with("kind", "text")
        .with("reason", Value::Null)
        .with("mode", "100644");
    let snapshot = Object::new().with("sha", REVISION).with("complete", true).with("files", arr![file]);
    let check = Object::new().with("name", "actual answer").with("command", arr!["true"]);
    let input = Object::new().with("kind", "check").with("snapshot", snapshot).with("checks", arr![check]);
    input.with("remainingMs", 5_000).to_json()
}

/// A POST policy as its base64 text.
fn policy(expires_at: i64, conditions: Vec<Value>) -> String {
    let expiration = js::iso_string(expires_at as f64);
    BASE64_STANDARD.encode(Object::new().with("expiration", expiration).with("conditions", conditions).to_json())
}

fn one(name: &str, value: &str) -> Value {
    Object::new().with(name, value).into()
}

/// The code of what was refused.
fn refusal<T>(result: base::Result<T>) -> Option<Code> {
    result.err().map(|error| code_of(&error))
}

/// A local object store with the signed input and output grants of the job `work-001`.
struct Store {
    server: Server,
    state: Arc<State>,
    start: RuntimeStart,
    grants: Options,
}

#[derive(Default)]
struct State {
    object: Mutex<Bytes>,
    reads: Mutex<usize>,
    uploads: Mutex<Vec<Upload>>,
}

/// An upload the store received.
struct Upload {
    /// The names and values of the form's fields, in the order they arrived.
    fields: Vec<(String, String)>,
    file: Bytes,
}

impl Store {
    async fn start() -> Store {
        Store::with(None, false).await
    }

    /// A store that keeps its objects under a bucket's path when one is named, and that closes the connection of an
    /// upload it received when that is asked for.
    async fn with(bucket: Option<&str>, loses_answers: bool) -> Store {
        let state = Arc::new(State::default());
        *state.object.lock().unwrap() = payload().into();
        let prefix = bucket.map(|bucket| format!("/{bucket}")).unwrap_or_default();
        let root = if prefix.is_empty() { "/".to_owned() } else { prefix.clone() };
        let (served, objects, uploads) = (state.clone(), format!("{prefix}/jobs/"), root.clone());
        let server = Server::start(move |request: Request<Bytes>| {
            let answer = served.answer(&request, &objects, &uploads, loses_answers);
            async move { answer }
        })
        .await;
        let origin = server.url();
        let expires_at = system_now() + HOUR;
        let mut conditions =
            vec![one("key", "jobs/work-001/output.json"), arr!["content-length-range", 0, 1_000_000]];
        conditions.extend(bucket.map(|bucket| one("bucket", bucket)));
        let input = payload();
        let start = RuntimeStart {
            version: 1,
            expected_revision: REVISION.to_owned(),
            work_id: "work-001".to_owned(),
            input: RuntimeStartInput {
                url: format!("{origin}{prefix}/jobs/work-001/input.json"),
                sha256: digest(&input),
                bytes: input.len() as i64,
                expires_at,
            },
            output: RuntimeStartOutput {
                url: format!("{origin}{root}"),
                expires_at,
                max_bytes: 1_000_000,
                fields: Record::from([
                    ("key", "jobs/work-001/output.json".to_owned()),
                    ("Policy", policy(expires_at, conditions)),
                ]),
            },
            ..RuntimeStart::new(RuntimeStartOperation::Start)
        };
        let development_object_store =
            bucket.map(|bucket| DevelopmentObjectStore { origin: origin.to_owned(), bucket: bucket.to_owned() });
        let grants = Options { allow_local_test_urls: true, development_object_store, ..Options::default() };
        Store { server, state, start, grants }
    }

    fn set_object(&self, object: impl Into<Bytes>) {
        *self.state.object.lock().unwrap() = object.into();
    }

    fn reads(&self) -> usize {
        *self.state.reads.lock().unwrap()
    }

    fn uploads(&self) -> usize {
        self.state.uploads.lock().unwrap().len()
    }
}

impl State {
    fn answer(
        &self,
        request: &Request<Bytes>,
        objects: &str,
        root: &str,
        loses_answers: bool,
    ) -> Result<Response<Body>, httpc::Error> {
        let status = |status: u16| Response::builder().status(status).body(Body::empty()).unwrap();
        let path = request.uri().path();
        if request.method() == Method::GET && path.starts_with(objects) {
            *self.reads.lock().unwrap() += 1;
            return Ok(Response::new(Body::from(self.object.lock().unwrap().clone())));
        }
        if request.method() != Method::POST || path != root {
            return Ok(status(404));
        }
        self.uploads.lock().unwrap().push(read_form(request));
        if loses_answers { Err(httpc::Error::unanswered(base::err!("closed"))) } else { Ok(status(204)) }
    }
}

/// Reads a form of fields and one JSON file, as a server does by the boundary its content type states.
fn read_form(request: &Request<Bytes>) -> Upload {
    let content_type = request.headers()["content-type"].to_str().unwrap();
    let boundary = content_type.strip_prefix("multipart/form-data; boundary=").unwrap();
    let body = std::str::from_utf8(request.body()).unwrap();
    let body = body.strip_suffix(&format!("\r\n--{boundary}--\r\n")).unwrap();
    let body = format!("\r\n{body}");
    let delimiter = format!("\r\n--{boundary}\r\n");
    let mut parts = body.split(&delimiter);
    assert_eq!(parts.next(), Some(""));
    let mut parts: Vec<(&str, &str)> = parts.map(|part| part.split_once("\r\n\r\n").unwrap()).collect();
    let (head, file) = parts.pop().unwrap();
    assert_eq!(
        head,
        "Content-Disposition: form-data; name=\"file\"; filename=\"output.json\"\r\nContent-Type: application/json"
    );
    let name = |head: &str| {
        let name = head.strip_prefix("Content-Disposition: form-data; name=\"").unwrap();
        name.strip_suffix('"').unwrap().to_owned()
    };
    let fields = parts.into_iter().map(|(head, value)| (name(head), value.to_owned())).collect();
    Upload { fields, file: Bytes::copy_from_slice(file.as_bytes()) }
}
