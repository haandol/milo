use std::sync::Arc;
use std::sync::atomic::{AtomicI64, Ordering};

use artifacts::{Artifacts, Options, Prepared};
use awsconf::Credentials;
use bytes::Bytes;
use cruntime::{INPUT_MAX_BYTES, RuntimeStart, RuntimeStartInput, RuntimeStartOutput};
use ctx::Ctx;
use domain::Code;
use jsjson::{Object, Value};
use rt_grants::{DevelopmentObjectStore, validate_grants};

use crate::{Provider, at_version, code, credentials, fixture, refused};

const SIGNED: i64 = 1_796_472_154_640;
const HOUR: i64 = 60 * 60 * 1000;

/// A clock that is `step` later each time it is read.
fn stepping(from: i64, step: i64) -> Arc<dyn Fn() -> i64 + Send + Sync> {
    let next = AtomicI64::new(from);
    Arc::new(move || next.fetch_add(step, Ordering::Relaxed))
}

fn read<T: serde::de::DeserializeOwned>(value: &Value) -> T {
    jsjson::from_value(value.clone()).unwrap()
}

#[tokio::test]
async fn grants_are_the_recorded_signatures_byte_for_byte() {
    let recorded = fixture("typescript-artifacts.json");
    let clock = recorded.number("clock").unwrap() as i64;
    let later = recorded.number("postSigning").unwrap() as i64 - clock;
    for case in recorded.array("cases").unwrap() {
        let case = case.as_object().unwrap();
        let options = case.object("options").unwrap();
        let keys = options.object("credentials").unwrap();
        let session = keys.string("sessionToken").map(|token| token.lossy().into_owned());
        let signing =
            Credentials::new(keys.text("accessKeyId"), keys.text("secretAccessKey"), session, None, "test");
        let provider = Provider::default();
        let version = case.text("version");
        let config = provider.config(&options.text("region"), signing, move |_, _| at_version(&version));
        let options = Options {
            endpoint: options.string("endpoint").map(|url| url.lossy().into_owned()),
            grant_endpoint: options.string("grantEndpoint").map(|url| url.lossy().into_owned()),
            path_style: options.truthy("forcePathStyle"),
            now: stepping(clock, later),
        };
        let artifacts = Artifacts::new(&case.text("bucket"), &config, options).unwrap();
        let input = Bytes::from(case.text("body"));
        let prepared = artifacts.prepare(&Ctx::background(), &case.text("workId"), input).await.unwrap();

        let name = case.text("name");
        let expected = case.object("prepared").unwrap();
        assert_eq!(prepared.input, read::<RuntimeStartInput>(expected.member("input")), "{name}");
        assert_eq!(prepared.output, read::<RuntimeStartOutput>(expected.member("output")), "{name}");
        assert_eq!(prepared.input_key, expected.text("inputKey"), "{name}");
        assert_eq!(prepared.output_key, expected.text("outputKey"), "{name}");
        assert_eq!(prepared.input_version, expected.text("inputVersion"), "{name}");
        // The one write is the conditional write of the input, which carries its checksum.
        let requests = provider.requests.lock().unwrap();
        let [write] = requests.as_slice() else { panic!("{name}: {} requests", requests.len()) };
        assert_eq!(write.method(), "PUT", "{name}");
        assert_eq!(write.headers()["if-none-match"], "*", "{name}");
        assert_eq!(write.headers()["content-type"], "application/json", "{name}");
        assert!(!write.headers()["x-amz-checksum-sha256"].is_empty(), "{name}");
        assert!(write.uri().path().ends_with(&format!("/{}", prepared.input_key)), "{name}: {}", write.uri());
    }
}

/// The grant parts that differ between two signatures for the same job.
const SIGNATURES: [&str; 4] = ["X-Amz-Date", "X-Amz-Credential", "X-Amz-Signature", "Policy"];

fn named(name: &str, value: &str) -> String {
    if SIGNATURES.contains(&name) { name.to_owned() } else { format!("{name}={value}") }
}

fn policy(output: &RuntimeStartOutput) -> Object {
    let policy = js::decode_base64(&output.fields["Policy"]);
    jsjson::parse_bytes(&policy).unwrap().as_object().unwrap().clone()
}

/// What two signatures of a job's grants share: the object URLs, the query, the form fields and the policy's
/// conditions, without the times, the credentials' dates and the signatures.
fn form(input: &str, output: &RuntimeStartOutput) -> Vec<String> {
    let (object, query) = input.split_once('?').unwrap();
    let mut form = vec![object.to_owned(), output.url.clone(), output.max_bytes.to_string()];
    form.extend(query.split('&').map(|pair| {
        let (name, value) = pair.split_once('=').unwrap();
        named(name, &uri::query_unescape(value).unwrap())
    }));
    form.extend(output.fields.iter().map(|(name, value)| named(name, value)));
    for condition in policy(output).array("conditions").unwrap() {
        match condition.as_object() {
            Some(field) => form.extend(field.keys().map(|name| named(&name.lossy(), &field.text(name)))),
            None => form.push(condition.to_json()),
        }
    }
    form
}

