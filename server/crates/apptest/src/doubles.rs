use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex, PoisonError};

use apitest::IdentityProvider;
use async_trait::async_trait;
use base::Result;
use connectors::providerhttp::Client;
use cruntime::{RuntimeCheckResult, RuntimeReviewResult};
use cstore::{EventConnection, EventProvider};
use ctx::Ctx;
use domain::{Code, fail};
use events::{
    BeforeTransition, Capabilities, Connector, Credential, PollOptions, PollResult, TicketAccess, TicketEvent,
    TicketReviewOutcome, TicketReviewWrite, TicketWrite, TicketWriteOutcome, Unchanged,
};
use jsjson::Object;
use ports::{CheckedReadiness, CollectedRounds, Lifecycle, Recovery, Runner, ToolReadiness, WorkResult};

/// The operations that a double was asked for, in order.
#[derive(Default)]
struct Asked(Mutex<Vec<String>>);

impl Asked {
    fn note(&self, operation: impl Into<String>) {
        self.0.lock().unwrap_or_else(PoisonError::into_inner).push(operation.into());
    }

    fn all(&self) -> Vec<String> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner).clone()
    }
}

/// The trackers Milo ships, by what they can do. A poll finds nothing; everything else is refused.
pub struct Trackers {
    shipped: Connector,
    asked: Asked,
}

impl Default for Trackers {
    fn default() -> Trackers {
        let http = Client::new(Arc::new(IdentityProvider::default()), Vec::new(), false);
        let shipped = trackers::connector(Arc::new(http)).expect("the shipped trackers");
        Trackers { shipped, asked: Asked::default() }
    }
}

impl Trackers {
    /// What was asked for, each as the operation and the tracker's name: `poll jira`.
    pub fn asked(&self) -> Vec<String> {
        self.asked.all()
    }

    fn refuse<T>(&self, operation: &str, connection: &EventConnection) -> Result<T> {
        self.asked.note(format!("{operation} {}", connection.provider));
        fail(Code::ProviderUnavailable)
    }
}

#[async_trait]
impl events::Port for Trackers {
    fn capabilities(&self, provider: EventProvider) -> Capabilities {
        self.shipped.capabilities(provider)
    }

    async fn poll(
        &self,
        _: &Ctx,
        connection: &EventConnection,
        _: &Credential,
        _: PollOptions,
    ) -> Result<PollResult> {
        self.asked.note(format!("poll {}", connection.provider));
        Ok(PollResult::default())
    }

    async fn fetch_issues(
        &self,
        _: &Ctx,
        connection: &EventConnection,
        _: &Credential,
        _: &[String],
        _: &HashMap<String, String>,
        _: Option<i64>,
    ) -> Result<Vec<TicketEvent>> {
        self.refuse("fetch_issues", connection)
    }

    async fn ticket_access(&self, _: &Ctx, connection: &EventConnection, _: &Credential) -> Result<TicketAccess> {
        self.refuse("ticket_access", connection)
    }

    async fn ticket_write(
        &self,
        _: &Ctx,
        connection: &EventConnection,
        _: &Credential,
        _: &TicketWrite,
        _: Option<&dyn BeforeTransition>,
    ) -> Result<TicketWriteOutcome> {
        self.refuse("ticket_write", connection)
    }

    async fn ticket_review(
        &self,
        _: &Ctx,
        connection: &EventConnection,
        _: &Credential,
        _: &TicketReviewWrite,
        _: &Unchanged<'_>,
    ) -> Result<TicketReviewOutcome> {
        self.refuse("ticket_review", connection)
    }
}

/// A runtime that runs nothing: it answers what was last recorded of its tools and refuses the rest.
#[derive(Default)]
pub struct Runtime {
    recorded: Option<CheckedReadiness>,
    asked: Asked,
}

impl Runtime {
    /// One whose tools were last recorded as this.
    pub fn checked(recorded: CheckedReadiness) -> Runtime {
        Runtime { recorded: Some(recorded), ..Runtime::default() }
    }

    /// What was asked for beside the recorded state of its tools.
    pub fn asked(&self) -> Vec<String> {
        self.asked.all()
    }

    fn refuse<T>(&self, operation: &str) -> Result<T> {
        self.asked.note(operation);
        fail(Code::ProviderUnavailable)
    }
}

#[async_trait]
impl Runner for Runtime {
    async fn readiness(&self, _: &Ctx) -> Result<ToolReadiness> {
        self.refuse("readiness")
    }

    async fn perform(&self, _: &Ctx, _: Object, _: &Lifecycle) -> Result<WorkResult> {
        self.refuse("perform")
    }

    async fn assess(&self, _: &Ctx, _: Object, _: &Lifecycle) -> Result<RuntimeReviewResult> {
        self.refuse("assess")
    }

    async fn check(&self, _: &Ctx, _: Object, _: &Lifecycle) -> Result<RuntimeCheckResult> {
        self.refuse("check")
    }

    async fn recover(&self, _: &Ctx, _: &HashSet<String>, _: CollectedRounds) -> Result<Recovery> {
        self.refuse("recover")
    }

    async fn recorded_readiness(&self, _: &Ctx) -> Result<Option<CheckedReadiness>> {
        Ok(self.recorded.clone())
    }
}
