use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use bytes::Bytes;
use connectors::providerhttp::Client;
use cruntime::{EventKind, TicketMetadata};
use cstore::{EventProvider, Nullable};
use domain::Code;
use events::{POLL_SETTLE_MS, PollOptions, Port, TicketEvent};
use http::{Method, Request};
use js::encode_uri_component;
use jsjson::{Object, Value, arr, obj};

use crate::fake::{AT, Answer, Fake, LATER, Sent, code, ctx, ids, lines, ok, seconds, time};

const RECENT: &str = "GET /repos/team/repository/issues?state=all&sort=updated&direction=desc&per_page=100&page=1";

fn github(answers: impl Fn(&Sent) -> Answer + Send + Sync + 'static) -> Fake {
    Fake::new(EventProvider::Github, answers)
}

/// An issue as GitHub's REST API answers it.
fn row(number: usize, updated_at: &str) -> Object {
    obj! {
        "id" => number,
        "number" => number,
        "title" => "Issue",
        "body" => "",
        "created_at" => AT,
        "updated_at" => updated_at,
        "state" => "open",
        "html_url" => format!("https://github.com/team/repository/issues/{number}"),
    }
}

/// An issue as GitHub's GraphQL API answers it: its state in capitals and its database id as a string.
fn node(id: usize, number: usize, updated_at: &str) -> Object {
    obj! {
        "fullDatabaseId" => id.to_string(),
        "number" => number,
        "title" => "Issue",
        "body" => "",
        "state" => "OPEN",
        "url" => format!("https://github.com/team/repository/issues/{number}"),
        "createdAt" => AT,
        "updatedAt" => updated_at,
        "repository" => obj! { "nameWithOwner" => "Team/Repository" },
        "labels" => obj! { "nodes" => arr![obj! { "name" => " Milo " }] },
    }
}

/// Answers a read of issues by number with `issue(number)` for each number it names.
fn by_number(sent: &Sent, issue: impl Fn(usize) -> Value) -> Answer {
    let mut repository = Object::new();
    for index in 0.. {
        let Some(number) = sent.variable(&format!("n{index}")).as_number() else { break };
        repository.set(format!("i{index}"), issue(number as usize));
    }
    ok(obj! { "data" => obj! { "repository" => repository } })
}

/// The id and the state of each ticket.
fn states(events: &[TicketEvent]) -> Vec<(&str, &str)> {
    events.iter().map(|event| (event.object_id.as_str(), ticket(event).state.as_deref().unwrap())).collect()
}

fn ticket(event: &TicketEvent) -> &TicketMetadata {
    event.ticket.as_ref().unwrap()
}

#[tokio::test]
async fn an_issue_keeps_its_identity_revision_and_ticket_fields() {
    let github = github(|_| {
        let labels = arr![obj! { "name" => " Milo " }, obj! { "name" => "bug" }, "MILO"];
        ok(arr![row(7, AT).with("id", 42).with("body", "Details").with("labels", labels)])
    });
    let polled = github.poll().await.unwrap();
    let event = &polled.events[0];
    assert_eq!((event.object_id.as_str(), event.revision.as_str(), event.occurred_at), ("42", AT, time(AT)));
    assert_eq!((event.kind, event.title.as_str(), event.body.as_str()), (EventKind::Created, "Issue", "Details"));
    assert_eq!(event.url.as_deref(), Some("https://github.com/team/repository/issues/7"));
    let ticket = TicketMetadata {
        identifier: Some("#7".into()),
        state: Some("open".into()),
        labels: vec!["milo".into(), "bug".into()],
        priority: None,
        created_at: Some(time(AT)),
    };
    assert_eq!(event.ticket.as_ref(), Some(&ticket));
    assert_eq!(github.last().authorization, "Bearer a-token");
}

#[tokio::test]
async fn a_page_is_read_least_recently_updated_first_and_the_next_from_how_far_that_page_reached() {
    let since = |cursor: i32| encode_uri_component(&seconds(cursor));
    let after_the_first = since(99);
    let mut github = github(move |sent| {
        if sent.path.contains(&after_the_first) {
            return ok(arr![row(101, LATER)]);
        }
        // A full first page of 99 issues and, last, a pull request that changed later.
        let mut rows: Vec<Object> = (0..99).map(|index| row(index + 1, &seconds(index as i32))).collect();
        rows.push(row(100, &seconds(100)).with("pull_request", Object::new()));
        ok(rows)
    })
    .at_cursor(AT);
    let first = github.poll().await.unwrap();
    assert_eq!((first.events.len(), first.cursor.clone(), first.more), (99, Some(seconds(100)), true));
    github.record(&first);
    let second = github.poll().await.unwrap();
    assert_eq!((ids(&second.events), second.cursor.as_deref(), second.more), (vec!["101"], Some(LATER), false));
    let page = |cursor: i32| {
        let path = "GET /repos/team/repository/issues?state=all&sort=updated&direction=asc";
        format!("{path}&since={}&per_page=100&page=1", since(cursor))
    };
    assert_eq!(lines(&github.sent()), [page(-1), page(99)]);
}

