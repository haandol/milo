//! A table on the developer's machine.

use std::time::Duration;

use aws_sdk_dynamodb::Client;
use aws_sdk_dynamodb::config::Builder;
use aws_sdk_dynamodb::types::{
    AttributeDefinition, BillingMode, KeySchemaElement, KeyType, ScalarAttributeType, TableStatus,
};
use awsconf::Credentials;
use base::{Result, bail};
use ctx::Ctx;

use crate::name::{PARTITION_KEY, SORT_KEY};

/// How long a new table may take to become active.
const CREATION: Duration = Duration::from_secs(60);

/// Creates the canonical table when it is missing and waits until it is active, for local stores and tests; the
/// installation's stack creates the production table with the same keys.
pub async fn create(ctx: &Ctx, client: &Client, table: &str) -> Result<()> {
    let key = |name: &str, kind: KeyType| KeySchemaElement::builder().attribute_name(name).key_type(kind).build();
    let string = |name: &str| {
        let definition = AttributeDefinition::builder().attribute_name(name);
        definition.attribute_type(ScalarAttributeType::S).build()
    };
    let request = client
        .create_table()
        .table_name(table)
        .billing_mode(BillingMode::PayPerRequest)
        .attribute_definitions(string(PARTITION_KEY)?)
        .attribute_definitions(string(SORT_KEY)?)
        .key_schema(key(PARTITION_KEY, KeyType::Hash)?)
        .key_schema(key(SORT_KEY, KeyType::Range)?);
    if let Err(error) = ctx.run(request.send()).await?
        && !error.as_service_error().is_some_and(|error| error.is_resource_in_use_exception())
    {
        return Err(error.into());
    }
    active(&ctx.with_timeout(CREATION), client, table).await
}

/// Waits until the table is active.
async fn active(ctx: &Ctx, client: &Client, table: &str) -> Result<()> {
    loop {
        let status = match ctx.run(client.describe_table().table_name(table).send()).await? {
            Ok(answer) => answer.table.and_then(|table| table.table_status),
            Err(error) if error.as_service_error().is_some_and(|error| error.is_resource_not_found_exception()) => {
                None
            }
            Err(error) => return Err(error.into()),
        };
        match status {
            Some(TableStatus::Active) => return Ok(()),
            Some(TableStatus::Deleting) => bail!("dynamodb: the table {table} is being deleted"),
            _ => ctx.sleep(Duration::from_millis(50)).await?,
        }
    }
}

/// Reaches a DynamoDB on the developer's machine (DynamoDB Local), which accepts any credentials.
pub fn local_client(endpoint: &str, region: &str) -> Client {
    let credentials = Credentials::new("local", "local", None, None, "milo-local");
    let http = httpc::HttpClient::new(httpc::Options { environment_proxies: false, gzip: false });
    let config = awsconf::with_credentials(region, credentials, awsconf::http_client(http));
    Client::from_conf(Builder::from(&config).endpoint_url(endpoint).build())
}
