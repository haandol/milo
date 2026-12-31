//! The telemetry port and the trackers as a recorded call found them.

use std::collections::{BTreeSet, HashMap};
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering::SeqCst};

use async_trait::async_trait;
use base::Result;
use cstore::{EventConnection, EventProvider};
use ctx::Ctx;
use events::{
    BeforeTransition, Capabilities, Credential, PollOptions, PollResult, TicketAccess, TicketEvent,
    TicketReviewOutcome, TicketReviewWrite, TicketWrite, TicketWriteOutcome, Unchanged,
};
use telemetry::testing::long_range;
use telemetry::{Batch, Value};

use crate::recording::Case;

/// Answers each query as it was recorded, fails the emits and queries that failed, and keeps what it is given. A query with
/// a range over a day is rejected, as CloudWatch does.
pub struct RecordedTelemetry {
    case: &'static Case,
    emitted: Mutex<Vec<Batch>>,
    asked: Mutex<Vec<String>>,
    flushes: AtomicUsize,
}

impl RecordedTelemetry {
    pub fn new(case: &'static Case) -> RecordedTelemetry {
        RecordedTelemetry { case, emitted: Mutex::default(), asked: Mutex::default(), flushes: AtomicUsize::new(0) }
    }

    pub fn emitted(&self) -> Vec<Batch> {
        self.emitted.lock().unwrap().clone()
    }

    pub fn asked(&self) -> Vec<String> {
        self.asked.lock().unwrap().clone()
    }

    pub fn flushes(&self) -> usize {
        self.flushes.load(SeqCst)
    }
}

#[async_trait]
impl telemetry::Port for RecordedTelemetry {
    fn enabled(&self) -> bool {
        self.case.telemetry.enabled
    }

    fn region(&self) -> Option<&str> {
        self.case.telemetry.region.as_deref()
    }

    fn emit(&self, batch: Batch) {
        let index = {
            let mut emitted = self.emitted.lock().unwrap();
            emitted.push(batch);
            emitted.len() - 1
        };
        if self.case.emits.get(index).is_some_and(|emit| emit.failed) {
            panic!("the recorded port failed this batch");
        }
    }

    async fn flush(&self) {
        self.flushes.fetch_add(1, SeqCst);
    }

    async fn query(&self, _: &Ctx, promql: &str) -> Value {
        self.asked.lock().unwrap().push(promql.to_owned());
        if long_range(promql).is_some() {
            return Value::Unknown("CloudWatch 지표 조회가 거절되었습니다 (400).".to_owned());
        }
        let Some((_, query)) = self.case.queries_today().find(|(recorded, _)| recorded == promql) else {
            return Value::Unknown("an unrecorded query".to_owned());
        };
        let answer = query.answer.as_ref().expect("a query the recorded port did not fail");
        answer.value.map_or_else(|| Value::Unknown(answer.reason.clone().unwrap_or_default()), Value::Known)
    }
}

/// The trackers' capabilities, and which were asked for. The dashboard makes no other tracker call.
pub struct Trackers {
    case: &'static Case,
    asked: Mutex<BTreeSet<EventProvider>>,
}

impl Trackers {
    pub fn new(case: &'static Case) -> Trackers {
        Trackers { case, asked: Mutex::default() }
    }

    pub fn asked(&self) -> Vec<String> {
        self.asked.lock().unwrap().iter().map(|provider| provider.as_str().to_owned()).collect()
    }
}

#[async_trait]
impl events::Port for Trackers {
    fn capabilities(&self, provider: EventProvider) -> Capabilities {
        self.asked.lock().unwrap().insert(provider);
        let declared = self.case.capabilities.get(provider.as_str());
        let can = |what: &str| declared.and_then(|declared| declared.bool(what)).unwrap_or_default();
        Capabilities {
            creatable: can("creatable"),
            intake: can("intake"),
            poll: can("poll"),
            tickets: can("tickets"),
            reread: can("reread"),
            write_back: can("writeBack"),
            label_progress: can("labelProgress"),
            ticket_review_section: can("ticketReviewSection"),
            ticket_review_label: can("ticketReviewLabel"),
        }
    }

    async fn poll(&self, _: &Ctx, _: &EventConnection, _: &Credential, _: PollOptions) -> Result<PollResult> {
        unreachable!("the dashboard makes no tracker call")
    }

    async fn fetch_issues(
        &self,
        _: &Ctx,
        _: &EventConnection,
        _: &Credential,
        _: &[String],
        _: &HashMap<String, String>,
        _: Option<i64>,
    ) -> Result<Vec<TicketEvent>> {
        unreachable!("the dashboard makes no tracker call")
    }

    async fn ticket_access(&self, _: &Ctx, _: &EventConnection, _: &Credential) -> Result<TicketAccess> {
        unreachable!("the dashboard makes no tracker call")
    }

    async fn ticket_write(
        &self,
        _: &Ctx,
        _: &EventConnection,
        _: &Credential,
        _: &TicketWrite,
        _: Option<&dyn BeforeTransition>,
    ) -> Result<TicketWriteOutcome> {
        unreachable!("the dashboard makes no tracker call")
    }

    async fn ticket_review(
        &self,
        _: &Ctx,
        _: &EventConnection,
        _: &Credential,
        _: &TicketReviewWrite,
        _: &Unchanged<'_>,
    ) -> Result<TicketReviewOutcome> {
        unreachable!("the dashboard makes no tracker call")
    }
}