#[tokio::test]
async fn a_full_page_at_the_cursors_time_is_read_again_until_that_time_ended_and_then_swept_by_githubs_cursor() {
    let page = |nodes: Vec<Object>, goes_on: bool, cursor: &str| {
        let page = obj! { "hasNextPage" => goes_on, "endCursor" => cursor };
        ok(obj! { "data" => obj! { "repository" => obj! {
            "issues" => obj! { "nodes" => nodes, "pageInfo" => page },
        } } })
    };
    let mut github = github(move |sent| {
        if sent.path != "/graphql" {
            return ok((1..=100).map(|number| row(number, AT)).collect::<Vec<_>>());
        }
        if sent.variable("after").is_null() {
            return page((1..=100).map(|number| node(number, number, AT)).collect(), true, "cursor-100");
        }
        page(vec![node(101, 101, AT), node(102, 102, LATER)], false, "cursor-102")
    })
    .at_cursor(AT);
    let (from, to) = (seconds(-1), seconds(2));
    let ended = time(&to) as i64 + POLL_SETTLE_MS;

    let waiting = github.poll_at(ended - 1).await.unwrap();
    assert_eq!((waiting.cursor.as_deref(), waiting.more), (Some(AT), false));
    let started = github.poll_at(ended).await.unwrap();
    let sweep = started.sweep.get().unwrap();
    assert_eq!((&sweep.from, &sweep.to, &sweep.after), (&from, &to, &None));
    assert_eq!((started.cursor.as_deref(), started.more), (Some(AT), true));

    github.record(&started);
    github.take();
    let first = github.poll().await.unwrap();
    assert_eq!((first.events.len(), first.cursor.as_deref(), first.more), (100, Some(AT), true));
    assert_eq!(first.sweep.get().unwrap().after.as_deref(), Some("cursor-100"));
    github.record(&first);
    let last = github.poll().await.unwrap();
    assert_eq!((ids(&last.events), last.cursor, last.more), (vec!["101", "102"], Some(to), true));
    assert_eq!(last.sweep, Nullable::Null);

    let sweeps = github.sent();
    let variables = |after: Value| {
        obj! { "owner" => "team", "name" => "repository", "since" => &from, "after" => after }.to_json()
    };
    assert_eq!(lines(&sweeps), ["POST /graphql", "POST /graphql"]);
    assert_eq!(sweeps[0].variables(), variables(Value::Null));
    assert_eq!(sweeps[1].variables(), variables("cursor-100".into()));
    let order = "orderBy: {field: UPDATED_AT, direction: ASC}, filterBy: {since: $since}";
    assert!(sweeps[0].query().contains(order));
}

#[tokio::test]
async fn a_sweep_ends_with_the_page_whose_last_issue_is_past_the_window() {
    let github = github(|_| {
        let page = obj! { "hasNextPage" => true, "endCursor" => "next" };
        let issues = obj! { "nodes" => arr![node(1, 1, AT), node(2, 2, &seconds(2))], "pageInfo" => page };
        ok(obj! { "data" => obj! { "repository" => obj! { "issues" => issues } } })
    });
    let github = github.at_cursor(AT).in_sweep(&seconds(-1), &seconds(2), None);
    let last = github.poll().await.unwrap();
    assert_eq!((last.events.len(), last.sweep), (2, Nullable::Null));
}

#[tokio::test]
async fn a_sweep_page_that_does_not_move_on_or_holds_an_error_fails() {
    let page = obj! { "hasNextPage" => true, "endCursor" => "same" };
    let issues = obj! { "nodes" => arr![node(1, 1, AT)], "pageInfo" => page };
    let same = obj! { "data" => obj! { "repository" => obj! { "issues" => issues } } };
    for answer in [same.clone(), same.with("errors", arr![])] {
        let github = github(move |_| ok(answer.clone()));
        let github = github.at_cursor(AT).in_sweep(&seconds(-1), &seconds(2), Some("same"));
        assert_eq!(code(github.poll().await), Code::ProviderUnavailable);
        assert_eq!(github.sent().len(), 1);
    }
}

