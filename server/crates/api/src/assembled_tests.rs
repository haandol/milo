use std::sync::{Arc, Mutex};

use apptest::{ADMIN_TOKEN, Installation, Setup};
use artifacts::Artifacts;
use async_trait::async_trait;
use awsconf::Credentials;
use base::Result;
use bytes::Bytes;
use config::Platform;
use ctx::Ctx;
use domain::{Code, code_of};
use http::Response;
use httpapp::{Headers, Method, Request};
use httpc::Body;
use jsjson::obj;
use persistence::{Deployment, Environment, Settings};
use runtime_client::RecordReader;
use storetest::Table;
use telemetry::Component;

use crate::assembled::app;

const VARIABLES: [(&str, &str); 9] = [
    ("MILO_RUNTIME_ARN", "arn:aws:bedrock-agentcore:ap-northeast-1:111122223333:runtime/milo_code-AbCdEf1234"),
    ("MILO_RUNTIME_QUALIFIER", "live"),
    ("MILO_RUNTIME_REVISION", "0123456789abcdef0123456789abcdef01234567"),
    ("MILO_PUBLIC_URL", "https://milo.example"),
    ("MILO_COGNITO_ISSUER", "https://cognito-idp.ap-northeast-1.amazonaws.com/ap-northeast-1_pool"),
    ("MILO_COGNITO_CLIENT_ID_PARAMETER", "/milo/console/client-id"),
    ("MILO_COGNITO_DOMAIN", "https://sign-in.milo.example"),
    ("MILO_OPERATOR_SUBJECTS", "operator-1,,operator-2"),
    ("MILO_AGENT_CLIENT_ID", "an-agent-of-no-subject"),
];

/// The record of the client people sign in with.
struct SignInClient;

#[async_trait]
impl RecordReader for SignInClient {
    async fn read(&self, _: &Ctx, name: &str) -> Result<Option<String>> {
        Ok((name == "/milo/console/client-id").then(|| "a-client".to_owned()))
    }
}

/// What a production platform asked of AWS.
type Asked = Arc<Mutex<Vec<http::Request<Bytes>>>>;

/// A production platform whose AWS accepts everything.
async fn platform(table: &Table, environment: &Environment) -> (Platform, Asked) {
    let asked = Asked::default();
    let heard = asked.clone();
    let accepts = move |request: http::Request<Bytes>| {
        heard.lock().unwrap().push(request);
        std::future::ready(Ok(Response::new(Body::from(r#"{"FailedEntryCount":0}"#))))
    };
    let aws = awsconf::with_credentials("ap-northeast-1", Credentials::for_tests(), awsconf::http_client(accepts));
    let options = artifacts::Options::default();
    let artifacts = Arc::new(Artifacts::new("milo", &aws, options.clone()).unwrap());
    let settings = Settings {
        deployment: Deployment::Production(aws.clone()),
        region: "ap-northeast-1".to_owned(),
        data_directory: "/nowhere".into(),
        table: table.name.clone(),
        encryption_key: apitest::KEY.to_owned(),
        artifacts: persistence::Artifacts { bucket: "milo".to_owned(), options, aws },
    };
    let options = config::Options::new(Component::Api);
    let (ctx, store) = (Ctx::background(), apitest::store(table));
    let records = Arc::new(SignInClient);
    let platform = config::assemble(&ctx, environment, settings, store, artifacts, records, options).await.unwrap();
    (platform, asked)
}

/// A request of the browser whose session the operator of an [`Installation`] has.
fn request(method: Method, path: &str, body: &str) -> Request {
    let headers = [
        ("content-type", "application/json".to_owned()),
        ("cookie", format!("milo_session={ADMIN_TOKEN}")),
        ("origin", "https://milo.example".to_owned()),
    ];
    let headers: Headers = headers.into_iter().map(|(name, value)| (name.to_owned(), value)).collect();
    Request::new(method, path, headers, body.to_owned())
}

#[tokio::test]
async fn production_signs_people_in_with_cognito_alone() {
    let Some(table) = Table::create().await else { return };
    let ctx = Ctx::background();
    let environment: Environment = VARIABLES.into_iter().collect();
    let (platform, _) = platform(&table, &environment).await;
    let app = app(&ctx, &environment, &platform).await.unwrap();
    let answered = async |method, path: &str, body: &str| app.serve(&ctx, request(method, path, body)).await;
    let mode = answered(Method::GET, "/api/auth/config", "").await;
    assert_eq!((mode.status, &*mode.body), (200, br#"{"mode":"cognito"}"#.as_slice()));
    let local = answered(Method::POST, "/api/session", r#"{"token":"a-token"}"#).await;
    assert_eq!(local.status, 403);
    let login = answered(Method::GET, "/api/auth/login", "").await;
    let location = login.header("location").unwrap();
    assert!(location.starts_with("https://sign-in.milo.example/oauth2/authorize?"), "{location}");
    assert!(location.contains("client_id=a-client&"), "{location}");
    platform.close(&ctx).await.unwrap();
}

#[tokio::test]
async fn production_does_not_start_without_its_sign_in() {
    let Some(table) = Table::create().await else { return };
    let ctx = Ctx::background();
    let complete: Environment = VARIABLES.into_iter().collect();
    let (platform, _) = platform(&table, &complete).await;
    for missing in ["MILO_COGNITO_ISSUER", "MILO_COGNITO_CLIENT_ID_PARAMETER", "MILO_COGNITO_DOMAIN"] {
        let environment: Environment = VARIABLES.into_iter().filter(|(name, _)| *name != missing).collect();
        let refused = app(&ctx, &environment, &platform).await.err().map(|error| code_of(&error));
        assert_eq!(refused, Some(Code::NotReady), "without {missing}");
    }
}

/// The dispatcher hears of a change of the work list at once. Signing out is no such change.
#[tokio::test]
async fn production_announces_a_change_of_the_work_list_as_the_installation() {
    let Some(installation) = Installation::new(Setup::default()).await else { return };
    let project = installation.create_project("Orders", "team/orders").await;
    let environment = VARIABLES.into_iter().chain([("MILO_NAMESPACE", "milo-prod")]).collect();
    let (platform, asked) = platform(&installation.table, &environment).await;
    let ctx = Ctx::background();
    let app = app(&ctx, &environment, &platform).await.unwrap();
    let path = format!("/api/projects/{}", project.text("id"));
    let pause = obj! { "status" => "paused", "revision" => project.number("revision").unwrap() }.to_json();
    let paused = app.serve(&ctx, request(Method::PATCH, &path, &pause)).await;
    assert_eq!(paused.status, 200, "{:?}", paused.body);
    let signed_out = app.serve(&ctx, request(Method::DELETE, "/api/session", "")).await;
    assert!(signed_out.status < 300, "{:?}", signed_out.body);
    let asked = asked.lock().unwrap();
    let [announcement] = asked.as_slice() else { panic!("{asked:?}") };
    assert_eq!(announcement.headers()["x-amz-target"], "AWSEvents.PutEvents");
    let announcement = std::str::from_utf8(announcement.body()).unwrap();
    assert!(announcement.contains(r#"\"namespace\":\"milo-prod\""#), "{announcement}");
}
