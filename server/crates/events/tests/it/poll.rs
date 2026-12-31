use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use base::Result;
use bytes::Bytes;
use connectors::providerhttp;
use cstore::{EventConnection, EventPollSweep, EventProvider, Nullable};
use ctx::Ctx;
use domain::{Code, code_of};
use events::{
    Adapter, Capabilities, Connector, Credential, POLL_SETTLE_MS, PollOptions, PollResult, PolledPage, Poller,
    Port, SweepPage, Sweeper, UnreadableTime, Window,
};
use http::Request;

use crate::fakes::{ORIGIN, connection, connector, credential, event};

/// 2026-11-03T01:00:00.000Z.
const AT: f64 = 1_793_667_600_000.0;
const CURSOR: &str = "2026-11-03T01:00:00.000Z";
const LATER: &str = "2026-11-04T01:00:00.000Z";
/// Long after every change of these tests.
const NOW: i64 = 1_800_000_000_000;

fn seconds(count: i32) -> String {
    js::iso_string(AT + f64::from(count) * 1000.0)
}

/// What a tracker was asked for.
#[derive(Debug, PartialEq)]
enum Read {
    Page { since: Option<String> },
    Sweep { window: Window, after: Option<String> },
}

/// A tracker that answers scripted pages and records what each read asked for.
struct Paged {
    step_ms: f64,
    page: Box<dyn Fn(Option<&str>) -> PolledPage + Send + Sync>,
    sweep: Box<dyn Fn(Option<&str>) -> SweepPage + Send + Sync>,
    reads: Arc<Mutex<Vec<Read>>>,
}

impl Paged {
    fn new(page: impl Fn(Option<&str>) -> PolledPage + Send + Sync + 'static) -> Paged {
        let sweep = Box::new(|_: Option<&str>| panic!("no sweep is expected"));
        Paged { step_ms: 1000.0, page: Box::new(page), sweep, reads: Arc::default() }
    }

    fn sweeping(sweep: impl Fn(Option<&str>) -> SweepPage + Send + Sync + 'static) -> Paged {
        Paged { sweep: Box::new(sweep), ..Paged::new(|_| panic!("no page is expected")) }
    }

    /// The connector over this tracker, and what is asked of the tracker.
    fn connector(self) -> (Connector, Arc<Mutex<Vec<Read>>>) {
        let reads = self.reads.clone();
        (connector(vec![Box::new(self)]).unwrap(), reads)
    }
}

impl Adapter for Paged {
    fn provider(&self) -> EventProvider {
        EventProvider::Github
    }

    fn capabilities(&self) -> Capabilities {
        Capabilities { creatable: true, intake: true, poll: true, tickets: true, ..Capabilities::default() }
    }

    fn poller(&self) -> Option<&dyn Poller> {
        Some(self)
    }

    fn sweeper(&self) -> Option<&dyn Sweeper> {
        Some(self)
    }
}

#[async_trait]
impl Poller for Paged {
    async fn poll(&self, _: &Ctx, _: &EventConnection, _: &Credential, since: Option<&str>) -> Result<PolledPage> {
        self.reads.lock().unwrap().push(Read::Page { since: since.map(str::to_owned) });
        Ok((self.page)(since))
    }
}

#[async_trait]
impl Sweeper for Paged {
    fn step_ms(&self) -> f64 {
        self.step_ms
    }

    async fn sweep(
        &self,
        _: &Ctx,
        _: &EventConnection,
        _: &Credential,
        window: Window,
        after: Option<&str>,
    ) -> Result<SweepPage> {
        self.reads.lock().unwrap().push(Read::Sweep { window, after: after.map(str::to_owned) });
        Ok((self.sweep)(after))
    }
}

/// The GitHub connection whose last poll left this.
fn left(cursor: Option<&str>, sweep: Nullable<EventPollSweep>) -> EventConnection {
    let mut connection = connection(EventProvider::Github);
    connection.cursor = cursor.map(str::to_owned);
    connection.poll_sweep = sweep;
    connection
}

