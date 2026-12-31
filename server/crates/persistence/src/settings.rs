//! What a component's environment says about its stores.

use std::path::{Component, Path, PathBuf};

use awsconf::{Credentials, SdkConfig};
use base::{Result, err};
use ctx::Ctx;
use domain::{Code, ensure, fail};

use crate::environment::{Environment, local_secret, repository_root};

/// The development DynamoDB that `bun run local:up` starts.
pub const LOCAL_ENDPOINT: &str = "http://127.0.0.1:8006";

/// The canonical table that `bun run local:up` makes in it.
pub const LOCAL_TABLE: &str = "milo-local";

/// A component's canonical store settings. They hold the data key and credentials, so they are never printed.
#[derive(Clone)]
pub struct Settings {
    pub deployment: Deployment,
    pub region: String,
    /// Where development keeps its local secrets.
    pub data_directory: PathBuf,
    /// The canonical table's name.
    pub table: String,
    /// The installation's data key: 32 bytes as hex.
    pub encryption_key: String,
    pub artifacts: Artifacts,
}

/// Which kind of installation a component belongs to, and how it reaches the canonical table's DynamoDB.
#[derive(Clone)]
pub enum Deployment {
    /// An AWS account, reached with the function's own configuration.
    Production(SdkConfig),
    /// A developer's machine, whose DynamoDB is at this endpoint and takes any credentials.
    Development { dynamodb: String },
}

/// The job artifacts bucket: its name, where it is reached, and the AWS configuration it is reached with.
#[derive(Clone)]
pub struct Artifacts {
    pub bucket: String,
    pub options: artifacts::Options,
    pub aws: SdkConfig,
}

impl Settings {
    pub fn is_production(&self) -> bool {
        self.aws().is_some()
    }

    /// The function's AWS configuration in production; None elsewhere.
    pub fn aws(&self) -> Option<&SdkConfig> {
        match &self.deployment {
            Deployment::Production(config) => Some(config),
            Deployment::Development { .. } => None,
        }
    }
}

/// Reads the settings from the environment.
pub async fn load(ctx: &Ctx, environment: &Environment) -> Result<Settings> {
    load_with(ctx, environment, secret_value).await
}

/// [`load`] with what reads the text of a Secrets Manager secret.
pub(crate) async fn load_with(
    ctx: &Ctx,
    environment: &Environment,
    read: impl AsyncFnOnce(&Ctx, &SdkConfig, &str) -> Result<String>,
) -> Result<Settings> {
    let is_production = match environment.or("MILO_ENVIRONMENT", "") {
        "production" => true,
        "" | "development" => false,
        _ => return fail(Code::NotReady),
    };
    let region = environment.or("MILO_AWS_REGION", environment.or("AWS_REGION", "us-east-1"));
    ensure(!is_production || !environment.or("MILO_TABLE", "").trim().is_empty(), Code::NotReady)?;
    let data_directory = data_directory(environment.or("MILO_DATA_DIR", ".milo"));
    if is_production {
        production(ctx, environment, region, data_directory, read).await
    } else {
        development(environment, region, data_directory)
    }
}

fn development(environment: &Environment, region: &str, data_directory: PathBuf) -> Result<Settings> {
    let credentials = Credentials::new(
        environment.or("MILO_OBJECT_ACCESS_KEY", "milo-local"),
        environment.or("MILO_OBJECT_SECRET_KEY", "milo-local-secret"),
        None,
        None,
        "milo-local",
    );
    let object_store = artifacts::Options {
        endpoint: Some(environment.or("MILO_OBJECT_ENDPOINT", "http://127.0.0.1:9006").to_owned()),
        grant_endpoint: Some(environment.or("MILO_RUNTIME_OBJECT_ENDPOINT", "http://objects:9000").to_owned()),
        path_style: true,
        ..artifacts::Options::default()
    };
    Ok(Settings {
        deployment: Deployment::Development {
            dynamodb: environment.or("MILO_DYNAMODB_ENDPOINT", LOCAL_ENDPOINT).to_owned(),
        },
        region: region.to_owned(),
        table: environment.or("MILO_TABLE", LOCAL_TABLE).to_owned(),
        encryption_key: local_secret(environment, "MILO_ENCRYPTION_KEY", "data-key", &data_directory)?,
        artifacts: Artifacts {
            bucket: artifact_bucket(environment),
            options: object_store,
            aws: awsconf::with_credentials(region, credentials, awsconf::environment_http_client()),
        },
        data_directory,
    })
}

async fn production(
    ctx: &Ctx,
    environment: &Environment,
    region: &str,
    data_directory: PathBuf,
    read: impl AsyncFnOnce(&Ctx, &SdkConfig, &str) -> Result<String>,
) -> Result<Settings> {
    // A Region stated as an empty text is not stated: the SDK's own variables and profile have it.
    let config = awsconf::load(Some(region).filter(|region| !region.is_empty())).await;
    let secret = environment.or("MILO_DATA_SECRET_ARN", "");
    ensure(!secret.trim().is_empty(), Code::NotReady)?;
    let encryption_key = read(ctx, &config, secret).await?.trim().to_owned();
    let is_data_key =
        encryption_key.len() == 64 && encryption_key.bytes().all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'));
    ensure(is_data_key, Code::NotReady)?;
    Ok(Settings {
        region: region.to_owned(),
        data_directory,
        table: environment.or("MILO_TABLE", "").to_owned(),
        encryption_key,
        artifacts: Artifacts {
            bucket: artifact_bucket(environment),
            options: artifacts::Options::default(),
            aws: config.clone(),
        },
        deployment: Deployment::Production(config),
    })
}

fn artifact_bucket(environment: &Environment) -> String {
    environment.or("MILO_ARTIFACT_BUCKET", "milo-local").to_owned()
}

/// The stated data directory, a relative one under the repository root, without its `.` and `..`.
fn data_directory(stated: &str) -> PathBuf {
    let stated = Path::new(stated);
    if stated.is_absolute() {
        return stated.to_owned();
    }
    let mut directory = repository_root();
    for component in stated.components() {
        match component {
            Component::Normal(name) => directory.push(name),
            Component::ParentDir => {
                directory.pop();
            }
            Component::CurDir | Component::RootDir | Component::Prefix(_) => {}
        }
    }
    directory
}

/// The text of a Secrets Manager secret. The provider's answer to a failed call stays out of the error: it may carry the
/// provider's detail.
pub(crate) async fn secret_value(ctx: &Ctx, config: &SdkConfig, id: &str) -> Result<String> {
    let request = aws_sdk_secretsmanager::Client::new(config).get_secret_value().secret_id(id);
    let answer = ctx.run(request.send()).await.ok().and_then(Result::ok);
    answer.and_then(|answer| answer.secret_string).ok_or_else(|| err!("the AWS call did not succeed"))
}
