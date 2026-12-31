//! The telemetry port and the trackers of the composed services.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering::SeqCst};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use apitest::IdentityProvider;
use async_trait::async_trait;
use base::Result;
use connectors::providerhttp::Client;
use cstore::{EventConnection, EventProvider};
use ctx::Ctx;
use domain::Code;
use events::{
    BeforeTransition, Capabilities, Connector, Credential, PollOptions, PollResult, TicketAccess, TicketEvent,
    TicketReviewOutcome, TicketReviewWrite, TicketWrite, TicketWriteOutcome, Unchanged,
};
use telemetry::{AgentSpan, Batch, Point, Span};

/// A telemetry port that exports, to itself.
#[derive(Default)]
pub struct Exported {
    batches: Mutex<Vec<Batch>>,
}

impl Exported {
    fn batches(&self) -> MutexGuard<'_, Vec<Batch>> {
        self.batches.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The numbers of this name, in order.
    pub fn points(&self, name: &str) -> Vec<Point> {
        let batches = self.batches();
        batches.iter().flat_map(|batch| &batch.points).filter(|point| point.name == name).cloned().collect()
    }

    pub fn spans(&self) -> Vec<Span> {
        self.batches().iter().flat_map(|batch| batch.spans.iter().cloned()).collect()
    }

    pub fn agent_spans(&self) -> Vec<AgentSpan> {
        self.batches().iter().flat_map(|batch| batch.agent_spans.iter().cloned()).collect()
    }
}

#[async_trait]
impl telemetry::Port for Exported {
    fn enabled(&self) -> bool {
        true
    }

    fn region(&self) -> Option<&str> {
        Some("ap-northeast-1")
    }

    fn emit(&self, batch: Batch) {
        self.batches().push(batch);
    }

    async fn flush(&self) {}

    async fn query(&self, _: &Ctx, _: &str) -> telemetry::Value {
        telemetry::Value::Unknown("nothing is asked".to_owned())
    }
}

/// The shipped trackers, whose tickets cannot be found any more. It keeps which tickets each read asked for.
pub struct Trackers {
    shipped: Connector,
    reads: Mutex<Vec<Vec<String>>>,
    is_unavailable: AtomicBool,
}

impl Trackers {
    pub fn new() -> Trackers {
        let http = Client::new(Arc::new(IdentityProvider::default()), Vec::new(), false);
        let shipped = trackers::connector(Arc::new(http)).expect("the shipped trackers");
        Trackers { shipped, reads: Mutex::default(), is_unavailable: AtomicBool::new(false) }
    }

    /// Fails every read from now on.
    pub fn fail(&self) {
        self.is_unavailable.store(true, SeqCst);
    }

    pub fn reads(&self) -> Vec<Vec<String>> {
        self.reads.lock().unwrap_or_else(PoisonError::into_inner).clone()
    }
}

#[async_trait]
impl events::Port for Trackers {
    fn capabilities(&self, provider: EventProvider) -> Capabilities {
        self.shipped.capabilities(provider)
    }

    async fn poll(&self, _: &Ctx, _: &EventConnection, _: &Credential, _: PollOptions) -> Result<PollResult> {
        unreachable!("no test polls a tracker")
    }

    async fn fetch_issues(
        &self,
        _: &Ctx,
        _: &EventConnection,
        _: &Credential,
        ids: &[String],
        _: &HashMap<String, String>,
        _: Option<i64>,
    ) -> Result<Vec<TicketEvent>> {
        self.reads.lock().unwrap_or_else(PoisonError::into_inner).push(ids.to_vec());
        if self.is_unavailable.load(SeqCst) { Err(Code::ProviderUnavailable.error()) } else { Ok(Vec::new()) }
    }

    async fn ticket_access(&self, _: &Ctx, _: &EventConnection, _: &Credential) -> Result<TicketAccess> {
        unreachable!("no test checks a tracker's write access")
    }

    async fn ticket_write(
        &self,
        _: &Ctx,
        _: &EventConnection,
        _: &Credential,
        _: &TicketWrite,
        _: Option<&dyn BeforeTransition>,
    ) -> Result<TicketWriteOutcome> {
        unreachable!("no test writes to a ticket")
    }

    async fn ticket_review(
        &self,
        _: &Ctx,
        _: &EventConnection,
        _: &Credential,
        _: &TicketReviewWrite,
        _: &Unchanged<'_>,
    ) -> Result<TicketReviewOutcome> {
        unreachable!("no test writes a review to a ticket")
    }
}
