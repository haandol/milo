//! The Bedrock backend, with a double for AWS.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use awsconf::{Credentials, ProvideCredentials};
use bytes::Bytes;
use ctx::{Canceled, Ctx};
use domain::{Code, code_of};
use http::{Method, Request, Response};
use httpc::Body;
use rt_gateway::Backend;
use rt_gateway::bedrock::{DEFAULT_MODEL, Model};
use serde_json::json;

use crate::support::answer;

const REGION: &str = "ap-northeast-2";

/// An identity that counts how often it is asked for.
#[derive(Clone, Debug, Default)]
struct Identity(Arc<AtomicUsize>);

impl ProvideCredentials for Identity {
    fn provide_credentials<'a>(&'a self) -> aws_credential_types::provider::future::ProvideCredentials<'a>
    where
        Self: 'a,
    {
        self.0.fetch_add(1, Ordering::Relaxed);
        let (id, secret, session) = ("fixture-access-key", "fixture-secret", "fixture-session".to_owned());
        aws_credential_types::provider::future::ProvideCredentials::ready(Ok(Credentials::new(
            id,
            secret,
            Some(session),
            None,
            "fixture",
        )))
    }
}

/// Answers in place of AWS and keeps the requests: those for the inference profile with `profile`, the first one for a
/// response with a response, and every later one with a redirect.
#[derive(Clone)]
struct Aws {
    requests: Arc<Mutex<Vec<Request<Bytes>>>>,
    profile: (u16, String),
}

impl Aws {
    fn with_profile(status: u16, body: impl ToString) -> Aws {
        Aws { requests: Arc::default(), profile: (status, body.to_string()) }
    }

    /// Its only profile is this one.
    fn of(id: &str, status: &str) -> Aws {
        let arn = format!("arn:aws:bedrock:{REGION}:000000000000:inference-profile/{id}");
        Aws::with_profile(
            200,
            json!({
                "inferenceProfileId": id, "inferenceProfileName": "fixture", "inferenceProfileArn": arn,
                "status": status, "type": "SYSTEM_DEFINED", "models": [],
            }),
        )
    }

    fn requests(&self) -> Vec<Request<Bytes>> {
        self.requests.lock().unwrap().clone()
    }

    /// The backend for the default model.
    fn model(&self, identity: &Identity) -> Model {
        let aws = self.clone();
        let client = move |request: Request<Bytes>| std::future::ready(Ok(aws.answer(request)));
        Model::with_identity(REGION, DEFAULT_MODEL, identity.clone(), Arc::new(client)).unwrap()
    }

