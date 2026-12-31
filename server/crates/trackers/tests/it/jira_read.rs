use std::time::Duration;

use base64::Engine;
use base64::prelude::BASE64_STANDARD;
use cruntime::EventKind;
use cstore::{EventProvider, Nullable};
use domain::Code;
use events::{Credential, TicketEvent};
use jsjson::{Object, Value, arr, obj};

use crate::fake::{AT, Answer, Fake, LATER, Sent, code, ids, lines, ok, time};

const MYSELF: &str = "/rest/api/3/myself";

fn jira(answers: impl Fn(&Sent) -> Answer + Send + Sync + 'static) -> Fake {
    Fake::new(EventProvider::Jira, answers)
}

/// A Jira whose user is in a time zone and whose searches answer `found`.
fn jira_in(zone: &'static str, found: impl Fn(&str) -> Object + Send + Sync + 'static) -> Fake {
    jira(move |sent| match sent.path.as_str() {
        MYSELF => ok(obj! { "accountId" => "me", "timeZone" => zone }),
        _ => ok(found(&sent.parameter("jql"))),
    })
}

fn found(issues: Vec<Object>) -> Object {
    obj! { "isLast" => true, "issues" => issues }
}

fn issue(number: usize) -> Object {
    let status = obj! { "name" => "In Progress", "statusCategory" => obj! { "key" => "indeterminate" } };
    let fields = obj! {
        "summary" => "Order issue",
        "description" => Value::Null,
        "created" => AT,
        "updated" => LATER,
        "status" => status,
        "labels" => ["Backend", "backend "],
        "priority" => Value::Null,
    };
    obj! { "id" => number.to_string(), "key" => format!("ORD-{number}"), "fields" => fields }
}

fn with_field(mut issue: Object, name: &str, value: impl Into<Value>) -> Object {
    issue.object_mut("fields").unwrap().set(name, value);
    issue
}

/// The JQL of each search so far.
fn searches(jira: &Fake) -> Vec<String> {
    let sent = jira.sent();
    sent.iter().filter(|sent| sent.path != MYSELF).map(|sent| sent.parameter("jql")).collect()
}

#[tokio::test]
async fn an_issue_keeps_its_identity_text_and_link_and_one_in_a_done_status_is_closed() {
    let text = |text: &str| obj! { "type" => "text", "text" => text };
    let paragraph = |content: Vec<Object>| obj! { "type" => "paragraph", "content" => content };
    let description = obj! {
        "type" => "doc",
        "content" => [paragraph(vec![text("Expected"), text("behavior")]), paragraph(vec![]), paragraph(vec![text("last")])],
    };
    let done = obj! { "statusCategory" => obj! { "key" => "done" } };
    let issue = with_field(with_field(issue(1), "description", description), "status", done);
    let mut jira = jira(move |_| ok(found(vec![issue.clone()])));
    jira.credential = Credential { token: "jira-secret".into(), username: Some("fixture@example.test".into()) };
    let polled = jira.poll().await.unwrap();
    let event = &polled.events[0];
    assert_eq!((event.object_id.as_str(), event.revision.as_str(), event.kind), ("1", LATER, EventKind::Closed));
    assert_eq!(event.body, "Expected\nbehavior\n\nlast");
    assert_eq!(event.url.as_deref(), Some("https://example.atlassian.net/browse/ORD-1"));
    let basic = BASE64_STANDARD.encode("fixture@example.test:jira-secret");
    assert_eq!(jira.last().authorization, format!("Basic {basic}"));
}

#[tokio::test]
async fn a_token_without_a_username_is_sent_as_a_bearer_token() {
    let mut jira = jira(|_| ok(found(vec![])));
    for username in [None, Some(String::new())] {
        jira.credential.username = username;
        jira.poll().await.unwrap();
        assert_eq!(jira.last().authorization, "Bearer a-token");
    }
}

#[tokio::test]
async fn priorities_are_read_by_name_and_the_status_as_jira_spells_it() {
    let names = ["Highest", "High", "medium", " Low ", "Lowest", "Blocker"];
    let named = names.into_iter().enumerate();
    let mut issues: Vec<Object> =
        named.map(|(at, name)| with_field(issue(at + 1), "priority", obj! { "name" => name })).collect();
    issues.push(issue(7));
    let jira = jira(move |_| ok(found(issues.clone())));
    let polled = jira.poll().await.unwrap();
    let priority = |event: &TicketEvent| event.ticket.as_ref().unwrap().priority;
    let priorities: Vec<Option<i64>> = polled.events.iter().map(priority).collect();
    assert_eq!(priorities, [Some(1), Some(2), Some(3), Some(4), Some(5), None, None]);
    let ticket = polled.events[0].ticket.as_ref().unwrap();
    assert_eq!((ticket.identifier.as_deref(), ticket.state.as_deref()), (Some("ORD-1"), Some("In Progress")));
    assert_eq!((&ticket.labels[..], ticket.created_at), (&["backend".to_owned()][..], Some(time(AT))));
    let fields = "summary,description,status,created,updated,labels,priority";
    assert_eq!(
        (jira.last().parameter("fields").as_str(), jira.last().parameter("maxResults").as_str()),
        (fields, "100")
    );
}

