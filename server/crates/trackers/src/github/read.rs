//! Reading issues: the ones that changed by REST in the order they changed, a window of changes and single issues by
//! GraphQL.

use std::collections::{HashMap, HashSet};
use std::sync::LazyLock;

use async_trait::async_trait;
use base::Result;
use connectors::providerhttp::Options;
use connectors::values::{WrongShape, child, item_member, object, objects, provider_identifier, text};
use cstore::EventConnection;
use ctx::Ctx;
use domain::{Code, ensure};
use events::{Credential, IssueFetcher, PolledPage, Poller, SweepPage, Sweeper, TicketEvent, Window, iso_time};
use http::Method;
use js::{ascii_pattern, encode_uri_component, to_lower_case};
use jsjson::{JsStr, Object, Value, obj};
use regex::Regex;

use super::Github;
use crate::api::{Api, into_object};
use crate::tracker::timestamp;

/// How many pages of recently updated issues are scanned for ids whose number is not known.
const SCAN_PAGES: usize = 10;

/// How many issues go into one GraphQL read at most, one alias each.
const READ_BATCH: usize = 50;

/// The largest value of GraphQL's 32-bit `Int`: a larger number names no issue.
const NUMBER_MAX: u64 = 2_147_483_647;

/// What a GraphQL read takes of an issue: what the REST issue gives a ticket, its database id and its repository.
const ISSUE_FIELDS: &str = "fullDatabaseId number title body state url createdAt updatedAt repository { nameWithOwner } labels(first: 100) { nodes { name } }";

/// Sends a query, which changes nothing.
async fn query(api: &Api<'_>, query: String, variables: Object) -> Result<Object> {
    let options = Options {
        method: Method::POST,
        body: Some(obj! { "query" => query, "variables" => variables }.into()),
        mutating: Some(false),
        ..Options::default()
    };
    Ok(into_object(api.request("/graphql", options).await?)?)
}

/// The owner and the name of the connection's repository, as a query's first variables.
fn repository_variables(connection: &EventConnection) -> Object {
    let (owner, name) = connection.scope.split_once('/').unwrap_or_default();
    obj! { "owner" => owner, "name" => name }
}

/// A GraphQL issue in the shape of a REST issue: its database id as `id`, which is null when GitHub gives none, and its
/// state in lower case.
fn rest_shape(issue: &Object) -> Result<Object, WrongShape> {
    let id = match issue.member("fullDatabaseId") {
        id @ (Value::String(_) | Value::Number(_)) => js::string(id).into(),
        _ => Value::Null,
    };
    let state = match issue.member("state") {
        Value::String(state) => js::to_lower_case_js(state).into(),
        state => state.clone(),
    };
    Ok(obj! {
        "id" => id,
        "number" => issue.member("number"),
        "title" => issue.member("title"),
        "body" => issue.member("body"),
        "state" => state,
        "html_url" => issue.member("url"),
        "created_at" => issue.member("createdAt"),
        "updated_at" => issue.member("updatedAt"),
        "labels" => child(issue, "labels")?.member("nodes"),
    })
}

/// The items of a list of issues that are issues: the list also holds pull requests.
fn is_issue(item: &Value) -> Result<bool, WrongShape> {
    Ok(!item_member(item, "pull_request")?.truthy())
}

#[async_trait]
impl Poller for Github {
    /// The first page of 100 issues changed since `since`, least recently updated first; a full page has more after it.
    /// The pull requests the list also holds are no events, but their change times count towards how far the page
    /// reached.
    async fn poll(
        &self,
        ctx: &Ctx,
        connection: &EventConnection,
        credential: &Credential,
        since: Option<&str>,
    ) -> Result<PolledPage> {
        let (api, repository) = self.repository(ctx, connection, credential)?;
        let mut path = format!("{repository}/issues?state=all&sort=updated&direction=asc");
        if let Some(since) = since {
            path += &format!("&since={}", encode_uri_component(since));
        }
        let items = api.http.first_page(ctx, &connection.origin, &path, &api.headers).await?;
        let mut events = Vec::new();
        for item in &items {
            if is_issue(item)? {
                events.push(self.event(connection, item.as_object().ok_or(Code::ProviderUnavailable)?)?);
            }
        }
        let through = match items.last() {
            Some(item) => Some(timestamp(item_member(item, "updated_at")?)?),
            None => None,
        };
        Ok(PolledPage { events, more: items.len() >= 100, through })
    }
}

