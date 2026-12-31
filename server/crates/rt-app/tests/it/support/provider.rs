//! The job's object store and the model provider behind one loopback port.

use std::sync::{Arc, Mutex};

use bytes::Bytes;
use http::header::{AUTHORIZATION, CONTENT_TYPE};
use http::{Method, Request, Response};
use httpc::Body;
use httpc::testing::Server;
use tokio_util::sync::CancellationToken;

pub struct Provider {
    server: Server,
    received: Arc<Received>,
}

#[derive(Default)]
struct Received {
    /// The object every input URL reads.
    input: Mutex<String>,
    reads: Mutex<usize>,
    uploads: Mutex<Vec<String>>,
    /// The path and the authorization of each model request.
    model_requests: Mutex<Vec<(String, String)>>,
}

impl Provider {
    pub async fn start(
        input: &str,
        bucket: Option<&str>,
        loses_answers: bool,
        (upload_gate, model_gate): (CancellationToken, CancellationToken),
    ) -> Provider {
        let received = Arc::new(Received { input: Mutex::new(input.to_owned()), ..Received::default() });
        let root = bucket.map(|bucket| format!("/{bucket}")).unwrap_or_default();
        let seen = received.clone();
        let server = Server::start(move |request: Request<Bytes>| {
            let answer = seen.answer(&request, &root);
            let is_of_model = request.uri().path().starts_with("/v1/");
            let is_upload = request.method() == Method::POST && !is_of_model;
            let (upload_gate, model_gate) = (upload_gate.clone(), model_gate.clone());
            async move {
                if is_of_model {
                    model_gate.cancelled().await;
                }
                if is_upload {
                    upload_gate.cancelled().await;
                    if loses_answers {
                        return Err(httpc::Error::unanswered(base::err!("closed")));
                    }
                }
                Ok(answer)
            }
        })
        .await;
        Provider { server, received }
    }

    pub fn url(&self) -> &str {
        self.server.url()
    }

    pub fn set_input(&self, input: String) {
        *self.received.input.lock().unwrap() = input;
    }

    /// How often the input was read.
    pub fn reads(&self) -> usize {
        *self.received.reads.lock().unwrap()
    }

    /// The files that arrived.
    pub fn uploads(&self) -> Vec<String> {
        self.received.uploads.lock().unwrap().clone()
    }

    pub fn model_requests(&self) -> Vec<(String, String)> {
        self.received.model_requests.lock().unwrap().clone()
    }
}

impl Received {
    fn answer(&self, request: &Request<Bytes>, root: &str) -> Response<Body> {
        let json = |text: String| {
            Response::builder().header(CONTENT_TYPE, "application/json").body(Body::from(text)).unwrap()
        };
        let status = |status: u16| Response::builder().status(status).body(Body::empty()).unwrap();
        let path = request.uri().path();
        let is_upload_root = path == if root.is_empty() { "/" } else { root };
        if request.method() == Method::GET && path.starts_with(&format!("{root}/jobs/")) {
            *self.reads.lock().unwrap() += 1;
            return json(self.input.lock().unwrap().clone());
        }
        if request.method() == Method::POST && is_upload_root {
            self.uploads.lock().unwrap().push(uploaded_file(request));
            return status(204);
        }
        let answer = match path {
            "/v1/models/fixture-model" => r#"{"id":"fixture-model"}"#,
            "/v1/responses" => r#"{"id":"fixture-response","usage":{"input_tokens":120,"output_tokens":30}}"#,
            _ => return status(404),
        };
        let authorization = request.headers()[AUTHORIZATION].to_str().unwrap();
        self.model_requests.lock().unwrap().push((path.to_owned(), authorization.to_owned()));
        json(answer.to_owned())
    }
}

/// The form's part named `file`, its last one.
fn uploaded_file(request: &Request<Bytes>) -> String {
    let content_type = request.headers()[CONTENT_TYPE].to_str().unwrap();
    let boundary = content_type.strip_prefix("multipart/form-data; boundary=").unwrap();
    let form = std::str::from_utf8(request.body()).unwrap();
    let form = form.strip_suffix(&format!("\r\n--{boundary}--\r\n")).unwrap();
    let (_, part) = form.rsplit_once(&format!("--{boundary}\r\n")).unwrap();
    let (head, file) = part.split_once("\r\n\r\n").unwrap();
    assert!(head.contains("name=\"file\""), "{head}");
    file.to_owned()
}
