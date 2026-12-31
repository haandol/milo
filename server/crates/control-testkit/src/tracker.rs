use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use async_trait::async_trait;
use base::{Result, err};
use bytes::Bytes;
use connectors::providerhttp;
use cruntime::EventKind;
use cstore::{EventConnection, EventProvider};
use ctx::Ctx;
use domain::{Code, fail};
use events::{
    BeforeTransition, Capabilities, Connector, Credential, PollOptions, PollResult, Port, TicketAccess,
    TicketEvent, TicketMetadata, TicketReviewOutcome, TicketReviewWrite, TicketWrite, TicketWriteOutcome,
    Unchanged,
};
use http::Request;

use crate::{Hook, TestClock};

/// A ticket of the state that the recorded projects select: labelled `milo`, of priority 2, created at 500 and with the key
/// `ABC-<number>`.
pub fn ticket(state: &str, number: usize) -> TicketMetadata {
    TicketMetadata {
        created_at: Some(500.0),
        identifier: Some(format!("ABC-{number}")),
        labels: vec!["milo".to_owned()],
        priority: Some(2),
        state: Some(state.to_owned()),
    }
}

/// What a poll asks.
#[derive(Clone)]
pub struct Poll {
    pub ctx: Ctx,
    pub connection: EventConnection,
    pub options: PollOptions,
}

/// What a read of tickets asks.
#[derive(Clone)]
pub struct TicketQuestion {
    pub ctx: Ctx,
    pub connection: EventConnection,
    pub object_ids: Vec<String>,
    pub timeout_ms: Option<i64>,
}

/// A read of tickets that was made.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TicketRead {
    pub at: i64,
    pub connection_id: String,
    pub object_ids: Vec<String>,
}

/// The trackers of a test, which declare what the shipped ones do. By itself it answers a poll with the pending events
/// and a read with the tickets it has, and refuses writes with `provider_unavailable`.
pub struct FakeTracker {
    clock: Arc<TestClock>,
    shipped: Connector,
    state: Mutex<State>,
    pub polled: Hook<Poll, PollResult>,
    pub fetched: Hook<TicketQuestion, Vec<TicketEvent>>,
    pub access: Hook<EventConnection, TicketAccess>,
    pub written: Hook<TicketWrite, TicketWriteOutcome>,
    pub reviewed: Hook<TicketReviewWrite, TicketReviewOutcome>,
}

#[derive(Default)]
struct State {
    pending: Vec<TicketEvent>,
    tickets: HashMap<String, TicketMetadata>,
    reads: Vec<TicketRead>,
    polls: Vec<i64>,
}

impl FakeTracker {
    pub fn new(clock: Arc<TestClock>) -> FakeTracker {
        let silent =
            |_: Request<Bytes>| std::future::ready(Err(httpc::Error::unsent(err!("no provider in a test"))));
        let http = Arc::new(providerhttp::Client::new(Arc::new(silent), Vec::new(), false));
        FakeTracker {
            clock,
            shipped: trackers::connector(http).expect("the shipped trackers"),
            state: Mutex::default(),
            polled: Hook::default(),
            fetched: Hook::default(),
            access: Hook::default(),
            written: Hook::default(),
            reviewed: Hook::default(),
        }
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Sets what each poll finds, the last event's revision being the cursor.
    pub fn set_pending(&self, events: Vec<TicketEvent>) {
        self.state().pending = events;
    }

    pub fn set_ticket(&self, object_id: &str, ticket: TicketMetadata) {
        self.state().tickets.insert(object_id.to_owned(), ticket);
    }

    pub fn remove_ticket(&self, object_id: &str) {
        self.state().tickets.remove(object_id);
    }

    /// The reads of tickets so far, in the order they were asked for.
    pub fn reads(&self) -> Vec<TicketRead> {
        self.state().reads.clone()
    }

    /// When each poll so far was asked for.
    pub fn polls(&self) -> Vec<i64> {
        self.state().polls.clone()
    }

    /// The event a read answers of a ticket it has.
    pub fn event_of(&self, object_id: &str) -> Option<TicketEvent> {
        let ticket = self.state().tickets.get(object_id)?.clone();
        Some(TicketEvent {
            object_id: object_id.to_owned(),
            revision: "r".to_owned(),
            occurred_at: 1.0,
            title: "Fix guide".to_owned(),
            body: "Fix the spelling.".to_owned(),
            url: Some(format!("https://github.com/team/repository/issues/{object_id}")),
            ticket: Some(ticket),
            ..TicketEvent::new(EventKind::Updated)
        })
    }
}

#[async_trait]
impl Port for FakeTracker {
    fn capabilities(&self, provider: EventProvider) -> Capabilities {
        self.shipped.capabilities(provider)
    }

    async fn poll(
        &self,
        ctx: &Ctx,
        connection: &EventConnection,
        _: &Credential,
        options: PollOptions,
    ) -> Result<PollResult> {
        self.state().polls.push(self.clock.now());
        let question = || Poll { ctx: ctx.clone(), connection: connection.clone(), options };
        if let Some(answer) = self.polled.asked(question) {
            return answer.await;
        }
        let events = self.state().pending.clone();
        let cursor = events.last().map(|event| event.revision.clone());
        Ok(PollResult { events, cursor, ..PollResult::default() })
    }

    async fn fetch_issues(
        &self,
        ctx: &Ctx,
        connection: &EventConnection,
        _: &Credential,
        object_ids: &[String],
        _: &HashMap<String, String>,
        timeout_ms: Option<i64>,
    ) -> Result<Vec<TicketEvent>> {
        let (at, connection_id) = (self.clock.now(), connection.id.clone());
        self.state().reads.push(TicketRead { at, connection_id, object_ids: object_ids.to_vec() });
        let question = || TicketQuestion {
            ctx: ctx.clone(),
            connection: connection.clone(),
            object_ids: object_ids.to_vec(),
            timeout_ms,
        };
        match self.fetched.asked(question) {
            Some(answer) => answer.await,
            None => Ok(object_ids.iter().filter_map(|object_id| self.event_of(object_id)).collect()),
        }
    }

    async fn ticket_access(&self, _: &Ctx, connection: &EventConnection, _: &Credential) -> Result<TicketAccess> {
        match self.access.asked(|| connection.clone()) {
            Some(answer) => answer.await,
            None => fail(Code::ProviderUnavailable),
        }
    }

    async fn ticket_write(
        &self,
        _: &Ctx,
        _: &EventConnection,
        _: &Credential,
        input: &TicketWrite,
        _: Option<&dyn BeforeTransition>,
    ) -> Result<TicketWriteOutcome> {
        match self.written.asked(|| input.clone()) {
            Some(answer) => answer.await,
            None => fail(Code::ProviderUnavailable),
        }
    }

    async fn ticket_review(
        &self,
        _: &Ctx,
        _: &EventConnection,
        _: &Credential,
        input: &TicketReviewWrite,
        _: &Unchanged<'_>,
    ) -> Result<TicketReviewOutcome> {
        match self.reviewed.asked(|| input.clone()) {
            Some(answer) => answer.await,
            None => fail(Code::ProviderUnavailable),
        }
    }
}