#[tokio::test(start_paused = true)]
async fn every_request_of_a_poll_ends_within_the_time_it_is_given() {
    let http = |_: Request<Bytes>| std::future::pending();
    let mut fake = github(|_| ok(arr![]));
    let client = Client::new(Arc::new(http), vec![fake.connection.origin.clone()], false);
    fake.connector = trackers::connector(Arc::new(client)).unwrap();
    let began = tokio::time::Instant::now();
    let options = PollOptions { now: time(LATER) as i64, timeout_ms: Some(50) };
    let polled = fake.connector.poll(&ctx(), &fake.connection, &fake.credential, options).await;
    assert_eq!(code(polled), Code::ProviderUnavailable);
    assert_eq!(began.elapsed().as_millis(), 50);
}

#[tokio::test]
async fn a_scope_that_is_no_repository_is_refused_before_anything_is_sent() {
    for scope in ["repository", "team/repository/issues", "team/..?x", "team/ß", ""] {
        let mut github = github(|_| ok(arr![]));
        github.connection.scope = scope.into();
        assert_eq!(code(github.poll().await), Code::InvalidInput, "{scope}");
        assert_eq!(code(github.fetch(&["1"], &[]).await), Code::InvalidInput, "{scope}");
        assert!(github.sent().is_empty());
    }
}

