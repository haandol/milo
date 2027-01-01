use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, Weak};

use base::Result;
use control_testkit::{Dispatch, FakeTracker, JudgedRuns, Poll, TestClock, TicketQuestion};
use cruntime::EventKind;
use domain::{Code, ensure};
use events::{PollResult, TicketEvent, TicketMetadata};

/// How long a provider lets a request take, whatever its caller allows.
const REQUEST_MS: i64 = 15_000;
/// How long the tracker takes for a page of the changes a poll has left to read.
const PAGE_MS: i64 = 1_000;

/// How the tracker of a scope answers each request, a poll or a read alike. A request that its own time ends first fails.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Answers {
    AtOnce,
    /// After as many milliseconds.
    After(i64),
    Never,
}

/// A read of tickets through a connection.
#[derive(Clone, Debug)]
pub struct Read {
    /// The scope of the connection.
    pub scope: String,
    pub object_ids: Vec<String>,
    pub sent: i64,
    /// None while it is under way.
    pub ended: Option<i64>,
    pub is_answered: bool,
    /// How many judgements of the work that has to stop came before it.
    pub judgements: usize,
}

impl Read {
    /// Whether the tracker answered it and it asked for the ticket.
    pub fn answered(&self, object_id: &str) -> bool {
        self.is_answered && self.asks_for(object_id)
    }

    pub fn asks_for(&self, object_id: &str) -> bool {
        self.object_ids.iter().any(|asked| asked == object_id)
    }

    /// When it ended.
    #[track_caller]
    pub fn ended(&self) -> i64 {
        self.ended.unwrap_or_else(|| panic!("a read still under way: {self:?}"))
    }

    #[track_caller]
    pub fn took_ms(&self) -> i64 {
        self.ended() - self.sent
    }
}

/// The trackers of a test's connections, one for each scope, which answer in their own time on the test's clock. Requests
/// under way together each take their time from their own start. The tickets are those of the world's tracker.
pub struct TimedTrackers {
    clock: Arc<TestClock>,
    tracker: Weak<FakeTracker>,
    runs: Weak<JudgedRuns>,
    state: Mutex<State>,
}

#[derive(Default)]
struct State {
    answers: HashMap<String, Answers>,
    filed: HashMap<String, Vec<TicketEvent>>,
    pages_left: HashMap<String, usize>,
    pages_read: HashMap<String, usize>,
    reads: Vec<Read>,
}