#[tokio::test]
async fn a_window_is_swept_in_issue_key_order_with_its_ends_in_the_time_zone_of_the_user() {
    let jira = jira_in("America/New_York", |jql| {
        if jql.contains(r#"key > "ORD-200""#) {
            return found(vec![issue(201)]);
        }
        obj! { "isLast" => false, "nextPageToken" => "unused", "issues" => [issue(101), issue(200)] }
    });
    let (from, to) = ("2026-11-03T00:59:00.000Z", "2026-11-03T01:00:01.000Z");
    let mut jira = jira.at_cursor(AT).in_sweep(from, to, Some("ORD-100"));
    let first = jira.poll().await.unwrap();
    assert_eq!((first.cursor.as_deref(), first.more), (Some(AT), true));
    assert_eq!(first.sweep.get().unwrap().after.as_deref(), Some("ORD-200"));
    jira.record(&first);
    let last = jira.poll().await.unwrap();
    assert_eq!((last.cursor.as_deref(), last.more, last.sweep), (Some(to), true, Nullable::Null));

    let window = r#"project = "ORD" AND updated >= "2026-11-02 19:59" AND updated < "2026-11-02 20:01""#;
    let page = |after: &str| format!(r#"{window} AND key > "{after}" ORDER BY key ASC"#);
    assert_eq!(searches(&jira), [page("ORD-100"), page("ORD-200")]);
    // The page token is never asked for.
    assert!(jira.sent().iter().all(|sent| !sent.path.contains("nextPageToken")));
}

#[tokio::test]
async fn a_sweep_key_that_is_no_issue_key_never_reaches_jql() {
    for after in [r#"ORD-1" OR key > "A-1"#, "ORD", "ORD-1234567890123456", ""] {
        let jira = jira_in("UTC", |_| found(vec![]));
        let jira = jira.at_cursor(AT).in_sweep(AT, LATER, Some(after));
        assert_eq!(code(jira.poll().await), Code::ProviderUnavailable, "{after}");
        assert!(jira.sent().is_empty());
    }
}

#[tokio::test]
async fn a_scope_that_is_no_project_key_never_reaches_jql() {
    let mut jira = jira_in("UTC", |_| found(vec![]));
    for scope in [r#"ORD" OR project = "B"#, "1ORD", "ORD-1", ""] {
        jira.connection.scope = scope.into();
        assert_eq!(code(jira.poll().await), Code::InvalidInput, "{scope}");
        assert_eq!(code(jira.fetch(&["1"], &[]).await), Code::InvalidInput, "{scope}");
    }
    assert!(jira.sent().is_empty());
}

#[tokio::test]
async fn a_cursor_is_written_as_the_users_wall_clock_time_and_the_zone_asked_for_once() {
    for (cursor, written) in [
        // New York is five hours behind UTC.
        ("2026-11-03T01:00:00.000Z", "2026-11-02 19:59"),
        // Twenty minutes before New York sets its clocks back from 02:00 EDT: the wall-clock hour after recurs.
        ("2026-11-01T05:40:00.000Z", "2026-10-31 22:39"),
        // Before the epoch's year begins in New York.
        ("1970-01-01T00:00:00.500Z", "1969-12-31 19:00"),
    ] {
        let jira = jira_in("America/New_York", |_| found(vec![])).at_cursor(cursor);
        let polled = jira.poll().await.unwrap();
        assert_eq!((polled.events.len(), polled.cursor.as_deref(), polled.more), (0, Some(cursor), false));
        jira.poll().await.unwrap();
        let jql = format!(r#"project = "ORD" AND updated >= "{written}" ORDER BY updated ASC"#);
        assert_eq!(searches(&jira), [jql.clone(), jql]);
        assert_eq!(jira.sent().iter().filter(|sent| sent.path == MYSELF).count(), 1);
    }
}

/// A window's ends are written around the hour New York's clocks show twice, 05:00 to 07:00 UTC on November 1, so that
/// neither names an instant inside the window.
#[tokio::test]
async fn the_ends_of_a_window_stay_outside_it_when_the_wall_clock_repeats() {
    for (from, to, written) in [
        // Before the clocks are set back the start may be read as the later of its two instants.
        ("2026-11-01T05:00:00.000Z", "2026-11-01T05:01:00.000Z", ("2026-10-31 22:00", "2026-11-01 01:01")),
        // After they are the end may be read as the earlier one.
        ("2026-11-01T06:10:00.000Z", "2026-11-01T06:11:30.000Z", ("2026-11-01 01:10", "2026-11-01 04:12")),
        ("2026-11-01T09:10:00.000Z", "2026-11-01T09:11:00.000Z", ("2026-11-01 04:10", "2026-11-01 04:11")),
    ] {
        let jira = jira_in("America/New_York", |_| found(vec![]));
        let jira = jira.at_cursor(from).in_sweep(from, to, None);
        jira.poll().await.unwrap();
        let (start, end) = written;
        let window = format!(r#"project = "ORD" AND updated >= "{start}" AND updated < "{end}" ORDER BY key ASC"#);
        assert_eq!(searches(&jira), [window], "{from}");
    }
}

#[tokio::test(start_paused = true)]
async fn the_zone_of_a_user_is_asked_for_again_after_ten_minutes() {
    let jira = jira_in("Asia/Seoul", |_| found(vec![])).at_cursor(AT);
    let asked = || jira.take().iter().filter(|sent| sent.path == MYSELF).count();
    jira.poll().await.unwrap();
    assert_eq!(asked(), 1);
    tokio::time::advance(Duration::from_millis(10 * 60_000 - 1)).await;
    jira.poll().await.unwrap();
    assert_eq!(asked(), 0);
    tokio::time::advance(Duration::from_millis(1)).await;
    jira.poll().await.unwrap();
    assert_eq!(asked(), 1);
}

#[tokio::test]
async fn a_poll_fails_when_the_user_has_no_known_time_zone() {
    for zone in [Value::Undefined, "Nowhere/City".into(), "".into(), 9.into()] {
        let jira = jira(move |_| ok(obj! { "accountId" => "me", "timeZone" => &zone })).at_cursor(AT);
        assert_eq!(code(jira.poll().await), Code::ProviderUnavailable);
        assert_eq!(lines(&jira.sent()), [format!("GET {MYSELF}")]);
    }
}

#[tokio::test]
async fn issues_are_read_by_id_in_batches_of_fifty_within_the_project() {
    let jira = jira(|sent| {
        let jql = sent.parameter("jql");
        let ids = jql.strip_prefix(r#"project = "ORD" AND id in ("#).unwrap().strip_suffix(')').unwrap();
        // The first two of each batch are still there; an issue that was not asked for is not taken over.
        let first = ids.split(',').take(2).map(|id| issue(id.parse().unwrap()));
        ok(found(first.chain([issue(999)]).collect()))
    });
    let numbers: Vec<String> = (1..=120).map(|number| number.to_string()).collect();
    let asked: Vec<&str> = numbers.iter().map(String::as_str).collect();
    let read = jira.fetch(&asked, &[]).await.unwrap();
    assert_eq!(ids(&read), ["1", "2", "51", "52", "101", "102"]);
    let sent = jira.take();
    assert_eq!(sent.len(), 3);
    assert_eq!(sent[0].parameter("jql"), format!(r#"project = "ORD" AND id in ({})"#, asked[..50].join(",")));
    // Nothing is asked for when one of them is no id, in whichever batch it is.
    for at in [0, 60] {
        let mut asked = asked.clone();
        asked[at] = "1) OR (project = OTHER";
        assert_eq!(code(jira.fetch(&asked, &[]).await), Code::InvalidInput);
        assert!(jira.sent().is_empty(), "{at}");
    }
}

#[tokio::test]
async fn every_page_of_a_batch_is_read_and_a_hundredth_that_goes_on_fails() {
    let jira = jira(|sent| match sent.parameter("nextPageToken").as_str() {
        "" => ok(obj! { "nextPageToken" => "a b&c", "issues" => [issue(1)] }),
        "a b&c" => ok(obj! { "nextPageToken" => "", "issues" => [issue(2)] }),
        token => panic!("unexpected token {token}"),
    });
    assert_eq!(ids(&jira.fetch(&["1", "2"], &[]).await.unwrap()), ["1", "2"]);

    let endless = Fake::new(EventProvider::Jira, |_| ok(obj! { "nextPageToken" => "again", "issues" => arr![] }));
    assert_eq!(code(endless.fetch(&["1"], &[]).await), Code::ProviderUnavailable);
    assert_eq!(endless.sent().len(), 100);
}
