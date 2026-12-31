use std::path::Path;
use std::sync::Mutex;
use std::time::Duration;

use awsconf::{Credentials, ProvideCredentials, SdkConfig};
use bytes::Bytes;
use ctx::Ctx;
use domain::Code;
use http::{Request, Response};
use httpc::Body;

use crate::settings::{load_with, secret_value};
use crate::{
    Deployment, Environment, LOCAL_ENDPOINT, LOCAL_TABLE, Settings, initialize_local, open, repository_root,
};

const KEY: &str = "1111111111111111111111111111111111111111111111111111111111111111";
const OTHER: &str = "3333333333333333333333333333333333333333333333333333333333333333";
const SECRET: &str = "arn:aws:secretsmanager:us-west-2:111122223333:secret:milo-data";

const PRODUCTION: [(&str, &str); 4] = [
    ("MILO_ENVIRONMENT", "production"),
    ("MILO_TABLE", "milo-canonical"),
    ("MILO_AWS_REGION", "us-west-2"),
    ("MILO_DATA_SECRET_ARN", SECRET),
];

/// The variables of `base` with `changes` made to them.
fn with(base: &[(&str, &str)], changes: &[(&str, &str)]) -> Environment {
    base.iter().chain(changes).copied().collect()
}

/// The settings of an environment whose secrets all hold `secret`, and the secrets that were read.
async fn loaded(environment: &Environment, secret: &str) -> (base::Result<Settings>, Vec<String>) {
    let reads = Mutex::new(Vec::new());
    let settings = load_with(&Ctx::background(), environment, async |_, _, id| {
        reads.lock().unwrap().push(id.to_owned());
        Ok(secret.to_owned())
    })
    .await;
    (settings, reads.into_inner().unwrap())
}

async fn development(variables: &[(&str, &str)]) -> Settings {
    let (settings, reads) = loaded(&with(&[], variables), KEY).await;
    assert_eq!(reads, Vec::<String>::new());
    settings.unwrap()
}

fn code<T>(result: base::Result<T>) -> Option<Code> {
    result.err().map(|error| domain::code_of(&error))
}

fn file(directory: &Path, name: &str, content: &str) -> String {
    let path = directory.join(name);
    std::fs::write(&path, content).unwrap();
    path.to_str().unwrap().to_owned()
}

#[tokio::test]
async fn missing_and_invalid_settings_are_not_ready() {
    let empty = tempfile::tempdir().unwrap();
    let empty = empty.path();
    let blank_file = file(empty, "blank", " \n");
    let without_table: Vec<_> = PRODUCTION.into_iter().filter(|(name, _)| *name != "MILO_TABLE").collect();
    let uppercase = "AB".repeat(32);
    for (name, environment, secret) in [
        (
            "an unknown environment",
            with(&[], &[("MILO_ENVIRONMENT", "staging"), ("MILO_ENCRYPTION_KEY", KEY)]),
            KEY,
        ),
        ("production without a table", with(&without_table, &[]), KEY),
        ("production with a blank table", with(&PRODUCTION, &[("MILO_TABLE", " ")]), KEY),
        ("production without the data secret", with(&PRODUCTION, &[("MILO_DATA_SECRET_ARN", " ")]), KEY),
        ("production with a malformed key", with(&PRODUCTION, &[]), "not-a-key"),
        ("production with an uppercase key", with(&PRODUCTION, &[]), &uppercase),
        (
            "development without a data key",
            with(&[], &[("MILO_DATA_DIR", empty.to_str().unwrap()), ("MILO_ENCRYPTION_KEY", " ")]),
            KEY,
        ),
        ("development with a blank key file", with(&[], &[("MILO_ENCRYPTION_KEY_FILE", &blank_file)]), KEY),
    ] {
        assert_eq!(code(loaded(&environment, secret).await.0), Some(Code::NotReady), "{name}");
    }
}