#[tokio::test]
async fn a_grant_states_when_its_own_signature_expires_when_signing_finishes_later() {
    let config =
        Provider::default().config("ap-northeast-2", credentials(None), |_, _| at_version("fixed-input-version"));
    let options = Options { now: stepping(SIGNED, 2000), ..Options::default() };
    let artifacts = Artifacts::new("milo-fixture", &config, options).unwrap();
    let input = Bytes::from_static(br#"{"kind":"transport-fixture"}"#);
    let prepared = artifacts.prepare(&Ctx::background(), "expiry-test", input).await.unwrap();

    assert!(prepared.input.url.contains("&X-Amz-Date=20261205T120234Z&"), "{}", prepared.input.url);
    assert_eq!(prepared.input.expires_at, SIGNED - 640 + 9 * HOUR);
    let expiration = policy(&prepared.output).text("expiration");
    assert_eq!(prepared.output.expires_at, js::date_parse(&expiration) as i64);
    assert_eq!(prepared.output.expires_at, prepared.input.expires_at + 2000);

    // The runtime accepts grants of this form, signed for this job.
    let accepted: RuntimeStart = read(&fixture("api-signed-start.json").into());
    assert_eq!(form(&prepared.input.url, &prepared.output), form(&accepted.input.url, &accepted.output));
    assert_eq!(accepted.work_id, "expiry-test");
    assert_eq!(accepted.input.sha256, prepared.input.sha256);
}

fn start(work_id: &str, prepared: &Prepared) -> RuntimeStart {
    RuntimeStart {
        work_id: work_id.to_owned(),
        expected_revision: "a".repeat(40),
        input: prepared.input.clone(),
        output: prepared.output.clone(),
        ..read(&fixture("api-signed-start.json").into())
    }
}

#[tokio::test]
async fn the_runtime_accepts_the_grants_of_its_job_until_they_expire() {
    let development = Options {
        endpoint: Some("http://127.0.0.1:9006".to_owned()),
        grant_endpoint: Some("http://objects:9000".to_owned()),
        path_style: true,
        ..Options::default()
    };
    let store =
        DevelopmentObjectStore { origin: "http://objects:9000".to_owned(), bucket: "milo-local".to_owned() };
    let s3 = "https://milo-fixture.s3.ap-northeast-2.amazonaws.com".to_owned();
    for (bucket, options, accepting) in [
        (
            "milo-fixture",
            Options::default(),
            rt_grants::Options { allowed_s3_origins: vec![s3], ..rt_grants::Options::default() },
        ),
        (
            "milo-local",
            development,
            rt_grants::Options { development_object_store: Some(store), ..rt_grants::Options::default() },
        ),
    ] {
        let config =
            Provider::default().config("ap-northeast-2", credentials(Some("session")), |_, _| at_version("v1"));
        let options = Options { now: stepping(SIGNED, 0), ..options };
        let artifacts = Artifacts::new(bucket, &config, options).unwrap();
        let input = Bytes::from_static(br#"{"kind":"check"}"#);
        let prepared = artifacts.prepare(&Ctx::background(), "job-1", input).await.unwrap();
        let validated = |job: &str, now: i64| {
            let accepting = rt_grants::Options { now: Arc::new(move || now), ..accepting.clone() };
            code(validate_grants(&start(job, &prepared), &accepting))
        };
        assert_eq!(validated("job-1", SIGNED), None, "{bucket}");
        assert_eq!(validated("job-1", prepared.input.expires_at - 1), None, "{bucket}");
        assert_eq!(validated("job-1", prepared.input.expires_at), Some(Code::InvalidInput), "{bucket}");
        assert_eq!(validated("job-2", SIGNED), Some(Code::InvalidInput), "{bucket}");
    }
}

#[tokio::test]
async fn what_cannot_be_granted_is_refused() {
    let ctx = &Ctx::background();
    let config = Provider::default().config("us-east-1", credentials(None), |_, _| at_version("v1"));
    assert_eq!(code(Artifacts::new("Milo_Bucket", &config, Options::default())), Some(Code::NotReady));
    // A store that keeps no versions cannot pin the input.
    for version in ["", "null"] {
        let artifacts = Provider::default().artifacts(move |_, _| at_version(version));
        let prepared = artifacts.prepare(ctx, "job-1", Bytes::from_static(b"{}")).await;
        assert_eq!(code(prepared), Some(Code::NotReady), "version {version:?}");
    }
    let provider = Provider::default();
    let artifacts = provider.artifacts(|_, _| at_version("v1"));
    let outside = artifacts.prepare(ctx, "../job", Bytes::from_static(b"{}")).await;
    assert_eq!(code(outside), Some(Code::InvalidInput));
    let too_large = artifacts.prepare(ctx, "job-1", vec![0; INPUT_MAX_BYTES + 1].into()).await;
    assert_eq!(code(too_large), Some(Code::NotReady));
    assert_eq!(provider.count(), 0);
}

#[tokio::test]
async fn an_input_that_is_there_already_settles_the_conditional_write() {
    let input = r#"{"kind":"check"}"#;
    for (existing, expected) in [(input, None), (r#"{"kind":"other"}"#, Some(Code::Conflict))] {
        let provider = Provider::default();
        let artifacts = provider.artifacts(move |request, _| match request.method().as_str() {
            "PUT" => refused(412, "PreconditionFailed"),
            _ => crate::answer(200, &[("x-amz-version-id", "existing")], existing),
        });
        let prepared = artifacts.prepare(&Ctx::background(), "job-1", Bytes::from(input)).await;
        if let Ok(prepared) = &prepared {
            assert_eq!(prepared.input_version, "existing");
        }
        assert_eq!(code(prepared), expected, "{existing}");
        let methods: Vec<_> = provider.asked().into_iter().map(|(method, _)| method).collect();
        assert_eq!(methods, ["PUT", "GET"], "{existing}");
    }
}
