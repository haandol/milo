use std::path::Path;
use std::sync::Mutex;

use async_trait::async_trait;
use awsconf::Credentials;
use base::Result;
use connectors::providerhttp::Client;
use connectors::source::{Credential, Port, Target};
use cstore::{Provider, SourceConnection};
use ctx::Ctx;
use domain::{Code, code_of};
use persistence::{Deployment, Environment, Settings};
use runtime_client::{RecordReader, Target as Runtime};
use telemetry::{Component, Event, Failure, Signal};

use crate::operations::{failure_line, telemetry};
use crate::providers::source_providers;
use crate::settings::{namespace, prices, provider_origins, public_url};
use crate::transport::transport;

pub const REGION: &str = "ap-northeast-1";
pub const ARN: &str = "arn:aws:bedrock-agentcore:ap-northeast-1:111122223333:runtime/milo_code-AbCdEf1234";
pub const REVISION: &str = "0123456789abcdef0123456789abcdef01234567";
pub const TOKEN: &str = "runtime-control-token-of-thirty-two-characters";

pub fn environment(variables: &[(&str, &str)]) -> Environment {
    variables.iter().copied().collect()
}

/// The settings of a component whose data directory is `data_directory`.
pub fn settings(is_production: bool, data_directory: &Path) -> Settings {
    let aws = awsconf::with_credentials(REGION, Credentials::for_tests(), awsconf::environment_http_client());
    let deployment = if is_production {
        Deployment::Production(aws.clone())
    } else {
        Deployment::Development { dynamodb: "http://127.0.0.1:1".to_owned() }
    };
    Settings {
        deployment,
        region: REGION.to_owned(),
        data_directory: data_directory.to_owned(),
        table: "milo-local".to_owned(),
        encryption_key: apitest::KEY.to_owned(),
        artifacts: persistence::Artifacts {
            bucket: "milo-local".to_owned(),
            options: artifacts::Options {
                endpoint: Some("http://127.0.0.1:9006".to_owned()),
                path_style: true,
                ..artifacts::Options::default()
            },
            aws,
        },
    }
}

/// The deployment's records, all but one empty, and which were read.
#[derive(Default)]
pub struct Records {
    pub held: Option<(&'static str, &'static str)>,
    pub read: Mutex<Vec<String>>,
}

#[async_trait]
impl RecordReader for Records {
    async fn read(&self, _: &Ctx, name: &str) -> Result<Option<String>> {
        self.read.lock().unwrap().push(name.to_owned());
        Ok(self.held.filter(|(held, _)| *held == name).map(|(_, value)| value.to_owned()))
    }
}

pub fn code<T>(result: Result<T>) -> Option<Code> {
    result.err().map(|error| code_of(&error))
}

#[test]
fn the_provider_origins_are_those_of_the_urls_that_are_named() {
    let origins = |variables: &[(&str, &str)]| provider_origins(&environment(variables));
    assert_eq!(origins(&[]).unwrap(), ["https://api.github.com", "https://api.linear.app"]);
    let named = " https://API.github.com:443/path , https://codecommit.ap-northeast-1.amazonaws.com";
    let expected = ["https://api.github.com", "https://codecommit.ap-northeast-1.amazonaws.com"];
    assert_eq!(origins(&[("MILO_PROVIDER_ORIGINS", named)]).unwrap(), expected);
    for refused in ["", "api.github.com", "https://api.github.com,"] {
        let origins = origins(&[("MILO_PROVIDER_ORIGINS", refused)]);
        assert_eq!(code(origins), Some(Code::NotReady), "{refused:?}");
    }
}