#[async_trait]
impl Sweeper for Github {
    /// `since` tells changes apart to the second.
    fn step_ms(&self) -> f64 {
        1000.0
    }

    /// One page of 100 issues changed since the window began, least recently updated first, after GitHub's own cursor
    /// `after`: it names the last issue read by its change time and id, so no issue that moves away shifts the rest. The
    /// sweep goes on while the page's last issue is inside the window.
    async fn sweep(
        &self,
        ctx: &Ctx,
        connection: &EventConnection,
        credential: &Credential,
        window: Window,
        after: Option<&str>,
    ) -> Result<SweepPage> {
        let is_cursor = |after: &str| (1..=1000).contains(&JsStr::new(after).length());
        ensure(after.is_none_or(is_cursor), Code::ProviderUnavailable)?;
        let (api, _) = self.repository(ctx, connection, credential)?;
        let text_of_query = format!(
            "query MiloSweep($owner: String!, $name: String!, $since: DateTime!, $after: String) {{ repository(owner: $owner, name: $name) {{ issues(first: 100, after: $after, orderBy: {{field: UPDATED_AT, direction: ASC}}, filterBy: {{since: $since}}) {{ nodes {{ {ISSUE_FIELDS} }} pageInfo {{ hasNextPage endCursor }} }} }} }}"
        );
        let variables = repository_variables(connection)
            .with("since", iso_time(window.from)?)
            .with("after", Value::or_null(after));
        let answer = query(&api, text_of_query, variables).await?;
        ensure(!answer.has("errors"), Code::ProviderUnavailable)?;

        let issues = child(child(child(&answer, "data")?, "repository")?, "issues")?;
        let nodes = objects(issues.member("nodes"))?.into_iter().map(rest_shape);
        let nodes = nodes.collect::<Result<Vec<_>, _>>()?;
        let page = child(issues, "pageInfo")?;
        let events = nodes.iter().map(|issue| self.event(connection, issue)).collect::<Result<Vec<_>>>()?;
        let goes_on = page.bool("hasNextPage") == Some(true)
            && events.last().is_some_and(|event| event.occurred_at < window.to);
        let next = if goes_on { Some(text(page.member("endCursor"))?) } else { None };
        Ok(SweepPage { events, next })
    }
}

#[async_trait]
impl IssueFetcher for Github {
    /// Reads the issues whose numbers are known, from an earlier read or from the recorded key `#12`, together, so that a
    /// re-read costs the same however many tickets it covers. An issue answers an id only when it has that database id; a
    /// deleted, transferred or no longer visible issue is left out. Ids whose number is not known, or names another issue,
    /// are looked for among the recently updated issues.
    async fn fetch_issues(
        &self,
        ctx: &Ctx,
        connection: &EventConnection,
        credential: &Credential,
        ids: &[String],
        identifiers: &HashMap<String, String>,
    ) -> Result<Vec<TicketEvent>> {
        let (api, repository) = self.repository(ctx, connection, credential)?;
        let mut numbered = Vec::new();
        let mut missing = HashSet::new();
        for id in ids {
            let number = self.recalled(connection, id).or_else(|| number_in(identifiers.get(id)?));
            match number.filter(|number| *number <= NUMBER_MAX) {
                Some(number) => numbered.push((id, number)),
                None => {
                    missing.insert(id.as_str());
                }
            }
        }

        let mut found = Vec::new();
        for batch in numbered.chunks(READ_BATCH) {
            let numbers: Vec<u64> = batch.iter().map(|(_, number)| *number).collect();
            for ((id, _), issue) in batch.iter().zip(issues_by_number(&api, &numbers).await?) {
                let Some(issue) = issue else { continue };
                if issue.string("id").is_some_and(|issue_id| issue_id == id.as_str()) {
                    found.push(self.event(connection, &issue)?);
                } else {
                    missing.insert(id);
                }
            }
        }

        for page in 1..=SCAN_PAGES {
            if missing.is_empty() {
                break;
            }
            let path =
                format!("{repository}/issues?state=all&sort=updated&direction=desc&per_page=100&page={page}");
            let answer = api.request(&path, Options::default()).await?;
            let items = answer.as_array().ok_or(Code::ProviderUnavailable)?;
            for item in items {
                if !is_issue(item)? {
                    continue;
                }
                let id = provider_identifier(item.member("id"))?;
                if missing.remove(id.as_str()) {
                    found.push(self.event(connection, object(item)?)?);
                }
            }
            if items.len() < 100 {
                break;
            }
        }
        Ok(found)
    }
}