#[tokio::test]
async fn a_known_issue_is_read_by_its_number_and_an_unknown_one_found_among_recent_issues() {
    let is_known = Arc::new(AtomicBool::new(false));
    let known = is_known.clone();
    let github = github(move |sent| {
        if !known.load(Ordering::SeqCst) {
            return ok(arr![row(7, LATER).with("id", 42)]);
        }
        if sent.path == "/graphql" {
            return by_number(sent, |number| match number {
                7 => node(42, 7, LATER).with("state", "CLOSED").into(),
                _ => Value::Null,
            });
        }
        let pull = obj! { "id" => 100, "pull_request" => Object::new() };
        ok(arr![row(9, LATER).with("id", 99), pull])
    });
    github.poll().await.unwrap();
    github.take();
    is_known.store(true, Ordering::SeqCst);

    let found = github.fetch(&["42", "99", "123"], &[]).await.unwrap();
    assert_eq!(states(&found), [("42", "closed"), ("99", "open")]);
    assert_eq!(found[0].kind, EventKind::Closed);
    let sent = github.take();
    // The read by number is a query that changes nothing, of the connection's repository only.
    assert_eq!(lines(&sent), ["POST /graphql", RECENT]);
    assert_eq!(sent[0].variables(), r#"{"owner":"team","name":"repository","n0":7}"#);
    assert!(sent.iter().all(|sent| sent.authorization == "Bearer a-token"));

    // The number of an issue the scan found is known from then on.
    github.fetch(&["99"], &[]).await.unwrap();
    assert_eq!(github.sent()[0].variable("n0").as_number(), Some(9.0));
}

/// Ids of what was read, or the category of the failure.
fn code_or_ids(read: base::Result<Vec<TicketEvent>>) -> Result<Vec<String>, Code> {
    read.map(|events| events.into_iter().map(|event| event.object_id).collect())
        .map_err(|error| domain::code_of(&error))
}

#[tokio::test]
async fn an_issue_is_read_through_its_recorded_key_only_when_the_id_matches() {
    let github = github(|sent| {
        if sent.path != "/graphql" {
            return ok(arr![]);
        }
        by_number(sent, |number| match number {
            7 => node(42, 7, LATER).into(),
            // #8 now names another issue: it is not ticket 55, which is then looked for among recent issues.
            _ => node(77, 8, LATER).into(),
        })
    });
    // Nothing was read before: the recorded key is the only hint.
    let found = github.fetch(&["42", "55"], &[("42", "#7"), ("55", "#8")]).await.unwrap();
    assert_eq!(ids(&found), ["42"]);
    let sent = github.take();
    assert_eq!(lines(&sent), ["POST /graphql", RECENT]);
    assert_eq!(sent[0].variables(), r#"{"owner":"team","name":"repository","n0":7,"n1":8}"#);
    // A malformed key, or a number GitHub cannot name, never gets into a path or a query.
    let keys = [("56", "#8/../../x"), ("57", "#2147483648"), ("58", "#0"), ("59", "#٧")];
    assert!(github.fetch(&["56", "57", "58", "59"], &keys).await.unwrap().is_empty());
    assert_eq!(lines(&github.sent()), [RECENT]);
}

#[tokio::test]
async fn known_issues_are_read_fifty_to_a_request() {
    for (count, requests) in [(1, 1), (10, 1), (50, 1), (120, 3)] {
        let github = github(|sent| by_number(sent, |number| node(1000 + number, number, LATER).into()));
        let keys: Vec<(String, String)> =
            (1..=count).map(|number| ((1000 + number).to_string(), format!("#{number}"))).collect();
        let ids: Vec<&str> = keys.iter().map(|(id, _)| id.as_str()).collect();
        let hints: Vec<(&str, &str)> = keys.iter().map(|(id, key)| (id.as_str(), key.as_str())).collect();
        let found = github.fetch(&ids, &hints).await.unwrap();
        let read: Vec<(&str, &str)> = found
            .iter()
            .map(|event| (event.object_id.as_str(), ticket(event).identifier.as_deref().unwrap()))
            .collect();
        assert_eq!(read, hints);
        assert_eq!(github.sent().len(), requests, "{count} tickets");
    }
}

#[tokio::test]
async fn issues_github_cannot_find_are_left_out_and_any_other_error_fails_the_whole_read() {
    let current = Arc::new(Mutex::new(Object::new()));
    let answer = current.clone();
    let github = github(move |_| ok(&*answer.lock().unwrap()));
    let read = async |body: &Object| {
        *current.lock().unwrap() = body.clone();
        code_or_ids(github.fetch(&["42", "43"], &[("42", "#7"), ("43", "#8")]).await)
    };
    let not_found = || obj! { "type" => "NOT_FOUND", "message" => "raw provider text" };
    let repository = |repository: Object| obj! { "data" => obj! { "repository" => repository } };
    let one = || repository(obj! { "i0" => node(42, 7, LATER), "i1" => Value::Null });

    assert_eq!(read(&one().with("errors", arr![not_found()])).await, Ok(vec!["42".to_owned()]));
    let none = obj! { "data" => obj! { "repository" => Value::Null }, "errors" => arr![not_found()] };
    assert_eq!(read(&none).await, Ok(vec![]));

    let never = node(43, 8, "never");
    for invalid in [
        one().with("errors", arr![obj! { "type" => "RATE_LIMITED" }]),
        one().with("errors", arr![not_found(), obj! { "type" => "FORBIDDEN" }]),
        one().with("errors", "raw provider text"),
        obj! { "errors" => arr![obj! { "message" => "raw provider text" }] },
        obj! { "data" => Value::Null },
        repository(obj! { "i0" => node(42, 7, LATER) }),
        repository(obj! { "i0" => node(42, 7, LATER), "i1" => never }),
    ] {
        assert_eq!(read(&invalid).await, Err(Code::ProviderUnavailable), "{invalid:?}");
    }
}

#[tokio::test]
async fn an_issue_that_was_deleted_or_transferred_is_left_out_without_reading_further() {
    let github = github(|sent| {
        by_number(sent, |number| match number {
            8 => node(43, 3, LATER).with("repository", obj! { "nameWithOwner" => "elsewhere/repository" }).into(),
            10 => node(45, 10, LATER).with("state", "CLOSED").into(),
            _ => Value::Null,
        })
    });
    let keys = [("42", "#7"), ("43", "#8"), ("44", "#9"), ("45", "#10")];
    let found = github.fetch(&["42", "43", "44", "45"], &keys).await.unwrap();
    assert_eq!(states(&found), [("45", "closed")]);
    assert_eq!(lines(&github.sent()), ["POST /graphql"]);
}

#[tokio::test]
async fn a_failed_status_fails_the_whole_read_and_no_redirect_is_followed() {
    for (status, failure) in [
        (500, Code::ProviderUnavailable),
        (429, Code::ProviderUnavailable),
        (302, Code::ProviderUnavailable),
        (401, Code::ProviderDenied),
        (403, Code::ProviderDenied),
    ] {
        let github = github(move |_| Answer(status, obj! { "message" => "raw provider text" }.into()));
        let error = github.fetch(&["42", "45"], &[("42", "#7"), ("45", "#10")]).await.unwrap_err();
        assert_eq!(domain::code_of(&error), failure, "{status}");
        assert!(!format!("{error:?}").contains("raw provider text"));
        assert_eq!(github.sent().len(), 1);
    }
}

#[tokio::test]
async fn the_scan_for_unknown_issues_ends_after_ten_pages() {
    let github = github(|_| ok((1..=100).map(|number| row(number, LATER)).collect::<Vec<_>>()));
    assert!(github.fetch(&["5000"], &[]).await.unwrap().is_empty());
    let sent = github.sent();
    assert_eq!(sent.len(), 10);
    assert!(sent.iter().all(|sent| sent.method == Method::GET));
    assert_eq!(sent[9].parameter("page"), "10");
}
