use cruntime::EventKind;
use cstore::{EventProvider, Nullable};
use domain::Code;
use events::TicketEvent;
use jsjson::{Object, Value, obj};

use crate::fake::{AT, Answer, Fake, LATER, Sent, code, data, ids, lines, ok, seconds, time};

fn linear(answers: impl Fn(&Sent) -> Answer + Send + Sync + 'static) -> Fake {
    Fake::new(EventProvider::Linear, answers)
}

fn issue(id: &str, created: &str, updated: &str) -> Object {
    obj! {
        "id" => id,
        "identifier" => format!("ABC-{id}"),
        "title" => "Linear issue",
        "description" => "Detail",
        "url" => format!("https://linear.app/team/issue/{id}"),
        "priority" => 0,
        "createdAt" => created,
        "updatedAt" => updated,
        "state" => obj! { "type" => "started", "name" => "In Progress" },
        "labels" => obj! { "nodes" => [obj! { "name" => "Agent" }] },
    }
}

fn page(issues: &[Object], info: Object) -> Answer {
    data("issues", obj! { "nodes" => issues, "pageInfo" => info })
}

/// The answer to a query whose only page these are.
fn all(issues: &[Object]) -> Answer {
    page(issues, obj! { "hasNextPage" => false })
}

/// Pages with more issues after the first and before the last.
fn ends(first: Vec<Object>, last: Vec<Object>) -> impl Fn(&Sent) -> Answer {
    move |sent| match sent.variable("last") {
        Value::Undefined => page(&first, obj! { "hasNextPage" => true, "hasPreviousPage" => false }),
        _ => page(&last, obj! { "hasNextPage" => false, "hasPreviousPage" => true }),
    }
}

#[tokio::test]
async fn a_team_is_polled_with_an_authenticated_query_whose_failure_is_no_unknown_outcome() {
    let mut linear = linear(|_| all(&[issue("linear-id", AT, AT), issue("changed", AT, LATER)]));
    linear.credential.token = "linear-secret".into();
    let polled = linear.poll().await.unwrap();
    assert_eq!(ids(&polled.events), ["linear-id", "changed"]);
    assert_eq!(polled.events[0].kind, EventKind::Created);
    assert_eq!((polled.events[1].kind, polled.events[1].revision.as_str()), (EventKind::Updated, LATER));
    let sent = linear.last();
    assert_eq!((sent.line().as_str(), sent.authorization.as_str()), ("POST /graphql", "linear-secret"));

    let failing = Fake::new(EventProvider::Linear, |_| Answer(500, Value::Null));
    assert_eq!(code(failing.poll().await), Code::ProviderUnavailable);
    assert_eq!(code(failing.fetch(&["a"], &[]).await), Code::ProviderUnavailable);
}