/// A price has no default, and an empty one is not set.
#[test]
fn a_price_is_a_non_negative_decimal() {
    let names = ["MILO_INPUT_TOKEN_PRICE", "MILO_CACHED_INPUT_TOKEN_PRICE", "MILO_OUTPUT_TOKEN_PRICE"];
    let prices = |variables: &[(&str, &str)]| prices(&environment(variables));
    assert_eq!(prices(&[]).unwrap(), Default::default());
    let hour = "MILO_RUNTIME_HOUR_PRICE";
    let set = prices(&[(names[0], "1.25"), (names[1], "0.125"), (names[2], "10"), (hour, " 0.0895 ")]).unwrap();
    assert_eq!((set.input_per_million, set.cached_input_per_million), (Some(1.25), Some(0.125)));
    assert_eq!((set.output_per_million, set.runtime_per_hour), (Some(10.0), Some(0.0895)));
    let partial = prices(&[(names[0], "1.25"), (names[1], ""), (names[2], "10"), (hour, "0")]).unwrap();
    assert_eq!((partial.cached_input_per_million, partial.runtime_per_hour), (None, Some(0.0)));
    assert!(partial.complete().is_none());
    for refused in ["-1", "1e3", "abc", "1.", ".5", "1,5", "Infinity", "0x10"] {
        for name in names.into_iter().chain([hour]) {
            assert_eq!(code(prices(&[(name, refused)])), Some(Code::NotReady), "{name} {refused}");
        }
    }
}

#[test]
fn a_namespace_the_deployment_could_not_have_is_the_default_one() {
    let named = environment(&[("MILO_NAMESPACE", "milo-dev")]);
    assert_eq!(namespace(&named), "milo-dev");
    for unnamed in [environment(&[]), environment(&[("MILO_NAMESPACE", "Not A Namespace")])] {
        assert_eq!(namespace(&unnamed), "milo");
    }
}

#[tokio::test]
async fn the_public_url_is_absolute_and_in_production_https() {
    let ctx = Ctx::background();
    let read = async |variables: &[(&str, &str)], is_production, records: &Records| {
        public_url(&ctx, &environment(variables), is_production, records).await
    };
    let none = Records::default();
    assert_eq!(read(&[], false, &none).await.unwrap(), "http://127.0.0.1:4310");
    let stated = |url| [("MILO_PUBLIC_URL", url)];
    assert_eq!(read(&stated("https://milo.example"), true, &none).await.unwrap(), "https://milo.example");
    assert_eq!(code(read(&[], true, &none).await), Some(Code::NotReady));
    assert_eq!(code(read(&stated("http://milo.example"), true, &none).await), Some(Code::NotReady));
    for refused in ["milo.example", "", "http://milo example"] {
        assert_eq!(code(read(&stated(refused), false, &none).await), Some(Code::NotReady), "{refused:?}");
    }
    assert_eq!(*none.read.lock().unwrap(), Vec::<String>::new());

    // The API starts before the distribution in front of it exists, so its address comes from a record.
    let recorded = [("MILO_PUBLIC_URL_PARAMETER", "/milo/console/public-url")];
    let console =
        Records { held: Some(("/milo/console/public-url", "https://console.example")), ..Records::default() };
    assert_eq!(read(&recorded, true, &console).await.unwrap(), "https://console.example");
    assert_eq!(*console.read.lock().unwrap(), ["/milo/console/public-url"]);
    assert_eq!(code(read(&recorded, true, &none).await), Some(Code::NotReady));
}

/// The transport of an environment and the records that were read for it.
async fn reached(variables: &[(&str, &str)], settings: &Settings, records: &Records) -> Result<Runtime> {
    let transport = transport(&Ctx::background(), &environment(variables), settings, records).await?;
    Ok(transport.target().clone())
}

#[tokio::test]
async fn production_calls_the_runtime_the_deployment_names() {
    let settings = settings(true, Path::new("/nowhere"));
    let complete =
        [("MILO_RUNTIME_ARN", ARN), ("MILO_RUNTIME_QUALIFIER", "live"), ("MILO_RUNTIME_REVISION", REVISION)];
    let named = Runtime { arn: ARN.to_owned(), qualifier: "live".to_owned(), revision: REVISION.to_owned() };
    let none = Records::default();
    assert_eq!(reached(&complete, &settings, &none).await.unwrap(), named);
    for missing in 0..complete.len() {
        let mut variables = complete.to_vec();
        let (name, _) = variables.remove(missing);
        assert_eq!(code(reached(&variables, &settings, &none).await), Some(Code::NotReady), "without {name}");
        variables.push((name, "  "));
        assert_eq!(code(reached(&variables, &settings, &none).await), Some(Code::NotReady), "a blank {name}");
    }
    assert_eq!(*none.read.lock().unwrap(), Vec::<String>::new());

    let records = Records { held: Some(("/milo/runtime-arn", ARN)), ..Records::default() };
    let mut recorded = complete;
    recorded[0] = ("MILO_RUNTIME_ARN_PARAMETER", "/milo/runtime-arn");
    assert_eq!(reached(&recorded, &settings, &records).await.unwrap(), named);
    assert_eq!(*records.read.lock().unwrap(), ["/milo/runtime-arn"]);
}

