//! Reading a team's issues.

use std::collections::HashMap;

use async_trait::async_trait;
use base::Result;
use connectors::values::{WrongShape, child, objects, string, text};
use cruntime::EventKind;
use cstore::EventConnection;
use ctx::Ctx;
use domain::{Code, fail};
use events::{
    Credential, IssueFetcher, PolledPage, Poller, SweepPage, Sweeper, TicketEvent, TicketMetadata, Window, iso_time,
};
use js::{date_parse, strict_equal};
use jsjson::{JsStr, Object, Value, obj};

use super::{Graphql, Linear};
use crate::tracker::{FETCH_BATCH, created_time, labels_of, name_or_none, normalized, timestamp, wanted};

const ISSUE_FIELDS: &str = "id identifier title description url priority createdAt updatedAt state { type name } labels(first: 100) { nodes { name } }";

fn event(issue: &Object) -> Result<TicketEvent> {
    let object_id = text(issue.member("id"))?;
    let (created, updated) = (issue.member("createdAt"), issue.member("updatedAt"));
    let occurred_at = timestamp(updated)?;
    let state = child(issue, "state")?;
    let is_closed = state.string("type").is_some_and(|kind| *kind == "completed" || *kind == "canceled");
    let kind = if is_closed {
        EventKind::Closed
    } else if strict_equal(created, updated) {
        EventKind::Created
    } else {
        EventKind::Updated
    };
    let labels = match issue.member("labels") {
        Value::Object(labels) => labels.member("nodes"),
        labels => labels,
    };
    // Linear's priorities are 1 for urgent to 4 for low, and 0 for none.
    let priority = issue.number("priority").filter(|priority| [1.0, 2.0, 3.0, 4.0].contains(priority));
    normalized(TicketEvent {
        object_id,
        occurred_at,
        title: text(issue.member("title"))?,
        body: issue.text("description"),
        url: Some(text(issue.member("url"))?),
        ticket: Some(TicketMetadata {
            identifier: name_or_none(issue.member("identifier")),
            state: name_or_none(state.member("name")),
            labels: labels_of(labels),
            priority: priority.map(|priority| priority as i64),
            created_at: created_time(created),
        }),
        ..TicketEvent::new(kind)
    })
}

fn events_of(issues: &[Object]) -> Result<Vec<TicketEvent>> {
    issues.iter().map(event).collect()
}

/// The time issues are ordered by, as the field and the GraphQL order are called.
#[derive(Clone, Copy)]
enum Order {
    Created,
    Updated,
}

impl Order {
    fn as_str(self) -> &'static str {
        match self {
            Order::Created => "createdAt",
            Order::Updated => "updatedAt",
        }
    }

    fn time(self, issue: &Object) -> Result<f64, WrongShape> {
        Ok(date_parse(&text(issue.member(self.as_str()))?))
    }
}

/// Which end of an order a page is read from.
#[derive(Clone, Copy)]
enum End {
    First,
    /// The last page, whose issues are answered in the reverse of the order.
    Last,
}

/// One page of issues, and whether more follow them.
struct Page {
    issues: Vec<Object>,
    more: bool,
}

impl Graphql<'_> {
    /// The 100 of the team's issues `filter` matches at one end of the order.
    async fn page(&self, order: Order, filter: &Object, end: End) -> Result<Page> {
        let query = format!(
            "query MiloIssues($filter: IssueFilter!, $first: Int, $last: Int) {{ issues(first: $first, last: $last, orderBy: {}, filter: $filter) {{ nodes {{ {ISSUE_FIELDS} }} pageInfo {{ hasNextPage hasPreviousPage }} }} }}",
            order.as_str()
        );
        let mut team = obj! { "team" => obj! { "key" => obj! { "eq" => &self.0.connection.scope } } };
        team.extend(filter.iter());
        let (count, more) = match end {
            End::First => ("first", "hasNextPage"),
            End::Last => ("last", "hasPreviousPage"),
        };
        let data = self.query(&query, obj! { "filter" => team, count => 100 }).await?;
        let issues = child(&data, "issues")?;
        let more = child(issues, "pageInfo")?.bool(more) == Some(true);
        let mut issues: Vec<Object> = objects(issues.member("nodes"))?.into_iter().cloned().collect();
        if let End::Last = end {
            issues.reverse();
        }
        Ok(Page { issues, more })
    }

    /// The 100 of the team's issues `filter` matches that come first in the order, oldest first, and whether more follow.
    ///
    /// Linear does not document the direction of either order, so it is read only from times that differ. When the first
    /// page has more after it and lists its newest issue first, the oldest are the last page of the same query, which is
    /// asked for instead. A first page whose issues all share one time tells neither, so the last page is asked for as
    /// well: an earlier time there shows that the newest were listed first, and the last page is the answer; a later one
    /// shows that the oldest were. When both ends share that time the whole query does, and the first page is the answer
    /// either way.
    async fn oldest(&self, order: Order, filter: &Object) -> Result<Page> {
        let first = self.page(order, filter, End::First).await?;
        let (true, Some(head), Some(tail)) = (first.more, first.issues.first(), first.issues.last()) else {
            return Ok(first);
        };
        let (head, tail) = (order.time(head)?, order.time(tail)?);
        if head < tail {
            return Ok(first);
        }
        let last = self.page(order, filter, End::Last).await?;
        if head > tail {
            return Ok(last);
        }
        for issue in &last.issues {
            let time = order.time(issue)?;
            if time != head {
                return Ok(if time < head { last } else { first });
            }
        }
        Ok(first)
    }
}

