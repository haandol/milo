//! A tracker whose reads of tickets answer what a test tells it, for calls the recording has no exact counterpart of.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use async_trait::async_trait;
use base::Result;
use cruntime::TicketEvent;
use cstore::{EventConnection, EventProvider, WorkRequest};
use ctx::Ctx;
use domain::Code;
use events::{
    BeforeTransition, Capabilities, Credential, PollOptions, PollResult, TicketAccess, TicketReviewOutcome,
    TicketReviewWrite, TicketWrite, TicketWriteOutcome, Unchanged,
};
use futures::future::BoxFuture;
use platform::{Dependencies, StateStore};
use records::listed;
use tokio::sync::Semaphore;
use tokio::time::timeout;
use work_domain::tickets::ticket_key;

use crate::recording::{Case, RECONCILIATION, World};
use crate::tracker::recorded_events;

/// The object id of the ticket the recorded reads read.
pub const TICKET: &str = "701";

/// The recorded read of a ticket that lost a required label: it holds the ticket's request.
pub fn lost_label() -> &'static Case {
    recorded_read("holds a request whose ticket lost a required label", 1)
}

/// The recorded read that no longer finds a ticket: it holds the ticket's request as missing.
pub fn deleted_ticket() -> &'static Case {
    recorded_read("holds the work of a deleted ticket", 0)
}

/// The first recorded reconciliation of one connection in the test, which asked its tracker once and got this many tickets.
fn recorded_read(test: &str, answered: usize) -> &'static Case {
    let test = format!("ticket-reconciliation.test.ts > ticket refresh holds and resumes work > {test}");
    RECONCILIATION.find(|case| {
        let is_wanted = case.call == "reread" && case.test.starts_with(&test) && case.hooks.is_empty();
        is_wanted
            && matches!(&*case.tracker, [read] if read.answer.as_array().is_some_and(|read| read.len() == answered))
    })
}

/// One read of a connection's tickets.
#[derive(Clone, Debug, PartialEq)]
pub struct Read {
    pub connection_id: String,
    pub object_ids: Vec<String>,
    pub timeout_ms: Option<i64>,
}

/// What a read of the connection waits for, and fails with, before it answers.
type Before = Arc<dyn Fn(String) -> BoxFuture<'static, Result<()>> + Send + Sync>;

/// Answers every read of tickets with the same tickets, if it is to be read at all, and is asked nothing else.
pub struct ScriptedTracker {
    capabilities: HashMap<EventProvider, Capabilities>,
    answer: Option<Vec<TicketEvent>>,
    before: Mutex<Option<Before>>,
    reads: Mutex<Vec<Read>>,
}

impl ScriptedTracker {
    /// The trackers that declare these capabilities. Without an `answer` a read fails the test.
    pub fn new(
        capabilities: HashMap<EventProvider, Capabilities>,
        answer: Option<Vec<TicketEvent>>,
    ) -> ScriptedTracker {
        ScriptedTracker { capabilities, answer, before: Mutex::default(), reads: Mutex::default() }
    }

    /// Has every later read wait for this before it answers.
    pub fn before<Waited>(&self, before: impl Fn(String) -> Waited + Send + Sync + 'static)
    where
        Waited: Future<Output = Result<()>> + Send + 'static,
    {
        let before: Before = Arc::new(move |connection_id| Box::pin(before(connection_id)));
        *self.before.lock().unwrap_or_else(PoisonError::into_inner) = Some(before);
    }

    /// Has every later read answer once the gate is opened.
    pub fn behind(&self, gate: &Gate) {
        let gate = gate.clone();
        self.before(move |_| {
            let gate = gate.clone();
            async move {
                gate.passed().await;
                Ok(())
            }
        });
    }

    pub fn reads(&self) -> Vec<Read> {
        self.reads.lock().unwrap_or_else(PoisonError::into_inner).clone()
    }
}

#[async_trait]
impl events::Port for ScriptedTracker {
    fn capabilities(&self, provider: EventProvider) -> Capabilities {
        self.capabilities.get(&provider).copied().unwrap_or_default()
    }