async fn poll(connector: &Connector, connection: &EventConnection, now: i64) -> Result<PollResult> {
    connector.poll(&Ctx::background(), connection, &credential(), PollOptions { now, timeout_ms: None }).await
}

fn ids(result: &PollResult) -> Vec<&str> {
    result.events.iter().map(|event| &*event.object_id).collect()
}

fn sweep(from: String, to: String, after: Option<&str>) -> EventPollSweep {
    EventPollSweep { from, to, after: after.map(str::to_owned) }
}

#[tokio::test]
async fn reads_a_page_from_the_cursor_and_the_next_from_how_far_that_page_reached() {
    // A page of 99 issues reaches a pull request, which is no event, changed later.
    let (connector, reads) = Paged::new(|since| {
        if since == Some(&*seconds(99)) {
            return PolledPage { events: vec![event("101", js::date_parse(LATER))], ..PolledPage::default() };
        }
        let events = (0..99).map(|index| event(&(index + 1).to_string(), AT + f64::from(index) * 1000.0)).collect();
        PolledPage { events, more: true, through: Some(AT + 100_000.0) }
    })
    .connector();
    let first = poll(&connector, &left(Some(CURSOR), Nullable::Absent), NOW).await.unwrap();
    assert_eq!((first.events.len(), first.cursor.clone(), first.more), (99, Some(seconds(100)), true));
    let second = poll(&connector, &left(first.cursor.as_deref(), Nullable::Absent), NOW).await.unwrap();
    assert_eq!((ids(&second), second.cursor.as_deref(), second.more), (vec!["101"], Some(LATER), false));
    let since = |count| Read::Page { since: Some(seconds(count)) };
    assert_eq!(*reads.lock().unwrap(), [since(-1), since(99)]);
}

#[tokio::test]
async fn reads_a_full_page_at_the_cursor_again_until_its_time_has_ended_and_then_sweeps_it() {
    let full = || (1..=100).map(|id| event(&id.to_string(), AT)).collect();
    let tracker = Paged {
        page: Box::new(move |_| PolledPage { events: full(), more: true, through: None }),
        ..Paged::sweeping(move |after| match after {
            None => SweepPage { events: full(), next: Some("cursor-100".into()) },
            Some(_) => {
                SweepPage { events: vec![event("101", AT), event("102", js::date_parse(LATER))], next: None }
            }
        })
    };
    let (connector, reads) = tracker.connector();
    let window = |after| sweep(seconds(-1), seconds(2), after);
    let ended = AT as i64 + 2000 + POLL_SETTLE_MS;

    let waiting = poll(&connector, &left(Some(CURSOR), Nullable::Absent), ended - 1).await.unwrap();
    assert_eq!((waiting.cursor.as_deref(), waiting.more, waiting.sweep), (Some(CURSOR), false, Nullable::Absent));
    let started = poll(&connector, &left(Some(CURSOR), Nullable::Null), ended).await.unwrap();
    assert_eq!((started.cursor.as_deref(), started.more), (Some(CURSOR), true));
    assert_eq!(started.sweep, Nullable::Value(window(None)));

    let first = poll(&connector, &left(Some(CURSOR), started.sweep), ended).await.unwrap();
    assert_eq!((first.events.len(), first.cursor.as_deref(), first.more), (100, Some(CURSOR), true));
    assert_eq!(first.sweep, Nullable::Value(window(Some("cursor-100"))));
    let last = poll(&connector, &left(Some(CURSOR), first.sweep), ended).await.unwrap();
    assert_eq!((ids(&last), last.cursor.clone(), last.more), (vec!["101", "102"], Some(seconds(2)), true));
    assert_eq!(last.sweep, Nullable::Null);

    let window = Window { from: AT - 1000.0, to: AT + 2000.0 };
    let swept = [Read::Sweep { window, after: None }, Read::Sweep { window, after: Some("cursor-100".into()) }];
    assert_eq!(reads.lock().unwrap()[2..], swept);
}