#[tokio::test]
async fn a_window_is_swept_in_creation_order_after_the_creation_time_and_ids_it_read() {
    let issues =
        [("lin-8", -50), ("lin-9", -40), ("lin-10", -40)].map(|(id, created)| issue(id, &seconds(created), AT));
    let linear = linear(ends(issues.to_vec(), vec![]));
    let (from, to) = (seconds(-1), seconds(1));
    let after = format!("{} lin-7", seconds(-60));
    let mut linear = linear.at_cursor(AT).in_sweep(&from, &to, Some(&after));
    let polled = linear.poll().await.unwrap();
    assert_eq!((polled.cursor.as_deref(), polled.more), (Some(AT), true));
    let sweep = polled.sweep.get().unwrap();
    assert_eq!((&sweep.from, &sweep.to), (&from, &to));
    assert_eq!(sweep.after, Some(format!("{} lin-9,lin-10", seconds(-40))));
    let sent = linear.take();
    assert_eq!(sent.len(), 1);
    assert!(sent[0].query().contains("orderBy: createdAt"));
    let variables = |created: &str, ids: &str| {
        format!(
            r#"{{"filter":{{"team":{{"key":{{"eq":"ABC"}}}},"updatedAt":{{"gte":"{from}","lt":"{to}"}},"createdAt":{{"gte":"{created}"}},"id":{{"nin":[{ids}]}}}},"first":100}}"#
        )
    };
    assert_eq!(sent[0].variables(), variables(&seconds(-60), r#""lin-7""#));

    linear.record(&polled);
    linear.poll().await.unwrap();
    assert_eq!(linear.last().variables(), variables(&seconds(-40), r#""lin-9","lin-10""#));
}

#[tokio::test]
async fn a_sweep_key_keeps_the_ids_of_earlier_pages_created_at_the_same_time() {
    let same = vec![issue("c", AT, AT), issue("d", AT, AT)];
    let linear = linear(ends(same.clone(), same));
    let linear = linear.at_cursor(AT).in_sweep(AT, LATER, Some(&format!("{AT} a,b")));
    let polled = linear.poll().await.unwrap();
    assert_eq!(polled.sweep.get().unwrap().after, Some(format!("{AT} a,b,c,d")));
}

#[tokio::test]
async fn a_sweep_key_that_is_not_milos_own_is_refused_before_anything_is_sent() {
    let long = format!("{AT} {}", "a".repeat(100_000));
    for after in ["", AT, "never lin-7", &format!("{AT} "), &long] {
        let linear = linear(|_| all(&[])).at_cursor(AT).in_sweep(AT, LATER, Some(after));
        assert_eq!(code(linear.poll().await), Code::ProviderUnavailable);
        assert!(linear.sent().is_empty());
    }
}

#[tokio::test]
async fn changes_since_the_cursor_are_asked_for_and_the_last_page_when_the_first_lists_its_newest_first() {
    let first = vec![issue("z", AT, LATER), issue("y", AT, &seconds(50))];
    let last = vec![issue("b", AT, &seconds(2)), issue("a", AT, &seconds(1))];
    let linear = linear(ends(first, last)).at_cursor(AT);
    let polled = linear.poll().await.unwrap();
    assert_eq!((ids(&polled.events), polled.cursor, polled.more), (vec!["a", "b"], Some(seconds(2)), true));
    let since = seconds(-1);
    let filter = format!(r#"{{"team":{{"key":{{"eq":"ABC"}}}},"updatedAt":{{"gte":"{since}"}}}}"#);
    let sent = linear.sent();
    let variables: Vec<String> = sent.iter().map(Sent::variables).collect();
    assert_eq!(variables, ["first", "last"].map(|end| format!(r#"{{"filter":{filter},"{end}":100}}"#)));
    assert!(sent[0].query().contains("orderBy: updatedAt, filter: $filter"));
}

#[tokio::test]
async fn a_page_listed_least_recently_updated_first_is_read_on_from_without_asking_again() {
    let oldest = vec![issue("a", AT, &seconds(1)), issue("b", AT, &seconds(2))];
    let linear = linear(ends(oldest, vec![])).at_cursor(AT);
    let polled = linear.poll().await.unwrap();
    assert_eq!((ids(&polled.events), polled.cursor, polled.more), (vec!["a", "b"], Some(seconds(2)), true));
    assert_eq!(linear.sent().len(), 1);
}

#[tokio::test]
async fn a_page_whose_issues_share_one_time_is_told_apart_by_the_last_page() {
    let (early, same, late) = (seconds(1), seconds(2), seconds(3));
    for (last, taken) in [
        // An earlier time at the end shows the newest listed first.
        ([&same, &early], ["last-1", "last-0"]),
        ([&late, &same], ["first-0", "first-1"]),
        ([&same, &same], ["first-0", "first-1"]),
    ] {
        let first = ["first-0", "first-1"].map(|id| issue(id, &same, AT)).to_vec();
        let last = [issue("last-0", last[0], AT), issue("last-1", last[1], AT)].to_vec();
        let linear = linear(ends(first, last)).at_cursor(AT).in_sweep(AT, LATER, None);
        let polled = linear.poll().await.unwrap();
        assert_eq!(ids(&polled.events), taken);
        assert_eq!(linear.sent().len(), 2);
    }
}

#[tokio::test]
async fn identifiers_state_names_and_labels_are_read_and_priority_zero_is_none() {
    let priorities = [Value::from(1), 0.into(), 4.into(), 5.into(), 1.5.into(), Value::Null, "2".into()];
    let issues: Vec<Object> =
        priorities.into_iter().map(|priority| issue("1", AT, LATER).with("priority", priority)).collect();
    let linear = linear(move |_| all(&issues));
    let polled = linear.poll().await.unwrap();
    let priority = |event: &TicketEvent| event.ticket.as_ref().unwrap().priority;
    let priorities: Vec<Option<i64>> = polled.events.iter().map(priority).collect();
    assert_eq!(priorities, [Some(1), None, Some(4), None, None, None, None]);
    let ticket = polled.events[0].ticket.as_ref().unwrap();
    assert_eq!((ticket.identifier.as_deref(), ticket.state.as_deref()), (Some("ABC-1"), Some("In Progress")));
    assert_eq!((&ticket.labels[..], ticket.created_at), (&["agent".to_owned()][..], Some(time(AT))));
}

#[tokio::test]
async fn issues_are_read_by_id_through_a_query_filtered_to_the_team() {
    let linear = linear(|_| all(&[issue("b", AT, LATER)]));
    // Linear answers no issue that is gone or left the team.
    let read = linear.fetch(&["a", "b"], &[]).await.unwrap();
    assert_eq!(ids(&read), ["b"]);
    assert_eq!(read[0].ticket.as_ref().unwrap().identifier.as_deref(), Some("ABC-b"));
    let sent = linear.take();
    assert_eq!(lines(&sent), ["POST /graphql"]);
    assert_eq!(sent[0].variables(), r#"{"team":"ABC","ids":["a","b"],"after":null}"#);
    assert!(sent[0].query().starts_with("query "));

    let many: Vec<String> = (0..51).map(|number| number.to_string()).collect();
    linear.fetch(&many.iter().map(String::as_str).collect::<Vec<_>>(), &[]).await.unwrap();
    let asked: Vec<usize> =
        linear.sent().iter().map(|sent| sent.variable("ids").as_array().unwrap().len()).collect();
    assert_eq!(asked, [50, 1]);
}

#[tokio::test]
async fn every_page_of_issues_by_id_is_read_and_a_hundredth_that_goes_on_fails() {
    let linear = linear(|sent| match sent.variable("after").as_js() {
        None => page(&[issue("a", AT, AT)], obj! { "hasNextPage" => true, "endCursor" => "cursor-a" }),
        Some(after) => {
            assert_eq!(*after, "cursor-a");
            all(&[issue("b", AT, AT)])
        }
    });
    assert_eq!(ids(&linear.fetch(&["a", "b"], &[]).await.unwrap()), ["a", "b"]);

    let more = obj! { "hasNextPage" => true, "endCursor" => "again" };
    let endless = Fake::new(EventProvider::Linear, move |_| page(&[], more.clone()));
    assert_eq!(code(endless.fetch(&["a"], &[]).await), Code::ProviderUnavailable);
    assert_eq!(endless.sent().len(), 100);
}

#[tokio::test]
async fn a_completed_or_canceled_issue_is_closed() {
    for kind in ["completed", "canceled"] {
        let closed = issue("a", AT, AT).with("state", obj! { "type" => kind, "name" => "Done" });
        let linear = linear(move |_| all(std::slice::from_ref(&closed)));
        assert_eq!(linear.fetch(&["a"], &[]).await.unwrap()[0].kind, EventKind::Closed, "{kind}");
    }
}

#[tokio::test]
async fn an_error_or_an_issue_that_cannot_be_read_fails_the_whole_read_and_no_other_origin_is_asked() {
    let errors = linear(|_| ok(obj! { "errors" => [obj! { "message" => "raw provider text" }] }));
    let error = errors.fetch(&["a"], &[]).await.unwrap_err();
    assert_eq!(domain::code_of(&error), Code::ProviderUnavailable);
    assert!(!format!("{error:?}").contains("raw provider text"));

    let mut unreadable = linear(|_| all(&[issue("b", AT, AT), issue("a", AT, "never")]));
    assert_eq!(code(unreadable.fetch(&["a"], &[]).await), Code::ProviderUnavailable);
    unreadable.take();
    unreadable.connection.origin = "https://attacker.example".into();
    assert_eq!(code(unreadable.fetch(&["a"], &[]).await), Code::InvalidInput);
    assert!(unreadable.sent().is_empty());
}

#[tokio::test]
async fn a_first_poll_asks_for_everything_and_ends_with_the_newest_change() {
    let linear = linear(|_| all(&[issue("a", AT, LATER)]));
    let polled = linear.poll().await.unwrap();
    assert_eq!((polled.cursor.as_deref(), polled.more, polled.sweep), (Some(LATER), false, Nullable::Absent));
    assert_eq!(
        *linear.last().variable("filter").member("updatedAt").member("gte"),
        "1970-01-01T00:00:00.000Z".into()
    );
}
