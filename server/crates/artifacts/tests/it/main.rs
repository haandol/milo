//! What the bucket keeps and grants, against answers given in place of S3 and against a real store.

testmods::dir!("tests/it");

use std::sync::{Arc, Mutex};

use artifacts::{Artifacts, Options};
use awsconf::{Credentials, SdkConfig};
use bytes::Bytes;
use domain::Code;
use http::{Request, Response};
use httpc::Body;
use jsjson::Object;

/// Answers the requests to the bucket in place of the network and records them.
#[derive(Clone, Default)]
struct Provider {
    requests: Arc<Mutex<Vec<Request<Bytes>>>>,
}

impl Provider {
    /// The configuration of clients whose requests `answer` answers; it is told how many were made before.
    fn config(
        &self,
        region: &str,
        credentials: Credentials,
        answer: impl Fn(&Request<Bytes>, usize) -> Response<Body> + Send + Sync + 'static,
    ) -> SdkConfig {
        let requests = self.requests.clone();
        let client = awsconf::http_client(move |request: Request<Bytes>| {
            let mut requests = requests.lock().unwrap();
            let answer = answer(&request, requests.len());
            requests.push(request);
            async { Ok(answer) }
        });
        awsconf::with_credentials(region, credentials, client)
    }

    /// The bucket of a development store whose requests `answer` answers.
    fn artifacts(
        &self,
        answer: impl Fn(&Request<Bytes>, usize) -> Response<Body> + Send + Sync + 'static,
    ) -> Artifacts {
        let config = self.config("us-east-1", credentials(None), answer);
        let endpoint = Some("http://127.0.0.1:1".to_owned());
        Artifacts::new("milo-fixture", &config, Options { endpoint, path_style: true, ..Options::default() })
            .unwrap()
    }

    /// What was asked: the method, and the path with its query.
    fn asked(&self) -> Vec<(String, String)> {
        let requests = self.requests.lock().unwrap();
        requests.iter().map(|request| (request.method().to_string(), request.uri().to_string())).collect()
    }

    fn count(&self) -> usize {
        self.requests.lock().unwrap().len()
    }
}

fn credentials(session: Option<&str>) -> Credentials {
    Credentials::new("test-only", "test-only", session.map(str::to_owned), None, "test")
}

fn answer(status: u16, headers: &[(&str, &str)], body: &str) -> Response<Body> {
    let mut answer = Response::builder().status(status);
    for (name, value) in headers {
        answer = answer.header(*name, *value);
    }
    answer.body(Body::from(Bytes::from(body.to_owned()))).unwrap()
}

/// An object written or read, at this version.
fn at_version(version: &str) -> Response<Body> {
    answer(200, &[("x-amz-version-id", version)], "")
}

fn refused(status: u16, code: &str) -> Response<Body> {
    let body = format!(
        r#"<?xml version="1.0" encoding="UTF-8"?><Error><Code>{code}</Code><Message>not exposed</Message></Error>"#
    );
    answer(status, &[("content-type", "application/xml")], &body)
}

/// The category of a failure.
fn code<T>(result: base::Result<T>) -> Option<Code> {
    result.err().map(|error| domain::code_of(&error))
}

fn fixture(name: &str) -> Object {
    let path = format!("{}/testdata/{name}", env!("CARGO_MANIFEST_DIR"));
    jsjson::parse_bytes(&std::fs::read(path).unwrap()).unwrap().as_object().unwrap().clone()
}