    async fn poll(&self, _: &Ctx, _: &EventConnection, _: &Credential, _: PollOptions) -> Result<PollResult> {
        panic!("a poll")
    }

    async fn fetch_issues(
        &self,
        _: &Ctx,
        connection: &EventConnection,
        _: &Credential,
        object_ids: &[String],
        _: &HashMap<String, String>,
        timeout_ms: Option<i64>,
    ) -> Result<Vec<TicketEvent>> {
        let connection_id = connection.id.clone();
        let read = Read { connection_id: connection_id.clone(), object_ids: object_ids.to_vec(), timeout_ms };
        self.reads.lock().unwrap_or_else(PoisonError::into_inner).push(read);
        let before = self.before.lock().unwrap_or_else(PoisonError::into_inner).clone();
        if let Some(before) = before {
            before(connection_id).await?;
        }
        Ok(self.answer.clone().expect("a tracker that is read"))
    }

    async fn ticket_access(&self, _: &Ctx, _: &EventConnection, _: &Credential) -> Result<TicketAccess> {
        panic!("a check of the write access")
    }

    async fn ticket_write(
        &self,
        _: &Ctx,
        _: &EventConnection,
        _: &Credential,
        _: &TicketWrite,
        _: Option<&dyn BeforeTransition>,
    ) -> Result<TicketWriteOutcome> {
        panic!("a write to a ticket")
    }

    async fn ticket_review(
        &self,
        _: &Ctx,
        _: &EventConnection,
        _: &Credential,
        _: &TicketReviewWrite,
        _: &Unchanged<'_>,
    ) -> Result<TicketReviewOutcome> {
        panic!("a write of review marks")
    }
}

/// Holds back who waits at it until it is opened.
#[derive(Clone)]
pub struct Gate(Arc<Semaphore>);

impl Gate {
    pub fn closed() -> Gate {
        Gate(Arc::new(Semaphore::new(0)))
    }

    pub fn open(&self) {
        self.0.close();
    }

    async fn passed(&self) {
        // The semaphore never has a permit: it ends the wait as it is closed.
        let _ = self.0.acquire().await;
    }
}

/// The store as the recorded read found it, with a tracker that answers what the recorded one did, at the time it did, and
/// is not polled. `wrapped` may put another store before the services.
pub async fn scripted(
    case: &Case,
    wrapped: impl FnOnce(Arc<dyn StateStore>) -> Arc<dyn StateStore>,
) -> Option<(World, Arc<ScriptedTracker>)> {
    let [read] = &*case.tracker else { panic!("the recorded call asked its tracker otherwise than once") };
    let not_polled = |(provider, declared)| (provider, Capabilities { poll: false, ..declared });
    let capabilities = case.capabilities().into_iter().map(not_polled).collect();
    let tracker = Arc::new(ScriptedTracker::new(capabilities, Some(recorded_events(&read.answer))));
    let events = tracker.clone();
    let configure =
        |all: Dependencies| Dependencies { events: Some(events), store: wrapped(all.store.clone()), ..all };
    let world = World::start(&RECONCILIATION, case, configure).await?;
    world.time.set(read.now);
    Some((world, tracker))
}

/// How many of the ticket's requests of the connection are held.
pub async fn held_requests(store: &dyn StateStore, connection_id: &str) -> usize {
    let requests = listed::<WorkRequest>(&Ctx::background(), store, None).await.expect("the requests");
    let logical_key = ticket_key(connection_id, TICKET);
    requests
        .iter()
        .filter(|request| request.value.logical_key == logical_key && request.value.hold.is_value())
        .count()
}

/// Waits for what ends when the code under test does what it should. A test that would wait on fails instead.
pub async fn soon<T>(wait: impl Future<Output = T>) -> T {
    timeout(Duration::from_secs(20), wait).await.expect("what the test waits for did not happen")
}

/// Fails as a tracker that gives no answer.
pub fn unavailable() -> Result<()> {
    Err(Code::ProviderUnavailable.into())
}
