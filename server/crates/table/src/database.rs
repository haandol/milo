//! The calls made to the table.

use std::collections::HashMap;
use std::fmt;

use async_trait::async_trait;
use aws_sdk_dynamodb::Client;
use aws_sdk_dynamodb::error::{ProvideErrorMetadata, SdkError};
use aws_sdk_dynamodb::operation::transact_write_items::TransactWriteItemsError;
use aws_sdk_dynamodb::types::{self, AttributeValue, TransactWriteItem};
use base::{Error, Result};
use ctx::Ctx;
use domain::{Code, ensure};

use crate::name::{PARTITION_KEY, SORT_KEY};
use crate::{Item, Key, text};

/// The part of DynamoDB the store uses, for one table. Every read is strongly consistent. A call ends when its
/// context does; a write that ended so may have happened.
///
/// An installation's role may read the table with these two calls and write it with the single-item calls, in or
/// outside a transaction, and nothing else: a batch read or a scan works on a local table and fails there.
#[async_trait]
pub trait Database: Send + Sync {
    /// Reads one item; None when there is none.
    async fn get(&self, ctx: &Ctx, key: &Key) -> Result<Option<Item>>;
    /// Reads one page of a partition's items in sort key order.
    async fn query(&self, ctx: &Ctx, query: &Query) -> Result<Page>;
    /// Changes one item.
    async fn update(&self, ctx: &Ctx, update: Update) -> Result<()>;
    /// Makes all the writes when every condition holds, and none otherwise. A retry after a lost answer is
    /// answered as the first request was, and never makes or refuses the writes a second time.
    async fn transact(&self, ctx: &Ctx, actions: Vec<Action>) -> Result<()>;
}

#[derive(Clone, Debug)]
pub struct Query {
    pub partition: String,
    pub range: Range,
    pub descending: bool,
    /// The most items a page holds.
    pub limit: Option<usize>,
    /// Where the page before ended ([`Page::next`]).
    pub from: Option<Item>,
}

/// The sort keys a query reads.
#[derive(Clone, Debug)]
pub enum Range {
    All,
    Prefix(String),
    /// From the first to the second, both included.
    Between(String, String),
}

#[derive(Clone, Debug, Default)]
pub struct Page {
    pub items: Vec<Item>,
    /// Where the next page begins; None after the last one.
    pub next: Option<Item>,
}

/// One action of a transaction.
#[derive(Clone, Debug)]
pub enum Action {
    Put(Item),
    Delete(Key),
    Update(Update),
    Check(Check),
}

/// A change of one item, made when its condition holds.
#[derive(Clone, Debug)]
pub struct Update {
    pub key: Key,
    pub change: String,
    pub condition: String,
    pub names: Vec<(&'static str, &'static str)>,
    pub values: Vec<(&'static str, AttributeValue)>,
}

/// A condition on one item, which stays as it is.
#[derive(Clone, Debug)]
pub struct Check {
    pub key: Key,
    pub condition: String,
    pub names: Vec<(&'static str, &'static str)>,
    pub values: Vec<(&'static str, AttributeValue)>,
}

/// A refusal of DynamoDB that a caller decides by. Every other failure is the call's own error.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Refusal {
    /// The transaction was canceled, with the reason of each of its actions; `None` is the reason of one that was
    /// not why.
    Canceled(Vec<String>),
    /// Another transaction was changing the item.
    Conflict,
    /// The condition of the update did not hold.
    ConditionFailed,
    /// There is no such table.
    NoTable,
}

impl fmt::Display for Refusal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Refusal::Canceled(reasons) => write!(f, "dynamodb: transaction canceled: {}", reasons.join(", ")),
            Refusal::Conflict => f.write_str("dynamodb: another transaction is changing the item"),
            Refusal::ConditionFailed => f.write_str("dynamodb: the condition does not hold"),
            Refusal::NoTable => f.write_str("dynamodb: the table does not exist"),
        }
    }
}

impl std::error::Error for Refusal {}

/// The error of a failed call: the [`Refusal`] its code names, and otherwise the error itself.
fn failed<E, R>(error: SdkError<E, R>) -> Error
where
    E: ProvideErrorMetadata + std::error::Error + Send + Sync + 'static,
    R: fmt::Debug + Send + Sync + 'static,
{
    match error.code() {
        Some("TransactionConflictException") => Refusal::Conflict.into(),
        Some("ConditionalCheckFailedException") => Refusal::ConditionFailed.into(),
        Some("ResourceNotFoundException") => Refusal::NoTable.into(),
        _ => error.into(),
    }
}

/// The table in the DynamoDB a client reaches.
pub struct DynamoDb {
    client: Client,
    table: String,
}

impl DynamoDb {
    /// The table with this name; not ready when it has none.
    pub fn new(client: Client, table: impl Into<String>) -> Result<DynamoDb> {
        let table = table.into();
        ensure(!table.is_empty(), Code::NotReady)?;
        Ok(DynamoDb { client, table })
    }