impl TimedTrackers {
    /// Lets the tracker of the dispatcher answer in time, every scope's at once until a test says otherwise.
    pub fn of(dispatch: &Dispatch) -> Arc<TimedTrackers> {
        let trackers = Arc::new(TimedTrackers {
            clock: dispatch.clock.clone(),
            tracker: Arc::downgrade(&dispatch.tracker),
            runs: Arc::downgrade(&dispatch.runs),
            state: Mutex::default(),
        });
        let polled = trackers.clone();
        dispatch.tracker.polled.wait(move |poll| {
            let trackers = polled.clone();
            async move { trackers.poll(poll).await }
        });
        let fetched = trackers.clone();
        dispatch.tracker.fetched.wait(move |question| {
            let trackers = fetched.clone();
            async move { trackers.read(question).await }
        });
        trackers
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Sets how the scope's tracker answers from now on.
    pub fn answer(&self, scope: &str, answers: Answers) {
        self.state().answers.insert(scope.to_owned(), answers);
    }

    /// Files an issue with the scope's tracker, which its polls find from now on.
    pub fn file(&self, scope: &str, object_id: &str, ticket: TicketMetadata) {
        let now = self.clock.now() as f64;
        let issue = TicketEvent {
            object_id: object_id.to_owned(),
            revision: js::iso_string(now),
            occurred_at: now,
            title: filed_title(scope),
            body: "Fix the spelling.".to_owned(),
            url: Some(format!("https://github.com/{scope}/issues/{object_id}")),
            ticket: Some(ticket),
            ..TicketEvent::new(EventKind::Created)
        };
        self.state().filed.entry(scope.to_owned()).or_default().push(issue);
    }

    /// A person edits the text of an issue filed before, which its polls find from now on.
    pub fn edit(&self, scope: &str, object_id: &str, body: &str) {
        let now = self.clock.now() as f64;
        let mut state = self.state();
        let filed = state.filed.get_mut(scope).expect("an issue of the scope");
        let issue = filed.iter_mut().find(|issue| issue.object_id == object_id).expect("the filed issue");
        issue.kind = EventKind::Updated;
        issue.revision = js::iso_string(now);
        issue.occurred_at = now;
        issue.body = body.to_owned();
    }

    /// Leaves the scope's polls as many pages of changes to read, each of which takes a second.
    pub fn leave_pages(&self, scope: &str, pages: usize) {
        self.state().pages_left.insert(scope.to_owned(), pages);
    }

    /// How many of these pages were read.
    pub fn pages_read(&self, scope: &str) -> usize {
        self.state().pages_read.get(scope).copied().unwrap_or_default()
    }

    /// The reads of tickets so far, in the order they were sent.
    pub fn reads(&self) -> Vec<Read> {
        self.state().reads.clone()
    }

    /// Takes as long as the answer does; it fails when the time of the request ends first.
    async fn take(&self, answers: Answers, timeout_ms: Option<i64>) -> Result<()> {
        let most = timeout_ms.unwrap_or(REQUEST_MS).min(REQUEST_MS);
        let takes = match answers {
            Answers::AtOnce => 0,
            Answers::After(ms) => ms,
            Answers::Never => i64::MAX,
        };
        self.clock.pass(takes.min(most)).await;
        ensure(takes <= most, Code::ProviderUnavailable)
    }

    fn answers(&self, scope: &str) -> Answers {
        self.state().answers.get(scope).copied().unwrap_or(Answers::AtOnce)
    }

    async fn poll(&self, poll: Poll) -> Result<PollResult> {
        let (scope, timeout_ms) = (poll.connection.scope, poll.options.timeout_ms);
        self.take(self.answers(&scope), timeout_ms).await?;
        let pages_left = self.state().pages_left.get(&scope).copied().unwrap_or_default();
        if pages_left > 0 {
            self.take(Answers::After(PAGE_MS), timeout_ms).await?;
            let mut state = self.state();
            state.pages_left.insert(scope.clone(), pages_left - 1);
            *state.pages_read.entry(scope.clone()).or_default() += 1;
        }
        let events = self.state().filed.get(&scope).cloned().unwrap_or_default();
        let cursor = events.last().map(|event| event.revision.clone()).or(poll.connection.cursor);
        Ok(PollResult { events, cursor, more: pages_left > 1, ..PollResult::default() })
    }

    async fn read(&self, question: TicketQuestion) -> Result<Vec<TicketEvent>> {
        let scope = question.connection.scope;
        let judgements = self.runs.upgrade().map_or(0, |runs| runs.judgements().len());
        let index = {
            let mut state = self.state();
            state.reads.push(Read {
                scope: scope.clone(),
                object_ids: question.object_ids.clone(),
                sent: self.clock.now(),
                ended: None,
                is_answered: false,
                judgements,
            });
            state.reads.len() - 1
        };
        let answered = self.take(self.answers(&scope), question.timeout_ms).await;
        {
            let read = &mut self.state().reads[index];
            read.ended = Some(self.clock.now());
            read.is_answered = answered.is_ok();
        }
        answered?;
        let Some(tracker) = self.tracker.upgrade() else { return Ok(Vec::new()) };
        let tickets = question.object_ids.iter().filter_map(|object_id| {
            let url = format!("https://github.com/{scope}/issues/{object_id}");
            Some(TicketEvent { url: Some(url), ..tracker.event_of(object_id)? })
        });
        Ok(tickets.collect())
    }
}

/// The title of an issue filed with the scope's tracker.
pub fn filed_title(scope: &str) -> String {
    format!("Filed with {scope}")
}