#[tokio::test]
async fn production_reads_the_data_key_from_its_secret_only() {
    // A local key or endpoint never reaches production.
    let environment = with(
        &PRODUCTION,
        &[
            ("AWS_REGION", "eu-west-1"),
            ("MILO_ENCRYPTION_KEY", OTHER),
            ("MILO_DYNAMODB_ENDPOINT", "http://127.0.0.1:1"),
            ("MILO_ARTIFACT_BUCKET", "milo-artifacts"),
            ("MILO_OBJECT_ENDPOINT", "http://127.0.0.1:9006"),
        ],
    );
    let (settings, reads) = loaded(&environment, &format!(" {KEY}\n")).await;
    let settings = settings.unwrap();
    assert_eq!(reads, [SECRET]);
    assert!(settings.is_production());
    assert_eq!(settings.region, "us-west-2");
    assert_eq!(settings.table, "milo-canonical");
    assert_eq!(settings.encryption_key, KEY);
    let region = |config: &SdkConfig| config.region().map(ToString::to_string);
    assert_eq!(settings.aws().and_then(region).as_deref(), Some("us-west-2"));

    // The bucket is S3's in the function's Region.
    assert_eq!(settings.artifacts.bucket, "milo-artifacts");
    assert_eq!(region(&settings.artifacts.aws).as_deref(), Some("us-west-2"));
    assert_eq!(settings.artifacts.options.endpoint, None);
    assert_eq!(settings.artifacts.options.grant_endpoint, None);
    assert!(!settings.artifacts.options.path_style);
}

#[tokio::test]
async fn a_region_stated_as_an_empty_text_is_not_stated() {
    let environment = with(&PRODUCTION, &[("MILO_AWS_REGION", ""), ("AWS_REGION", "eu-west-1")]);
    let settings = loaded(&environment, KEY).await.0.unwrap();
    // What the SDK finds by itself is this machine's.
    assert_ne!(settings.aws().and_then(SdkConfig::region).map(ToString::to_string).as_deref(), Some(""));
}

