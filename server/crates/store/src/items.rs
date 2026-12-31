//! Reads and writes of the table's items, inside and outside a transaction.

use std::collections::HashMap;

use base::Result;
use ctx::Ctx;
use table::name::SORT_KEY;
use table::{Item, Key, Query, Range};

use crate::Store;
use crate::commit::Write;

/// Sorts after every character a sort key holds.
const LAST: char = char::MAX;

/// A range of one partition's items in sort key order. Every read is strongly consistent, and inside a transaction it
/// also shows the transaction's own writes.
#[derive(Default)]
pub struct Selection<'a> {
    pub partition: String,
    /// The sort keys selected begin with this.
    pub prefix: String,
    /// The sort keys selected are greater than the prefix followed by this, unless it is empty.
    pub after: String,
    pub descending: bool,
    /// The most items answered; None answers all.
    pub limit: Option<usize>,
    /// Drops the items it refuses.
    pub keep: Option<Box<dyn Fn(&Item) -> bool + Send + Sync + 'a>>,
}

impl Selection<'_> {
    pub fn all(partition: String) -> Selection<'static> {
        Selection { partition, ..Selection::default() }
    }

    fn low(&self) -> String {
        format!("{}{}", self.prefix, self.after)
    }

    /// Whether the range holds the sort key.
    fn covers(&self, sort: &str) -> bool {
        sort.strip_prefix(&*self.prefix).is_some_and(|rest| self.after.is_empty() || *rest > *self.after)
    }

    fn keeps(&self, item: &Item) -> bool {
        self.keep.as_ref().is_none_or(|keep| keep(item))
    }

    fn range(&self) -> Range {
        if !self.after.is_empty() {
            // The range includes its low end, which `covers` refuses.
            Range::Between(self.low(), format!("{}{LAST}", self.prefix))
        } else if !self.prefix.is_empty() {
            Range::Prefix(self.prefix.clone())
        } else {
            Range::All
        }
    }
}

/// The transaction's writes in a selection's range by sort key; None is a deleted item.
type Written = HashMap<String, Option<Item>>;

impl Store {
    /// Reads one item; None when there is none.
    pub(crate) async fn item(&self, ctx: &Ctx, key: &Key) -> Result<Option<Item>> {
        if let Some(attempt) = self.transaction_of(ctx)?
            && let Some(written) = attempt.with(|state| state.written(key))?
        {
            return Ok(written);
        }
        if key.check().is_err() {
            return Ok(None);
        }
        self.database.get(ctx, key).await
    }

    /// Reads the selection.
    pub(crate) async fn select(&self, ctx: &Ctx, selection: Selection<'_>) -> Result<Vec<Item>> {
        let written = match self.transaction_of(ctx)? {
            Some(attempt) => attempt.with(|state| {
                let writes = state.writes.iter().filter(|write| {
                    write.key.partition == selection.partition && selection.covers(&write.key.sort)
                });
                writes.map(|write| (write.key.sort.clone(), write.item.clone())).collect()
            })?,
            None => Written::new(),
        };
        if Key::new(&*selection.partition, format!("{}{LAST}", selection.low())).check().is_err() {
            return Ok(Vec::new());
        }
        let mut found = self.stored(ctx, &selection, &written).await?;
        if written.is_empty() {
            return Ok(found);
        }
        found.extend(written.into_values().flatten().filter(|item| selection.keeps(item)));
        found.sort_by(|a, b| a.text(SORT_KEY).cmp(b.text(SORT_KEY)));
        if selection.descending {
            found.reverse();
        }
        found.truncate(selection.limit.unwrap_or(usize::MAX));
        Ok(found)
    }

    /// Reads the selection from the table, without the items the transaction has written over.
    pub(crate) async fn stored(
        &self,
        ctx: &Ctx,
        selection: &Selection<'_>,
        written: &Written,
    ) -> Result<Vec<Item>> {
        let limit = selection.limit.unwrap_or(usize::MAX);
        let mut query = Query {
            partition: selection.partition.clone(),
            range: selection.range(),
            descending: selection.descending,
            limit: selection.limit.map(|limit| limit + 1),
            from: None,
        };
        let mut found = Vec::new();
        loop {
            let page = self.database.query(ctx, &query).await?;
            for item in page.items {
                let sort = item.text(SORT_KEY);
                if written.contains_key(sort) || !selection.covers(sort) || !selection.keeps(&item) {
                    continue;
                }
                found.push(item);
                if found.len() == limit {
                    return Ok(found);
                }
            }
            if page.next.is_none() {
                return Ok(found);
            }
            query.from = page.next;
        }
    }

    /// Writes an item with these attributes in the transaction the context carries.
    pub(crate) fn put_item(&self, ctx: &Ctx, key: Key, attributes: Item) -> Result<()> {
        let mut item = key.item();
        item.extend(attributes);
        self.write(ctx, Write { key, item: Some(item) })
    }

    /// Deletes an item, present or not, in the transaction the context carries.
    pub(crate) fn remove_item(&self, ctx: &Ctx, key: Key) -> Result<()> {
        self.write(ctx, Write { key, item: None })
    }

    fn write(&self, ctx: &Ctx, write: Write) -> Result<()> {
        let attempt = self.require_transaction(ctx)?;
        write.key.check()?;
        attempt.with(|state| state.write(write))
    }
}
