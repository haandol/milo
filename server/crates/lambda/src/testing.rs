//! The Runtime API for tests of a program that runs as a Lambda function.

use std::collections::VecDeque;
use std::process::Output;
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use bytes::Bytes;
use http::{Method, Request, Response, StatusCode};
use httpc::testing::Server;
use httpc::{Body, Error};
use tokio::process::Command;

/// Runs the program as a function that gets `events`, each with `time`, until no event is left. Answers what it told the
/// Runtime API, in order, and how it ended.
pub async fn invoke(program: &mut Command, events: &[&str], time: Duration) -> (Vec<Request<Bytes>>, Output) {
    let events: VecDeque<(usize, String)> = events.iter().map(|event| event.to_string()).enumerate().collect();
    let events = Mutex::new(events);
    let told = Arc::new(Mutex::new(Vec::new()));
    let heard = told.clone();
    let server = Server::start(move |request: Request<Bytes>| {
        let answer = if request.method() == Method::GET {
            assert_eq!(request.uri().path(), "/2018-06-01/runtime/invocation/next");
            let next = events.lock().unwrap().pop_front();
            next.map(|(number, event)| {
                #[expect(clippy::disallowed_methods, reason = "the invocation's end")]
                let deadline = SystemTime::now().duration_since(UNIX_EPOCH).unwrap() + time;
                Response::builder()
                    .header("lambda-runtime-aws-request-id", format!("id-{number}"))
                    .header("lambda-runtime-deadline-ms", deadline.as_millis().to_string())
                    .body(Body::from(event))
                    .unwrap()
            })
        } else {
            heard.lock().unwrap().push(request);
            Some(Response::builder().status(StatusCode::ACCEPTED).body(Body::empty()).unwrap())
        };
        std::future::ready(answer.ok_or_else(|| Error::unanswered(std::io::Error::other("no event is left"))))
    })
    .await;
    let output = program
        .env("AWS_LAMBDA_RUNTIME_API", server.url().strip_prefix("http://").unwrap())
        .env("AWS_LAMBDA_FUNCTION_NAME", "a-function")
        .env("AWS_LAMBDA_FUNCTION_VERSION", "1")
        .env("AWS_LAMBDA_FUNCTION_MEMORY_SIZE", "128")
        .output()
        .await
        .unwrap();
    let told = std::mem::take(&mut *told.lock().unwrap());
    (told, output)
}
