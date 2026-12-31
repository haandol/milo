//! The stores of a component's settings.

use std::sync::Arc;

use artifacts::Artifacts;
use base::{Result, ResultExt, bail};
use ctx::Ctx;
use store::{Records, Store};
use table::DynamoDb;

use crate::settings::{Deployment, Settings};

/// Opens the settings' artifacts bucket and the canonical store, whose large bodies the bucket holds. Every record is read
/// as this release's contract knows it and written only as the contract accepts it.
pub async fn open(ctx: &Ctx, settings: &Settings) -> Result<(Arc<Store>, Arc<Artifacts>)> {
    let Settings { artifacts, table, encryption_key, .. } = settings;
    let artifacts = Arc::new(Artifacts::new(&artifacts.bucket, &artifacts.aws, artifacts.options.clone())?);
    let client = match &settings.deployment {
        Deployment::Production(config) => aws_sdk_dynamodb::Client::new(config),
        Deployment::Development { dynamodb } => table::local_client(dynamodb, &settings.region),
    };
    let canonical = Store::new(store::Options {
        database: Arc::new(DynamoDb::new(client, table)?),
        encryption_key: encryption_key.clone(),
        blobs: Some(artifacts.clone()),
        records: Some(Records { known: cstore::known, check: cstore::check }),
    })?;
    canonical.open(ctx).await?;
    Ok((Arc::new(canonical), artifacts))
}

/// Prepares the development stores: creates the canonical table and the artifacts bucket, with versions, and keeps what
/// exists. An installation's are made by its deployment, so production is refused.
pub async fn initialize_local(ctx: &Ctx, settings: &Settings) -> Result<()> {
    let Deployment::Development { dynamodb } = &settings.deployment else {
        bail!("production resources must be configured through the reviewed infrastructure");
    };
    let client = table::local_client(dynamodb, &settings.region);
    table::create(ctx, &client, &settings.table).await.context("the canonical table was not made")?;
    let (_, artifacts) = open(ctx, settings).await?;
    artifacts.initialize_local(ctx).await.context("the object bucket was not made")
}
