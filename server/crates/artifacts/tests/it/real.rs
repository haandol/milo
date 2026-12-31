//! Checks against a real S3-compatible store, which `MILO_TEST_OBJECT_ENDPOINT` names: without it they are skipped. Each
//! makes a bucket of its own and removes only what it made.

use std::panic::resume_unwind;
use std::sync::Arc;

use artifacts::{Artifacts, Options};
use aws_sdk_s3::Client;
use aws_sdk_s3::types::{Delete, ObjectIdentifier};
use awsconf::{Credentials, SdkConfig};
use bytes::Bytes;
use ctx::Ctx;
use domain::Code;
use http::{Method, Request};
use httpc::{Client as _, HttpClient};
use jsjson::obj;
use store::CanonicalBlobs;

use crate::code;

/// Runs a check in a bucket of its own.
async fn with_bucket<F>(check: impl FnOnce(Arc<Artifacts>) -> F)
where
    F: Future<Output = ()> + Send + 'static,
{
    let Ok(endpoint) = std::env::var("MILO_TEST_OBJECT_ENDPOINT") else { return };
    let mut suffix = [0; 8];
    getrandom::fill(&mut suffix).unwrap();
    let bucket = format!("milo-test-{}", hex::encode(suffix));
    let config = awsconf::with_credentials(
        "us-east-1",
        Credentials::new("milo-local", "milo-local-secret", None, None, "test"),
        awsconf::http_client(HttpClient::new(httpc::Options::default())),
    );
    let options = Options { endpoint: Some(endpoint.clone()), path_style: true, ..Options::default() };
    let artifacts = Arc::new(Artifacts::new(&bucket, &config, options).unwrap());
    artifacts.initialize_local(&Ctx::background()).await.unwrap();
    let checked = tokio::spawn(check(artifacts)).await;
    remove(&bucket, &config, &endpoint).await;
    if let Err(failed) = checked {
        resume_unwind(failed.into_panic());
    }
}

async fn remove(bucket: &str, config: &SdkConfig, endpoint: &str) {
    let options = aws_sdk_s3::config::Builder::from(config).endpoint_url(endpoint).force_path_style(true);
    let client = Client::from_conf(options.build());
    let listed = client.list_object_versions().bucket(bucket).send().await.unwrap();
    let versions = listed.versions().iter().map(|item| (item.key(), item.version_id()));
    let markers = listed.delete_markers().iter().map(|item| (item.key(), item.version_id()));
    let owned: Vec<_> = versions
        .chain(markers)
        .map(|(key, version)| {
            let object = ObjectIdentifier::builder().key(key.unwrap());
            object.set_version_id(version.map(str::to_owned)).build().unwrap()
        })
        .collect();
    if !owned.is_empty() {
        let owned = Delete::builder().set_objects(Some(owned)).build().unwrap();
        client.delete_objects().bucket(bucket).delete(owned).send().await.unwrap();
    }
    client.delete_bucket().bucket(bucket).send().await.unwrap();
}

#[tokio::test]
async fn a_canonical_body_is_written_once_and_read_whole() {
    with_bucket(|artifacts| async move {
        let ctx = &Ctx::background();
        let body = obj! { "evidence" => "완전한 자료", "payload" => "x".repeat(300_000) };
        let body = Bytes::from(body.to_json());
        let first = artifacts.write(ctx, body.clone()).await.unwrap();
        let second = artifacts.write(ctx, body.clone()).await.unwrap();
        assert_eq!(first, second);
        assert_eq!(artifacts.read(ctx, &first).await.unwrap(), body);
    })
    .await;
}

/// The form of an upload grant, as a browser sends it, with `file` as its last part.
fn multipart(fields: impl IntoIterator<Item = (String, String)>, file: &str) -> String {
    let mut form = String::new();
    for (name, value) in fields {
        form += &format!("--form\r\nContent-Disposition: form-data; name=\"{name}\"\r\n\r\n{value}\r\n");
    }
    form + "--form\r\nContent-Disposition: form-data; name=\"file\"; filename=\"blob\"\r\n"
        + &format!("Content-Type: application/json\r\n\r\n{file}\r\n--form--\r\n")
}

#[tokio::test]
async fn the_input_version_is_pinned_and_the_output_grant_takes_only_the_jobs_key() {
    with_bucket(|artifacts| async move {
        let ctx = &Ctx::background();
        let client = HttpClient::new(httpc::Options::default());
        let input = Bytes::from_static(br#"{"kind":"assessment-fixture","note":"transport only"}"#);
        let prepared = artifacts.prepare(ctx, "signed-job", input.clone()).await.unwrap();
        let source = uri::parse(&prepared.input.url).unwrap();
        assert_eq!(source.query().get("versionId"), Some(prepared.input_version.as_str()));
        let read = Request::get(httpc::target(&source).unwrap()).body(Bytes::new()).unwrap();
        let answer = client.send(read).await.unwrap();
        assert_eq!(answer.status(), 200);
        assert_eq!(answer.into_body().read_all(input.len()).await.unwrap(), input);
        assert_eq!(artifacts.result(ctx, &prepared.output_key).await.unwrap(), None);

        let result = r#"{"result":"checked"}"#;
        let upload = |key: &str| {
            let key = key.to_owned();
            let fields = prepared.output.fields.iter();
            let fields =
                fields.map(|(name, value)| (name.clone(), if name == "key" { &key } else { value }.to_owned()));
            let request = Request::builder()
                .method(Method::POST)
                .uri(&prepared.output.url)
                .header("content-type", "multipart/form-data; boundary=form")
                .body(Bytes::from(multipart(fields, result)))
                .unwrap();
            client.send(request)
        };
        assert_eq!(upload("canonical/unauthorized.json").await.unwrap().status(), 403);
        assert!(upload(&prepared.output_key).await.unwrap().status().is_success());
        let kept = artifacts.result(ctx, &prepared.output_key).await.unwrap();
        assert_eq!(kept, Some(Bytes::from_static(result.as_bytes())));
        let changed = Bytes::from_static(br#"{"kind":"assessment-fixture","note":"changed"}"#);
        assert_eq!(code(artifacts.prepare(ctx, "signed-job", changed).await), Some(Code::Conflict));
    })
    .await;
}
