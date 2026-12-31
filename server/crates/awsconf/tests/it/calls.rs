//! Calls of a client that is made from the configuration.

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use aws_sdk_sts::Client;
use aws_sdk_sts::operation::get_caller_identity::GetCallerIdentityOutput;
use awsconf::{Credentials, ProvideErrorMetadata, SdkConfig};
use bytes::Bytes;
use http::{Request, Response};
use httpc::{Body, Error, testing::Server};

type Answer = Result<Response<Body>, Error>;

const IDENTITY: &str = "<GetCallerIdentityResponse><GetCallerIdentityResult><Account>000000000000</Account>\
    </GetCallerIdentityResult></GetCallerIdentityResponse>";

fn answer(status: u16, body: &'static str) -> Answer {
    Ok(Response::builder().status(status).body(Body::from(body)).unwrap())
}

fn config(client: impl httpc::Client + 'static) -> SdkConfig {
    let credentials = Credentials::new("an-id", "a-key", None, None, "test");
    awsconf::with_credentials("eu-west-1", credentials, awsconf::http_client(client))
}

/// A configuration whose calls are all answered the same way, and how many requests were sent.
fn answering(answer: impl Fn() -> Answer + Send + Sync + 'static) -> (SdkConfig, Arc<AtomicUsize>) {
    let sent = Arc::new(AtomicUsize::new(0));
    let counted = sent.clone();
    let config = config(move |_| {
        counted.fetch_add(1, Ordering::Relaxed);
        std::future::ready(answer())
    });
    (config, sent)
}

type Failure = aws_sdk_sts::error::SdkError<aws_sdk_sts::operation::get_caller_identity::GetCallerIdentityError>;

async fn call(config: &SdkConfig) -> Result<GetCallerIdentityOutput, Failure> {
    Client::new(config).get_caller_identity().send().await
}

#[tokio::test]
async fn a_call_is_signed_for_its_region_and_reads_its_answer() {
    let config = config(async |request: Request<Bytes>| {
        assert_eq!(request.uri().host(), Some("sts.eu-west-1.amazonaws.com"));
        assert_eq!(request.body().as_ref(), b"Action=GetCallerIdentity&Version=2011-06-15");
        let authorization = request.headers()["authorization"].to_str().unwrap();
        assert!(authorization.contains("Credential=an-id/"), "{authorization}");
        assert!(authorization.contains("/eu-west-1/sts/aws4_request"), "{authorization}");
        answer(200, IDENTITY)
    });
    assert_eq!(call(&config).await.unwrap().account(), Some("000000000000"));
}

#[tokio::test]
async fn a_call_reaches_a_local_service_over_the_network() {
    let server = Server::start(async |request: Request<Bytes>| {
        assert_eq!(request.uri().path(), "/");
        answer(200, IDENTITY)
    })
    .await;
    let credentials = Credentials::new("an-id", "a-key", None, None, "test");
    let config = awsconf::with_credentials("eu-west-1", credentials, awsconf::environment_http_client());
    let config = config.to_builder().endpoint_url(server.url()).build();
    assert_eq!(call(&config).await.unwrap().account(), Some("000000000000"));
}

#[tokio::test(start_paused = true)]
async fn a_failed_call_is_repeated_as_often_as_the_configuration_says() {
    let (config, sent) =
        answering(|| answer(503, "<ErrorResponse><Error><Code>Busy</Code></Error></ErrorResponse>"));
    call(&config).await.unwrap_err();
    assert_eq!(sent.swap(0, Ordering::Relaxed), 3);
    for attempts in [1, 2] {
        call(&awsconf::with_attempts(&config, attempts)).await.unwrap_err();
        assert_eq!(sent.swap(0, Ordering::Relaxed), attempts as usize);
    }
}

/// The code of a call with one attempt that is answered so, and whether its outcome is unknown.
async fn failure(answer: impl Fn() -> Answer + Send + Sync + 'static) -> (Option<String>, bool) {
    let (config, _) = answering(answer);
    let error = call(&awsconf::with_attempts(&config, 1)).await.unwrap_err();
    (error.code().map(str::to_owned), awsconf::outcome_unknown(&error))
}

#[tokio::test]
async fn a_service_that_refuses_a_call_says_so_with_a_code() {
    let denied = "<ErrorResponse><Error><Code>AccessDenied</Code><Message>no</Message></Error></ErrorResponse>";
    assert_eq!(failure(move || answer(403, denied)).await, (Some("AccessDenied".into()), false));
}

#[tokio::test]
async fn the_outcome_of_a_call_without_an_answer_is_unknown() {
    let lost = || Err(Error::unanswered(std::io::Error::other("the connection ended")));
    assert_eq!(failure(lost).await, (None, true));
}

#[test]
fn a_request_that_could_not_be_made_did_nothing() {
    assert!(!awsconf::outcome_unknown(&Failure::construction_failure("a member is missing")));
}

#[tokio::test]
async fn an_answer_nobody_can_read_says_nothing_of_the_outcome() {
    assert_eq!(failure(|| answer(200, "<GetCaller")).await, (None, true));
    assert_eq!(failure(|| answer(502, "<html>Bad Gateway</html>")).await, (None, true));
}

#[tokio::test(start_paused = true)]
async fn a_client_with_a_time_limit_stops_waiting_for_an_answer() {
    let config = config(async |_| std::future::pending::<Answer>().await);
    let limits = config.timeout_config().unwrap().to_builder().read_timeout(Duration::from_secs(5)).build();
    let config = awsconf::with_attempts(&config.to_builder().timeout_config(limits).build(), 1);
    let error = tokio::time::timeout(Duration::from_secs(36), call(&config)).await.unwrap().unwrap_err();
    assert_eq!((error.code(), awsconf::outcome_unknown(&error)), (None, true));
}

#[tokio::test(start_paused = true)]
async fn a_call_waits_for_its_answer_as_long_as_its_caller() {
    let config = config(async |_| std::future::pending::<Answer>().await);
    assert!(tokio::time::timeout(Duration::from_secs(3600), call(&config)).await.is_err());
}