#[async_trait]
impl Poller for Linear {
    /// The first page of 100 of the team's issues changed since `since`, least recently updated first.
    async fn poll(
        &self,
        ctx: &Ctx,
        connection: &EventConnection,
        credential: &Credential,
        since: Option<&str>,
    ) -> Result<PolledPage> {
        let from = since.unwrap_or("1970-01-01T00:00:00.000Z");
        let filter = obj! { "updatedAt" => obj! { "gte" => from } };
        let page = self.graphql(ctx, connection, credential).oldest(Order::Updated, &filter).await?;
        Ok(PolledPage { events: events_of(&page.issues)?, more: page.more, through: None })
    }
}

/// Where a sweep in creation order goes on: the creation time of the last issue read, and the ids of the issues read that
/// were created then.
struct SweepKey<'a> {
    created_at: &'a str,
    ids: Vec<&'a str>,
}

impl SweepKey<'_> {
    fn parse(key: &str) -> Option<SweepKey<'_>> {
        let mut parts = key.split(' ');
        let (created_at, ids) = (parts.next()?, parts.next()?);
        let is_key = date_parse(created_at).is_finite() && !ids.is_empty() && JsStr::new(key).length() <= 100_000;
        is_key.then(|| SweepKey { created_at, ids: ids.split(',').collect() })
    }

    /// The key after a page of issues that follow this one's.
    fn next(earlier: Option<&SweepKey<'_>>, page: &[Object], last: &Object) -> Result<String, WrongShape> {
        let created_at = text(last.member("createdAt"))?;
        let mut ids = match earlier {
            Some(earlier) if date_parse(earlier.created_at) == date_parse(&created_at) => earlier.ids.join(","),
            _ => String::new(),
        };
        for issue in page {
            if strict_equal(issue.member("createdAt"), last.member("createdAt")) {
                if !ids.is_empty() {
                    ids.push(',');
                }
                ids += &text(issue.member("id"))?;
            }
        }
        Ok(format!("{created_at} {ids}"))
    }
}

#[async_trait]
impl Sweeper for Linear {
    /// The filter by `updatedAt` tells changes apart to the millisecond.
    fn step_ms(&self) -> f64 {
        1.0
    }

    /// One page of 100 issues of the window in creation order after the key `after`, so no issue that moves away shifts
    /// the rest: the page asks for issues created at the key's time or later, but for the key's ids.
    async fn sweep(
        &self,
        ctx: &Ctx,
        connection: &EventConnection,
        credential: &Credential,
        window: Window,
        after: Option<&str>,
    ) -> Result<SweepPage> {
        let key = after.map(|after| SweepKey::parse(after).ok_or(Code::ProviderUnavailable)).transpose()?;
        let changed = obj! { "gte" => iso_time(window.from)?, "lt" => iso_time(window.to)? };
        let mut filter = obj! { "updatedAt" => changed };
        if let Some(key) = &key {
            filter.set("createdAt", obj! { "gte" => key.created_at });
            filter.set("id", obj! { "nin" => &key.ids[..] });
        }
        let page = self.graphql(ctx, connection, credential).oldest(Order::Created, &filter).await?;
        let next = match page.issues.last() {
            Some(last) if page.more => Some(SweepKey::next(key.as_ref(), &page.issues, last)?),
            _ => None,
        };
        Ok(SweepPage { events: events_of(&page.issues)?, next })
    }
}

#[async_trait]
impl IssueFetcher for Linear {
    async fn fetch_issues(
        &self,
        ctx: &Ctx,
        connection: &EventConnection,
        credential: &Credential,
        ids: &[String],
        _: &HashMap<String, String>,
    ) -> Result<Vec<TicketEvent>> {
        let graphql = self.graphql(ctx, connection, credential);
        let mut read = Vec::new();
        for batch in ids.chunks(FETCH_BATCH) {
            read.extend(graphql.issues_by_id(batch).await?);
        }
        Ok(wanted(ids, read))
    }
}

impl Graphql<'_> {
    /// The team's issues of the ids, page by page. A hundredth page with more after it is `provider_unavailable`.
    async fn issues_by_id(&self, ids: &[String]) -> Result<Vec<TicketEvent>> {
        let query = format!(
            "query MiloIssuesById($team: String!, $ids: [ID!], $after: String) {{ issues(first: 100, after: $after, filter: {{team: {{key: {{eq: $team}}}}, id: {{in: $ids}}}}) {{ nodes {{ {ISSUE_FIELDS} }} pageInfo {{ hasNextPage endCursor }} }} }}"
        );
        let mut events = Vec::new();
        let mut after = Value::Null;
        for _ in 0..100 {
            let variables = obj! { "team" => &self.0.connection.scope, "ids" => ids, "after" => after };
            let data = self.query(&query, variables).await?;
            let issues = child(&data, "issues")?;
            for issue in objects(issues.member("nodes"))? {
                events.push(event(issue)?);
            }
            let page = child(issues, "pageInfo")?;
            if page.bool("hasNextPage") != Some(true) {
                return Ok(events);
            }
            after = string(page.member("endCursor"))?.into();
        }
        fail(Code::ProviderUnavailable)
    }
}