    fn action(&self, action: Action) -> Result<TransactWriteItem> {
        let request = TransactWriteItem::builder();
        let table = self.table.as_str();
        Ok(match action {
            Action::Put(item) => {
                let put = types::Put::builder().table_name(table).set_item(Some(item.into_attributes()));
                request.put(put.build()?)
            }
            Action::Delete(key) => {
                let delete = types::Delete::builder().table_name(table).set_key(attributes(&key));
                request.delete(delete.build()?)
            }
            Action::Update(update) => {
                let change = types::Update::builder()
                    .table_name(table)
                    .set_key(attributes(&update.key))
                    .update_expression(update.change)
                    .condition_expression(update.condition)
                    .set_expression_attribute_names(names(&update.names))
                    .set_expression_attribute_values(values(update.values));
                request.update(change.build()?)
            }
            Action::Check(check) => {
                let condition = types::ConditionCheck::builder()
                    .table_name(table)
                    .set_key(attributes(&check.key))
                    .condition_expression(check.condition)
                    .set_expression_attribute_names(names(&check.names))
                    .set_expression_attribute_values(values(check.values));
                request.condition_check(condition.build()?)
            }
        }
        .build())
    }
}

fn attributes(key: &Key) -> Option<HashMap<String, AttributeValue>> {
    Some(key.item().into_attributes())
}

fn names(names: &[(&str, &str)]) -> Option<HashMap<String, String>> {
    Some(names.iter().map(|(name, attribute)| ((*name).to_owned(), (*attribute).to_owned())).collect())
}

/// The values of an expression; None when it has none, as DynamoDB refuses an empty set of them.
fn values(values: Vec<(&str, AttributeValue)>) -> Option<HashMap<String, AttributeValue>> {
    let values: HashMap<_, _> = values.into_iter().map(|(name, value)| (name.to_owned(), value)).collect();
    (!values.is_empty()).then_some(values)
}

#[async_trait]
impl Database for DynamoDb {
    async fn get(&self, ctx: &Ctx, key: &Key) -> Result<Option<Item>> {
        let request = self.client.get_item().table_name(&self.table).set_key(attributes(key)).consistent_read(true);
        let answer = ctx.run(request.send()).await?.map_err(failed)?;
        Ok(answer.item.map(Item::from).filter(|item| !item.is_empty()))
    }

    async fn query(&self, ctx: &Ctx, query: &Query) -> Result<Page> {
        let request = self
            .client
            .query()
            .table_name(&self.table)
            .consistent_read(true)
            .scan_index_forward(!query.descending)
            .set_limit(query.limit.map(|limit| i32::try_from(limit).unwrap_or(i32::MAX)))
            .set_exclusive_start_key(query.from.clone().map(Item::into_attributes))
            .expression_attribute_values(":pk", text(&*query.partition));
        let request = match &query.range {
            Range::All => request.key_condition_expression(format!("{PARTITION_KEY}=:pk")),
            Range::Prefix(prefix) => request
                .key_condition_expression(format!("{PARTITION_KEY}=:pk AND begins_with({SORT_KEY},:prefix)"))
                .expression_attribute_values(":prefix", text(prefix)),
            Range::Between(low, high) => request
                .key_condition_expression(format!("{PARTITION_KEY}=:pk AND {SORT_KEY} BETWEEN :low AND :high"))
                .expression_attribute_values(":low", text(low))
                .expression_attribute_values(":high", text(high)),
        };
        let answer = ctx.run(request.send()).await?.map_err(failed)?;
        Ok(Page {
            items: answer.items.unwrap_or_default().into_iter().map(Item::from).collect(),
            next: answer.last_evaluated_key.map(Item::from).filter(|key| !key.is_empty()),
        })
    }

    async fn update(&self, ctx: &Ctx, update: Update) -> Result<()> {
        let request = self
            .client
            .update_item()
            .table_name(&self.table)
            .set_key(attributes(&update.key))
            .update_expression(update.change)
            .condition_expression(update.condition)
            .set_expression_attribute_names(names(&update.names))
            .set_expression_attribute_values(values(update.values));
        ctx.run(request.send()).await?.map_err(failed)?;
        Ok(())
    }

    async fn transact(&self, ctx: &Ctx, actions: Vec<Action>) -> Result<()> {
        // The client sends one idempotency token with every retry of a request. DynamoDB keeps the tokens of the whole
        // account and refuses another transaction with a used one, so this one's bytes come from the kernel: the client
        // would draw them from a generator seeded with the time since the machine started, which two functions can share.
        let mut token = [0; 16];
        getrandom::fill(&mut token)?;
        let actions = actions.into_iter().map(|action| self.action(action)).collect::<Result<Vec<_>>>()?;
        let request = self.client.transact_write_items().client_request_token(hex::encode(token));
        let request = request.set_transact_items(Some(actions));
        match ctx.run(request.send()).await? {
            Ok(_) => Ok(()),
            Err(error) => Err(match error.as_service_error() {
                Some(TransactWriteItemsError::TransactionCanceledException(canceled)) => {
                    let reasons = canceled.cancellation_reasons().iter();
                    Refusal::Canceled(reasons.map(|reason| reason.code().unwrap_or("None").to_owned()).collect())
                        .into()
                }
                _ => failed(error),
            }),
        }
    }
}