/// The number in a readable key such as `#12`.
fn number_in(identifier: &str) -> Option<u64> {
    static KEY: LazyLock<Regex> = LazyLock::new(|| ascii_pattern(r"^#([1-9]\d{0,15})$"));
    KEY.captures(identifier)?[1].parse().ok()
}

/// Reads the issues of these numbers in the connection's repository by one query, each in the shape of a REST issue. An
/// issue is None when the repository has none the credential can see (deleted, not visible, the number of a pull request,
/// or the repository itself gone), which GitHub answers with null and a `NOT_FOUND` error, or when it now belongs to
/// another repository. Any other error, and an answer that cannot be read, fails the whole read.
async fn issues_by_number(api: &Api<'_>, numbers: &[u64]) -> Result<Vec<Option<Object>>> {
    let mut variables = repository_variables(api.connection);
    let mut declarations = String::new();
    let mut selections = String::new();
    for (index, number) in numbers.iter().enumerate() {
        declarations += &format!(", $n{index}: Int!");
        selections += &format!(" i{index}: issue(number: $n{index}) {{ {ISSUE_FIELDS} }}");
        variables.set(format!("n{index}"), *number);
    }
    let text_of_query = format!(
        "query MiloIssuesByNumber($owner: String!, $name: String!{declarations}) {{ repository(owner: $owner, name: $name) {{{selections} }} }}"
    );
    let answer = query(api, text_of_query, variables).await?;

    if let Some(errors) = answer.get("errors") {
        let is_absence = |error: &Value| error.member("type").as_js().is_some_and(|kind| *kind == "NOT_FOUND");
        let only_absences = errors.as_array().is_some_and(|errors| errors.iter().all(is_absence));
        ensure(only_absences, Code::ProviderUnavailable)?;
    }
    let data = answer.object("data").ok_or(Code::ProviderUnavailable)?;
    let issues = match data.member("repository") {
        Value::Null => return Ok(vec![None; numbers.len()]),
        repository => object(repository)?,
    };
    let read = (0..numbers.len()).map(|index| {
        let issue = issues.get(format!("i{index}")).ok_or(Code::ProviderUnavailable)?;
        Ok(issue_in(&api.connection.scope, issue)?)
    });
    read.collect()
}

/// An issue the query answered, in the shape of a REST issue; None for null and for an issue of another repository. The
/// query still finds an issue that was transferred, but the connection no longer has it.
fn issue_in(repository: &str, issue: &Value) -> Result<Option<Object>, WrongShape> {
    if issue.is_null() {
        return Ok(None);
    }
    let issue = object(issue)?;
    let holder = child(issue, "repository")?.text("nameWithOwner");
    if to_lower_case(&holder) == to_lower_case(repository) { rest_shape(issue).map(Some) } else { Ok(None) }
}