#[tokio::test]
async fn development_calls_its_own_host_with_the_token_it_keeps() {
    let directory = tempfile::tempdir().unwrap();
    let settings = settings(false, directory.path());
    let records = Records::default();
    assert_eq!(code(reached(&[], &settings, &records).await), Some(Code::NotReady));
    std::fs::write(directory.path().join("runtime-token"), format!("{TOKEN}\n")).unwrap();
    let local = |arn: &str, revision: &str| Runtime {
        arn: arn.to_owned(),
        qualifier: "local".to_owned(),
        revision: revision.to_owned(),
    };
    let default = local("local:127.0.0.1:8086", &"0".repeat(40));
    assert_eq!(reached(&[], &settings, &records).await.unwrap(), default);
    let compose = [("MILO_RUNTIME_URL", "http://runtime:8080"), ("MILO_RUNTIME_REVISION", REVISION)];
    assert_eq!(reached(&compose, &settings, &records).await.unwrap(), local("local:runtime:8080", REVISION));
    assert_eq!(*records.read.lock().unwrap(), Vec::<String>::new());
}

/// Each adapter checks the connection's origin against the allowed ones before it sends anything.
#[tokio::test]
async fn each_provider_is_routed_to_its_adapter() {
    let origins = ["https://api.github.com", "https://codecommit.ap-northeast-1.amazonaws.com"].map(str::to_owned);
    let unsent = |_: http::Request<bytes::Bytes>| async { panic!("a request was sent") };
    let http = Client::new(std::sync::Arc::new(unsent), origins.to_vec(), false);
    let settings = settings(true, Path::new("/nowhere"));
    let providers = source_providers(http.into(), &origins, &settings).await.unwrap();
    let probed = async |provider, origin: &str| {
        let connection = SourceConnection {
            origin: origin.to_owned(),
            repository: "team-repository".to_owned(),
            branch: "main".to_owned(),
            ..SourceConnection::new(provider)
        };
        let credential = Credential { token: "x".to_owned(), username: None };
        code(providers.probe(&Ctx::background(), Target::from(&connection), &credential).await)
    };
    for provider in [Provider::Github, Provider::Codecommit] {
        assert_eq!(probed(provider, "https://elsewhere.example").await, Some(Code::InvalidInput), "{provider:?}");
    }
    assert_eq!(probed(Provider::Gitlab, "https://gitlab.com").await, Some(Code::NotReady));
}

#[test]
fn only_production_exports_telemetry() {
    let exported = |is_production, variables: &[(&str, &str)]| {
        let settings = settings(is_production, Path::new("/nowhere"));
        let port = telemetry(&environment(variables), &settings, Component::Api, std::sync::Arc::new(|_| {}));
        let port = port.unwrap();
        (port.enabled(), port.region().map(str::to_owned), port.namespace().map(str::to_owned))
    };
    let named = [("MILO_NAMESPACE", "milo-dev")];
    assert_eq!(exported(false, &named), (false, None, None));
    assert_eq!(exported(true, &named), (true, Some(REGION.to_owned()), Some("milo-dev".to_owned())));
    assert_eq!(exported(true, &[("MILO_TELEMETRY", "off")]), (false, None, None));
}

#[test]
fn a_request_cloudwatch_does_not_take_is_logged_by_event_and_code() {
    let failure =
        Failure { event: Event::Rejected, signal: Signal::Traces, status: Some(400), at: 1_700_000_000_123 };
    let line = r#"{"log":"milo_operations","event":"telemetry.rejected","at":1700000000123,"code":"traces.400"}"#;
    assert_eq!(failure_line(failure), format!("{line}\n"));
}