#[tokio::test]
async fn sweeps_the_whole_step_of_a_tracker_that_filters_by_the_minute() {
    let page = |_: Option<&str>| PolledPage { events: vec![event("1", AT)], more: true, through: None };
    let (connector, _) = Paged { step_ms: 60_000.0, ..Paged::new(page) }.connector();
    let cursor = seconds(30);
    let started = poll(&connector, &left(Some(&cursor), Nullable::Absent), NOW).await.unwrap();
    // The window begins at the step that holds a second before the cursor and ends a second after the cursor's step.
    assert_eq!(started.sweep, Nullable::Value(sweep(seconds(0), seconds(61), None)));
    let started = poll(&connector, &left(Some(CURSOR), Nullable::Absent), NOW).await.unwrap();
    assert_eq!(started.sweep, Nullable::Value(sweep(seconds(-60), seconds(61), None)));
}

#[tokio::test]
async fn sweeps_on_after_the_key_a_page_ended_with_and_ends_at_the_end_of_the_window() {
    let tracker = Paged::sweeping(|after| match after {
        Some("ORD-100") => {
            SweepPage { events: vec![event("10101", AT), event("10200", AT)], next: Some("ORD-200".into()) }
        }
        _ => SweepPage { events: vec![event("10201", AT)], next: None },
    });
    let (connector, reads) = tracker.connector();
    let window = |after| sweep(seconds(-60), seconds(1), Some(after));
    let first = poll(&connector, &left(Some(CURSOR), Nullable::Value(window("ORD-100"))), NOW).await.unwrap();
    assert_eq!((first.cursor.as_deref(), first.more), (Some(CURSOR), true));
    assert_eq!(first.sweep, Nullable::Value(window("ORD-200")));
    let last = poll(&connector, &left(Some(CURSOR), first.sweep.clone()), NOW).await.unwrap();
    assert_eq!((last.cursor, last.more, last.sweep), (Some(seconds(1)), true, Nullable::Null));
    // A cursor that is past the window already stays.
    let last = poll(&connector, &left(Some(LATER), first.sweep), NOW).await.unwrap();
    assert_eq!(last.cursor.as_deref(), Some(LATER));
    let window = Window { from: AT - 60_000.0, to: AT + 1000.0 };
    assert_eq!(reads.lock().unwrap()[0], Read::Sweep { window, after: Some("ORD-100".into()) });
}

#[tokio::test]
async fn fails_a_sweep_page_that_does_not_move_its_key_on() {
    let same = |_: Option<&str>| SweepPage { events: vec![event("1", AT)], next: Some("same".into()) };
    let (connector, _) = Paged::sweeping(same).connector();
    let connection = left(Some(CURSOR), Nullable::Value(sweep(seconds(-1), seconds(2), Some("same"))));
    let failed = poll(&connector, &connection, NOW).await;
    assert_eq!(code_of(&failed.unwrap_err()), Code::ProviderUnavailable);
}

#[tokio::test]
async fn moves_the_cursor_to_the_newest_change_of_a_page_with_more_after_it() {
    let events = || vec![event("a", AT + 1000.0), event("b", AT + 2000.0)];
    let (connector, reads) =
        Paged::new(move |_| PolledPage { events: events(), more: true, through: None }).connector();
    let result = poll(&connector, &left(Some(CURSOR), Nullable::Absent), NOW).await.unwrap();
    assert_eq!((result.cursor, result.more, reads.lock().unwrap().len()), (Some(seconds(2)), true, 1));
}

#[tokio::test]
async fn keeps_the_cursor_of_an_empty_last_page() {
    let (connector, _) = Paged::new(|_| PolledPage::default()).connector();
    let result = poll(&connector, &left(Some(CURSOR), Nullable::Absent), NOW).await.unwrap();
    assert_eq!(result, PollResult { cursor: Some(CURSOR.into()), ..PollResult::default() });
    let result = poll(&connector, &left(None, Nullable::Absent), NOW).await.unwrap();
    assert_eq!(result, PollResult::default());
}

