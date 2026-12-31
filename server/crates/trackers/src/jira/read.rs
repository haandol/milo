//! Reading issues with JQL.

use std::collections::HashMap;
use std::sync::LazyLock;

use async_trait::async_trait;
use base::Result;
use connectors::values::{WrongShape, child, objects, origin, parse_web_url, text};
use cruntime::EventKind;
use cstore::EventConnection;
use ctx::Ctx;
use domain::{Code, ensure, fail, normalize_name};
use events::{
    Credential, IssueFetcher, PolledPage, Poller, SweepPage, Sweeper, TicketEvent, TicketMetadata, Window,
};
use js::{ascii_pattern, date_parse, encode_uri_component, strict_equal, try_encode_uri_component};
use jsjson::{Object, Value};
use regex::Regex;

use super::{Jira, clock, project};
use crate::api::Api;
use crate::tracker::{
    FETCH_BATCH, created_time, is_number, labels_of, name_or_none, normalized, plain_document, timestamp, wanted,
};

/// One page of what a JQL query finds.
struct Found {
    events: Vec<TicketEvent>,
    /// The token of the next page. A page without one, or that Jira calls the last, has none after it.
    next: Option<String>,
}

/// Reads up to 100 issues a JQL query finds.
async fn search(api: &Api<'_>, jql: &str, token: Option<&str>) -> Result<Found> {
    let mut path = format!(
        "/rest/api/3/search/jql?jql={}&maxResults=100&fields=summary,description,status,created,updated,labels,priority",
        encode_uri_component(jql)
    );
    if let Some(token) = token {
        path += &format!("&nextPageToken={}", encode_uri_component(token));
    }
    let answer = api.read(&path).await?;
    let issues = objects(answer.member("issues"))?;
    let events = issues.into_iter().map(|issue| event(issue, api.connection)).collect::<Result<_>>()?;
    let token = answer.string("nextPageToken").filter(|_| answer.bool("isLast") != Some(true));
    Ok(Found { events, next: token.map(|token| token.well_formed().into_owned()) })
}

fn event(issue: &Object, connection: &EventConnection) -> Result<TicketEvent> {
    let fields = child(issue, "fields")?;
    let object_id = text(issue.member("id"))?;
    let (created, updated) = (fields.member("created"), fields.member("updated"));
    let occurred_at = timestamp(updated)?;
    let kind = if is_done(fields)? {
        EventKind::Closed
    } else if strict_equal(created, updated) {
        EventKind::Created
    } else {
        EventKind::Updated
    };
    let title = text(fields.member("summary"))?;
    let key = try_encode_uri_component(connectors::values::string(issue.member("key"))?)?;
    let site = origin(&parse_web_url(&connection.origin)?);
    normalized(TicketEvent {
        object_id,
        occurred_at,
        title,
        body: plain_document(fields.member("description")).well_formed().into_owned(),
        url: Some(format!("{site}/browse/{key}")),
        ticket: Some(TicketMetadata {
            identifier: name_or_none(issue.member("key")),
            state: name_or_none(child(fields, "status")?.member("name")),
            labels: labels_of(fields.member("labels")),
            priority: priority(child(fields, "priority")?.member("name")),
            created_at: created_time(created),
        }),
        ..TicketEvent::new(kind)
    })
}

fn is_done(fields: &Object) -> Result<bool, WrongShape> {
    let category = child(child(fields, "status")?, "statusCategory")?;
    Ok(category.string("key").is_some_and(|key| *key == "done"))
}

/// The rank of one of Jira's own priorities, from 1 for the highest; None for a name a site made up.
fn priority(name: &Value) -> Option<i64> {
    match normalize_name(&name.as_js()?.well_formed()).as_str() {
        "highest" => Some(1),
        "high" => Some(2),
        "medium" => Some(3),
        "low" => Some(4),
        "lowest" => Some(5),
        _ => None,
    }
}