    fn answer(&self, request: Request<Bytes>) -> Response<Body> {
        let is_profile = request.uri().path().starts_with("/inference-profiles/");
        let mut requests = self.requests.lock().unwrap();
        let is_first = !requests.iter().any(|request| request.method() == Method::POST);
        requests.push(request);
        if is_profile {
            let mut answered = answer("application/json", self.profile.1.clone());
            *answered.status_mut() = self.profile.0.try_into().unwrap();
            answered
        } else if is_first {
            answer("application/json", r#"{"output":[]}"#)
        } else {
            let to = "https://attacker.example/responses";
            Response::builder().status(302).header("location", to).body(Body::empty()).unwrap()
        }
    }
}

#[tokio::test]
async fn signs_the_exact_responses_endpoint_of_the_region_with_credentials_it_asks_for_each_time() {
    let (ctx, identity, aws) = (Ctx::background(), Identity::default(), Aws::of(DEFAULT_MODEL, "ACTIVE"));
    let model = aws.model(&identity);
    assert_eq!(identity.0.load(Ordering::Relaxed), 0);
    model.probe(&ctx).await.unwrap();
    let requests = aws.requests();
    let [probe] = requests.as_slice() else { panic!("{requests:?}") };
    let profile = format!("https://bedrock.{REGION}.amazonaws.com/inference-profiles/{DEFAULT_MODEL}");
    assert_eq!((probe.method(), probe.uri().to_string()), (&Method::GET, profile));

    let asked = identity.0.load(Ordering::Relaxed);
    let body = Bytes::from(format!(r#"{{"model":"{DEFAULT_MODEL}","input":[]}}"#));
    let answered = model.respond(&ctx, body.clone()).await.unwrap();
    assert_eq!(answered.into_body().read_all(100).await.unwrap(), r#"{"output":[]}"#);
    assert_eq!(identity.0.load(Ordering::Relaxed), asked + 1);
    let signed = aws.requests().pop().unwrap();
    let endpoint = format!("https://bedrock-runtime.{REGION}.amazonaws.com/openai/v1/responses");
    assert_eq!((signed.method(), signed.uri().to_string()), (&Method::POST, endpoint));
    assert_eq!(signed.body(), &body);
    let header = |name: &str| signed.headers()[name].to_str().unwrap();
    assert_eq!(header("content-type"), "application/json");
    assert_eq!(header("x-amz-security-token"), "fixture-session");
    let authorization = header("authorization");
    assert!(authorization.starts_with("AWS4-HMAC-SHA256 Credential=fixture-access-key/"), "{authorization}");
    assert!(authorization.contains(&format!("/{REGION}/bedrock/aws4_request")), "{authorization}");
    assert!(authorization.contains("x-amz-content-sha256") && !authorization.contains("fixture-secret"));

    // A redirect is answered as it is and never followed.
    assert_eq!(model.respond(&ctx, body).await.unwrap().status(), 302);
    assert_eq!((aws.requests().len(), identity.0.load(Ordering::Relaxed)), (3, asked + 2));
}

#[tokio::test]
async fn serves_the_openai_profile_of_the_installation_and_no_other_model() {
    let backend = |region: &str, model: &str| {
        let client = |_: Request<Bytes>| std::future::pending::<Result<Response<Body>, httpc::Error>>();
        Model::with_identity(region, model, Identity::default(), Arc::new(client))
    };
    for (region, model) in [
        (REGION, "us.openai.gpt-6.2"),
        ("ap-southeast-2", "apac.openai.gpt-6.2"),
        ("us-gov-west-1", "us-gov.openai.gpt-6.2"),
    ] {
        assert_eq!(backend(region, model).unwrap().model(), model);
    }
    for (region, model) in [
        (REGION, "openai.gpt-6.2"),
        (REGION, "another-model"),
        (REGION, "global.anthropic.claude"),
        (REGION, "global.openai.gpt-6.2\n"),
        ("", DEFAULT_MODEL),
        ("ap-northeast-2.attacker.example/", DEFAULT_MODEL),
    ] {
        let error = backend(region, model).err().unwrap();
        assert_eq!(code_of(&error), Code::NotReady, "{model} in {region}");
        let error = Model::new(region, model).await.err().unwrap();
        assert_eq!(code_of(&error), Code::NotReady, "{model} in {region}");
    }
    // The identity of the environment is not asked for before a request needs it.
    assert_eq!(Model::new(REGION, DEFAULT_MODEL).await.unwrap().model(), DEFAULT_MODEL);
}

#[tokio::test]
async fn a_profile_that_is_not_confirmed_in_one_attempt_is_unavailable() {
    for aws in [
        Aws::of(DEFAULT_MODEL, "INACTIVE"),
        Aws::of("global.openai.gpt-6.2", "ACTIVE"),
        Aws::with_profile(200, "{}"),
        Aws::with_profile(503, r#"{"message":"unavailable"}"#),
    ] {
        let error = aws.model(&Identity::default()).probe(&Ctx::background()).await.unwrap_err();
        assert_eq!(code_of(&error), Code::ToolUnavailable, "{:?}", aws.profile);
        assert_eq!(aws.requests().len(), 1, "{:?}", aws.profile);
    }
}

#[tokio::test]
async fn nothing_is_signed_or_sent_for_a_request_that_was_cancelled() {
    let (identity, aws) = (Identity::default(), Aws::of(DEFAULT_MODEL, "ACTIVE"));
    let (ctx, work) = Ctx::background().with_cancel();
    work.cancel();
    let error = aws.model(&identity).respond(&ctx, "xxxx".into()).await.unwrap_err();
    assert!(error.is(&Canceled), "{error:?}");
    assert_eq!((identity.0.load(Ordering::Relaxed), aws.requests().len()), (0, 0));
}