#[tokio::test]
async fn a_failed_secret_read_leaves_no_settings_and_tells_nothing_of_the_answer() {
    let answered = |status: u16, body: &'static str| {
        let client = awsconf::http_client(move |_: Request<Bytes>| async move {
            Ok(Response::builder().status(status).body(Body::from(body)).unwrap())
        });
        let credentials = Credentials::new("test-only", "test-only", None, None, "test");
        awsconf::with_credentials("us-west-2", credentials, client)
    };
    let ctx = &Ctx::background();
    let config = answered(200, r#"{"SecretString":"a key"}"#);
    assert_eq!(secret_value(ctx, &config, SECRET).await.unwrap(), "a key");
    let denied = r#"{"__type":"AccessDeniedException","Message":"the provider's detail"}"#;
    for (status, body) in [(400, denied), (200, r#"{"SecretBinary":"AAAA"}"#)] {
        let config = answered(status, body);
        let environment = with(&PRODUCTION, &[]);
        let loaded = load_with(ctx, &environment, async |ctx, _, id| secret_value(ctx, &config, id).await);
        let error = loaded.await.err().unwrap();
        assert!(!format!("{error} {error:?}").contains("detail"), "{error:?}");
    }
}

#[tokio::test]
async fn development_reads_the_local_data_key_and_table() {
    let directory = tempfile::tempdir().unwrap();
    let data = directory.path().to_str().unwrap();
    file(directory.path(), "data-key", &format!(" {KEY}\n"));
    let named = file(directory.path(), "key", &format!("{OTHER}\n"));
    let padded = format!(" {OTHER} ");
    for (name, variables, key, table, endpoint) in [
        ("the data directory's file", vec![("MILO_DATA_DIR", data)], KEY, LOCAL_TABLE, LOCAL_ENDPOINT),
        (
            "the file the variable names",
            vec![("MILO_DATA_DIR", data), ("MILO_ENCRYPTION_KEY_FILE", named.as_str())],
            OTHER,
            LOCAL_TABLE,
            LOCAL_ENDPOINT,
        ),
        (
            "the variable over its file",
            vec![
                ("MILO_ENVIRONMENT", "development"),
                ("MILO_DATA_DIR", data),
                ("MILO_ENCRYPTION_KEY", padded.as_str()),
                ("MILO_TABLE", "other"),
                ("MILO_DYNAMODB_ENDPOINT", "http://127.0.0.1:1"),
            ],
            OTHER,
            "other",
            "http://127.0.0.1:1",
        ),
    ] {
        let settings = development(&variables).await;
        let Deployment::Development { dynamodb } = &settings.deployment else { panic!("{name}: production") };
        assert_eq!(dynamodb, endpoint, "{name}");
        assert_eq!(settings.table, table, "{name}");
        assert_eq!(settings.encryption_key, key, "{name}");
        assert_eq!(settings.region, "us-east-1", "{name}");
        assert_eq!(settings.data_directory, directory.path(), "{name}");
    }
}

#[tokio::test]
async fn a_relative_data_directory_is_under_the_repository() {
    let root = repository_root();
    assert!(root.join("server/Cargo.toml").exists(), "{}", root.display());
    for (stated, expected) in [
        (None, root.join(".milo")),
        (Some("./local//data/../keys"), root.join("local/keys")),
        (Some("../beside"), root.parent().unwrap().join("beside")),
    ] {
        let mut variables = vec![("MILO_ENCRYPTION_KEY", KEY)];
        variables.extend(stated.map(|stated| ("MILO_DATA_DIR", stated)));
        assert_eq!(development(&variables).await.data_directory, expected);
    }
}

#[tokio::test]
async fn the_development_bucket_is_where_the_environment_says() {
    let named = [
        ("MILO_ARTIFACT_BUCKET", "milo-other"),
        ("MILO_OBJECT_ENDPOINT", "http://127.0.0.1:1"),
        ("MILO_RUNTIME_OBJECT_ENDPOINT", "http://objects:2"),
        ("MILO_OBJECT_ACCESS_KEY", "a"),
        ("MILO_OBJECT_SECRET_KEY", "b"),
    ];
    let default = ("milo-local", "http://127.0.0.1:9006", "http://objects:9000", "milo-local", "milo-local-secret");
    let other = ("milo-other", "http://127.0.0.1:1", "http://objects:2", "a", "b");
    for (variables, (bucket, endpoint, grant_endpoint, id, secret)) in [(&[][..], default), (&named, other)] {
        let environment = [&[("MILO_ENCRYPTION_KEY", KEY)], variables].concat();
        let artifacts = development(&environment).await.artifacts;
        assert_eq!(artifacts.bucket, bucket);
        assert_eq!(artifacts.options.endpoint.as_deref(), Some(endpoint));
        assert_eq!(artifacts.options.grant_endpoint.as_deref(), Some(grant_endpoint));
        assert!(artifacts.options.path_style);
        assert_eq!(artifacts.aws.region().map(ToString::to_string).as_deref(), Some("us-east-1"));
        let credentials = artifacts.aws.credentials_provider().unwrap().provide_credentials().await.unwrap();
        assert_eq!((credentials.access_key_id(), credentials.secret_access_key()), (id, secret));
    }
}

#[tokio::test]
async fn the_local_setup_makes_the_table_before_it_reaches_the_bucket() {
    let Some(named) = storetest::Table::named().await else { return };
    let settings = development(&[
        ("MILO_ENCRYPTION_KEY", KEY),
        ("MILO_TABLE", &named.name),
        ("MILO_DYNAMODB_ENDPOINT", &storetest::endpoint()),
        // No object store.
        ("MILO_OBJECT_ENDPOINT", "http://127.0.0.1:1"),
    ])
    .await;
    let ctx = &Ctx::background().with_timeout(Duration::from_secs(30));
    assert!(initialize_local(ctx, &settings).await.is_err());
    assert!(!ctx.is_ended());
    assert!(named.items().await.is_empty());
    open(ctx, &settings).await.unwrap();
}

#[tokio::test]
async fn the_local_setup_refuses_production() {
    let (settings, _) = loaded(&with(&PRODUCTION, &[]), KEY).await;
    let refused = initialize_local(&Ctx::background(), &settings.unwrap()).await.unwrap_err();
    assert_eq!(refused.to_string(), "production resources must be configured through the reviewed infrastructure");
}