#[async_trait]
impl Poller for Jira {
    /// The first page of 100 issues changed since `since`, oldest change first. A page token is never asked for: the next
    /// page is read from the cursor again.
    async fn poll(
        &self,
        ctx: &Ctx,
        connection: &EventConnection,
        credential: &Credential,
        since: Option<&str>,
    ) -> Result<PolledPage> {
        let mut jql = format!("project = \"{}\"", project(connection)?);
        let api = self.api(ctx, connection, credential);
        if let Some(since) = since {
            let from = clock::at_or_before(date_parse(since), &self.zone(&api).await?);
            jql += &format!(" AND updated >= \"{from}\"");
        }
        jql += " ORDER BY updated ASC";
        let found = search(&api, &jql, None).await?;
        Ok(PolledPage { events: found.events, more: found.next.is_some(), through: None })
    }
}

#[async_trait]
impl Sweeper for Jira {
    /// JQL tells changes apart to the minute.
    fn step_ms(&self) -> f64 {
        60_000.0
    }

    /// One page of 100 issues of the window in issue key order after the key `after`, which JQL compares by number within
    /// the project, so no issue that moves away shifts the rest. Neither end of the window, as it is written, names an
    /// instant inside it.
    async fn sweep(
        &self,
        ctx: &Ctx,
        connection: &EventConnection,
        credential: &Credential,
        window: Window,
        after: Option<&str>,
    ) -> Result<SweepPage> {
        static KEY: LazyLock<Regex> = LazyLock::new(|| ascii_pattern(r"(?i)^[A-Z][A-Z0-9_]*-\d{1,15}$"));
        let project = project(connection)?;
        ensure(after.is_none_or(|after| KEY.is_match(after)), Code::ProviderUnavailable)?;
        let api = self.api(ctx, connection, credential);
        let zone = self.zone(&api).await?;
        let from = clock::at_or_before(window.from, &zone);
        let to = clock::at_or_after(window.to, &zone);
        let mut jql = format!("project = \"{project}\" AND updated >= \"{from}\" AND updated < \"{to}\"");
        if let Some(after) = after {
            jql += &format!(" AND key > \"{after}\"");
        }
        jql += " ORDER BY key ASC";
        let found = search(&api, &jql, None).await?;
        let next = match found.next {
            Some(_) => Some(last_key(&found.events).ok_or(Code::ProviderUnavailable)?),
            None => None,
        };
        Ok(SweepPage { events: found.events, next })
    }
}

fn last_key(events: &[TicketEvent]) -> Option<String> {
    events.last()?.ticket.as_ref()?.identifier.clone()
}

#[async_trait]
impl IssueFetcher for Jira {
    /// Reads the project's issues of the ids, every page of each batch of them. An id that is no Jira issue id is
    /// `invalid_input` before anything is asked for.
    async fn fetch_issues(
        &self,
        ctx: &Ctx,
        connection: &EventConnection,
        credential: &Credential,
        ids: &[String],
        _: &HashMap<String, String>,
    ) -> Result<Vec<TicketEvent>> {
        ensure(ids.iter().all(|id| is_number(id)), Code::InvalidInput)?;
        let api = self.api(ctx, connection, credential);
        let mut read = Vec::new();
        for batch in ids.chunks(FETCH_BATCH) {
            read.extend(issues(&api, batch).await?);
        }
        Ok(wanted(ids, read))
    }
}

async fn issues(api: &Api<'_>, ids: &[String]) -> Result<Vec<TicketEvent>> {
    let project = project(api.connection)?;
    let jql = format!("project = \"{project}\" AND id in ({})", ids.join(","));
    let mut events = Vec::new();
    let mut token = None;
    for _ in 0..100 {
        let found = search(api, &jql, token.as_deref()).await?;
        events.extend(found.events);
        token = found.next.filter(|token| !token.is_empty());
        if token.is_none() {
            return Ok(events);
        }
    }
    fail(Code::ProviderUnavailable)
}