#[tokio::test]
async fn fails_a_page_with_more_after_it_that_is_not_oldest_change_first() {
    let (a, b) = (|| event("a", AT + 1000.0), || event("b", AT + 2000.0));
    for (events, through) in [(vec![b(), a()], None), (vec![a(), b()], Some(AT))] {
        let page = PolledPage { events, more: true, through };
        let (connector, _) = Paged::new(move |_| page.clone()).connector();
        let failed = poll(&connector, &left(None, Nullable::Absent), NOW).await;
        assert_eq!(code_of(&failed.unwrap_err()), Code::ProviderUnavailable);
    }
}

#[tokio::test]
async fn never_moves_the_cursor_past_the_settled_time_or_back() {
    let now = AT + 600_000.0;
    // A page that reaches past the settled time ends the poll there.
    let page = move |_: Option<&str>| PolledPage {
        events: vec![event("a", now - 90_000.0)],
        more: true,
        through: Some(now - 1000.0),
    };
    let (connector, _) = Paged::new(page).connector();
    let result = poll(&connector, &left(None, Nullable::Absent), now as i64).await.unwrap();
    assert_eq!((result.cursor, result.more), (Some(js::iso_string(now - POLL_SETTLE_MS as f64)), false));

    let (connector, _) =
        Paged::new(|_| PolledPage { events: vec![event("a", AT)], ..PolledPage::default() }).connector();
    let cursor = js::iso_string(now);
    let result = poll(&connector, &left(Some(&cursor), Nullable::Absent), now as i64).await.unwrap();
    assert_eq!(result.cursor, Some(cursor));
}

#[tokio::test]
async fn fails_on_a_cursor_that_is_no_time_before_the_tracker_is_asked() {
    let (connector, reads) = Paged::new(|_| PolledPage::default()).connector();
    let failed = poll(&connector, &left(Some("yesterday"), Nullable::Absent), NOW).await.unwrap_err();
    assert!(failed.has::<UnreadableTime>());
    assert_eq!((code_of(&failed), reads.lock().unwrap().len()), (Code::InternalError, 0));
}

/// A tracker that is polled over HTTP.
struct OverHttp(Arc<providerhttp::Client>);

impl Adapter for OverHttp {
    fn provider(&self) -> EventProvider {
        EventProvider::Github
    }

    fn capabilities(&self) -> Capabilities {
        Capabilities { poll: true, ..Capabilities::default() }
    }

    fn poller(&self) -> Option<&dyn Poller> {
        Some(self)
    }
}

#[async_trait]
impl Poller for OverHttp {
    async fn poll(
        &self,
        ctx: &Ctx,
        connection: &EventConnection,
        _: &Credential,
        _: Option<&str>,
    ) -> Result<PolledPage> {
        let options = providerhttp::Options::default();
        self.0.request(ctx, &connection.origin, "/repos/team/repository/issues", &[], options).await?;
        Ok(PolledPage::default())
    }
}

#[tokio::test(start_paused = true)]
async fn ends_every_request_of_a_poll_within_the_time_it_is_given() {
    let sent = Arc::new(AtomicUsize::new(0));
    let counted = sent.clone();
    let silent = move |_: Request<Bytes>| {
        counted.fetch_add(1, Ordering::SeqCst);
        std::future::pending()
    };
    let http = Arc::new(providerhttp::Client::new(Arc::new(silent), vec![ORIGIN.into()], false));
    let connector = Connector::new(http.clone(), vec![Box::new(OverHttp(http))]).unwrap();
    let began = tokio::time::Instant::now();
    let options = PollOptions { now: NOW, timeout_ms: Some(50) };
    let connection = left(None, Nullable::Absent);
    let failed = connector.poll(&Ctx::background(), &connection, &credential(), options).await;
    assert_eq!(code_of(&failed.unwrap_err()), Code::ProviderUnavailable);
    assert_eq!((began.elapsed(), sent.load(Ordering::SeqCst)), (Duration::from_millis(50), 1));
}
