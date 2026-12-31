//! What the two assemblies read from the environment, and what the development one starts.

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};

use cruntime::RuntimeError;
use rt_app::{
    DevelopmentSettings, ModelProvider, ProductionSettings, SESSION_HEADER, STATE_ROOT, WORKER, start_development,
};
use rt_gateway::{model_secret_file_loader, parse_model_secret};
use rt_grants::DevelopmentObjectStore;
use serde_json::json;

use crate::support::{MODEL, REVISION, SESSION, assert_matches, ping, post, probe, refusal};

const ORIGIN: (&str, &str) = ("MILO_JOB_S3_ORIGIN", "https://bucket.s3.us-east-1.amazonaws.com");

fn production(environment: &[(&str, &str)]) -> base::Result<ProductionSettings> {
    let environment: HashMap<_, _> = environment.iter().copied().collect();
    ProductionSettings::read(|name| environment.get(name).map(|value| (*value).to_owned()))
}

#[test]
fn production_reads_its_settings_and_has_a_default_model_and_worker() {
    let settings = production(&[("AWS_DEFAULT_REGION", "ap-northeast-2"), ORIGIN]).unwrap();
    let expected = ProductionSettings {
        model: "global.openai.gpt-6.1-sol".to_owned(),
        region: "ap-northeast-2".to_owned(),
        origin: ORIGIN.1.to_owned(),
        workspace_cache: None,
        worker: vec![WORKER.to_owned()],
    };
    assert_eq!(settings, expected);
    let settings = production(&[
        ("MILO_MODEL", "us.openai.gpt-6.2"),
        ("AWS_REGION", "us-east-1"),
        ("AWS_DEFAULT_REGION", "ap-northeast-2"),
        ORIGIN,
        ("MILO_WORKSPACE_CACHE", "/mnt/session"),
        ("MILO_RUNTIME_WORKER", r#"["/opt/milo/bin/runtime-worker","--quiet"]"#),
    ]);
    let expected = ProductionSettings {
        model: "us.openai.gpt-6.2".to_owned(),
        region: "us-east-1".to_owned(),
        origin: ORIGIN.1.to_owned(),
        workspace_cache: Some(PathBuf::from("/mnt/session")),
        worker: vec!["/opt/milo/bin/runtime-worker".to_owned(), "--quiet".to_owned()],
    };
    assert_eq!(settings.unwrap(), expected);
}

#[test]
fn production_is_not_ready_without_its_region_origin_and_a_worker() {
    let region = ("AWS_REGION", "us-east-1");
    for environment in [
        &[ORIGIN][..],
        &[region],
        // A region that is set but empty does not fall back to the default one.
        &[("AWS_REGION", ""), ("AWS_DEFAULT_REGION", "us-east-1"), ORIGIN],
        &[region, ORIGIN, ("MILO_RUNTIME_WORKER", "")],
        &[region, ORIGIN, ("MILO_RUNTIME_WORKER", "[]")],
        &[region, ORIGIN, ("MILO_RUNTIME_WORKER", r#"[""]"#)],
        &[region, ORIGIN, ("MILO_RUNTIME_WORKER", "/opt/milo/bin/runtime-worker")],
    ] {
        assert_eq!(refusal(production(environment)), Some(RuntimeError::NotReady), "{environment:?}");
    }
}

/// Reads the development settings of a whole environment with these variables changed, or removed where they are None.
fn development(token_file: &Path, changes: &[(&str, Option<&str>)]) -> base::Result<DevelopmentSettings> {
    let mut environment: HashMap<_, _> = [
        ("MILO_RUNTIME_MODE", "development"),
        ("MILO_RUNTIME_CONTROL_TOKEN_FILE", token_file.to_str().unwrap()),
        ("MILO_MODEL_SECRET_FILE", "/run/secrets/model-secret"),
        ("MILO_JOB_S3_ORIGIN", "http://objects:9000"),
        ("MILO_ARTIFACT_BUCKET", "milo-local"),
    ]
    .into();
    for (name, value) in changes {
        match value {
            Some(value) => environment.insert(*name, *value),
            None => environment.remove(*name),
        };
    }
    DevelopmentSettings::read(|name| environment.get(name).map(|value| (*value).to_owned()))
}

#[test]
fn development_reads_its_settings_in_its_own_mode_alone() {
    let directory = tempfile::tempdir().unwrap();
    let token_file = directory.path().join("runtime-token");
    fs::write(&token_file, "t".repeat(40) + "\n").unwrap();

    let settings = development(&token_file, &[]).unwrap();
    assert_eq!((settings.bearer_token, settings.model), ("t".repeat(40), String::new()));
    assert_eq!(settings.model_provider, ModelProvider::SecretFile("/run/secrets/model-secret".into()));
    assert_eq!((settings.state_root, settings.worker), (PathBuf::from(STATE_ROOT), vec![WORKER.to_owned()]));
    assert_eq!(settings.object_store.origin, "http://objects:9000");
    assert_eq!(settings.object_store.bucket, "milo-local");

    let token = "d".repeat(40);
    let settings = development(
        &token_file,
        &[
            ("MILO_RUNTIME_CONTROL_TOKEN", Some(&token)),
            ("MILO_MODEL_PROVIDER", Some("bedrock-runtime")),
            ("AWS_REGION", Some("us-east-1")),
            ("MILO_RUNTIME_STATE_DIR", Some("/tmp/milo")),
            ("MILO_MODEL_SECRET_FILE", None),
        ],
    )
    .unwrap();
    assert_eq!(settings.bearer_token, token);
    assert_eq!(settings.model_provider, ModelProvider::Bedrock { region: "us-east-1".to_owned() });
    assert_eq!(settings.state_root, PathBuf::from("/tmp/milo"));

    for change in [
        ("MILO_RUNTIME_MODE", None),
        ("MILO_RUNTIME_MODE", Some("production")),
        ("MILO_RUNTIME_CONTROL_TOKEN_FILE", None),
        ("MILO_RUNTIME_CONTROL_TOKEN", Some("")),
        ("MILO_MODEL_SECRET_FILE", None),
        ("MILO_JOB_S3_ORIGIN", None),
        ("MILO_ARTIFACT_BUCKET", None),
    ] {
        let refused = refusal(development(&token_file, &[change]));
        assert_eq!(refused, Some(RuntimeError::NotReady), "{change:?}");
    }
    assert!(development(&directory.path().join("missing"), &[]).is_err());
}

/// Settings that start a host on a free loopback port with its state in this directory.
fn local(directory: &Path) -> DevelopmentSettings {
    let revision_file = directory.join("revision");
    fs::write(&revision_file, format!("{REVISION}\n")).unwrap();
    DevelopmentSettings {
        bearer_token: "t".repeat(40),
        model_provider: ModelProvider::SecretFile(directory.join("model-secret.json")),
        object_store: DevelopmentObjectStore {
            origin: "http://objects:9000".to_owned(),
            bucket: "milo-local".to_owned(),
        },
        model: String::new(),
        state_root: directory.join("state"),
        worker: vec!["/nonexistent/worker".to_owned()],
        revision_file,
        model_catalog_file: directory.join("bundled.json"),
        address: ([127, 0, 0, 1], 0).into(),
    }
}

#[tokio::test]
async fn the_development_host_starts_behind_its_bearer_token() {
    let directory = tempfile::tempdir().unwrap();
    let settings = local(directory.path());
    let authorization = format!("Bearer {}", settings.bearer_token);
    let server = start_development(settings).await.unwrap();
    let session = (SESSION_HEADER, SESSION);
    assert_eq!(post(server.address(), &probe(), &[session]).await.0, 401);
    let (status, answer) = post(server.address(), &probe(), &[session, ("authorization", &authorization)]).await;
    assert_eq!(status, 200);
    assert_matches(&answer, json!({ "revision": REVISION, "model": "", "error": "not_ready" }));
    assert_eq!(ping(server.address()).await.unwrap()["status"], "Healthy");
    server.close().await;
}

/// The configured model's catalog entry is written from the image's catalog before anything is served; an image without
/// its catalog does not start.
#[tokio::test]
async fn the_development_host_writes_its_model_catalog_before_it_serves() {
    let directory = tempfile::tempdir().unwrap();
    let settings = DevelopmentSettings { model: "global.openai.fixture-1".to_owned(), ..local(directory.path()) };
    assert!(start_development(settings.clone()).await.is_err());
    fs::write(&settings.model_catalog_file, r#"{"models":[{"slug":"fixture-1"}]}"#).unwrap();
    let server = start_development(settings.clone()).await.unwrap();
    let catalog = fs::read_to_string(settings.state_root.join("codex-model-catalog.json")).unwrap();
    assert!(catalog.contains(r#""slug":"global.openai.fixture-1""#), "{catalog}");
    server.close().await;
}

#[tokio::test]
async fn the_development_host_does_not_start_with_a_token_that_is_too_short_or_without_a_revision() {
    let directory = tempfile::tempdir().unwrap();
    let settings = local(directory.path());
    for bearer_token in ["short", ""] {
        let settings = DevelopmentSettings { bearer_token: bearer_token.to_owned(), ..settings.clone() };
        assert_eq!(refusal(start_development(settings).await), Some(RuntimeError::InvalidInput));
    }
    let revision_file = directory.path().join("missing");
    assert!(start_development(DevelopmentSettings { revision_file, ..settings }).await.is_err());
}

#[test]
fn a_model_secret_that_is_empty_or_of_another_model_is_not_ready() {
    let secret = r#"{"apiKey":"test-key","model":"fixture-model"}"#;
    assert_eq!(parse_model_secret(secret, MODEL).unwrap(), "test-key");
    let empty = r#"{"apiKey":"","model":"fixture-model"}"#;
    for secret in ["", "{}", empty, r#"{"apiKey":"test-key","model":"other-model"}"#, "test-key"] {
        assert_eq!(refusal(parse_model_secret(secret, MODEL)), Some(RuntimeError::NotReady), "{secret}");
    }
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("model-secret.json");
    let load = model_secret_file_loader(&path, MODEL);
    fs::write(&path, empty).unwrap();
    assert_eq!(refusal(load()), Some(RuntimeError::NotReady));
    fs::write(&path, secret).unwrap();
    assert_eq!(load().unwrap(), "test-key");
}
