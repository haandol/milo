use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use async_trait::async_trait;
use base::{Error, Result};
use bytes::Bytes;
use connectors::providerhttp;
use cstore::{EventConnection, EventConnectionWriteAccessState, EventProvider};
use ctx::Ctx;
use events::{
    Adapter, BeforeTransition, Capabilities, Connector, Credential, IssueFetcher, PolledPage, Poller, TicketAccess,
    TicketEvent, TicketReviewOutcome, TicketReviewWrite, TicketReviewer, TicketWrite, TicketWriteOutcome,
    TicketWriter, Unchanged,
};
use http::Request;

pub const ORIGIN: &str = "https://api.github.com";

pub fn connection(provider: EventProvider) -> EventConnection {
    EventConnection {
        id: "event".into(),
        project_id: "project".into(),
        revision: 1.0,
        owner_id: "admin".into(),
        origin: ORIGIN.into(),
        scope: "team/repository".into(),
        credential_id: "credential".into(),
        enabled: true,
        ..EventConnection::new(provider)
    }
}

pub fn credential() -> Credential {
    Credential { token: "event-token".into(), username: None }
}

/// A provider client that counts the requests it is given and answers none.
pub fn unreachable() -> (Arc<providerhttp::Client>, Arc<AtomicUsize>) {
    let sent = Arc::new(AtomicUsize::new(0));
    let counted = sent.clone();
    let http = move |_: Request<Bytes>| {
        counted.fetch_add(1, Ordering::SeqCst);
        std::future::ready(Err(httpc::Error::unsent(base::err!("no provider in this test"))))
    };
    (Arc::new(providerhttp::Client::new(Arc::new(http), vec![ORIGIN.into()], false)), sent)
}

pub fn connector(adapters: Vec<Box<dyn Adapter>>) -> Result<Connector> {
    Connector::new(unreachable().0, adapters)
}

/// The capabilities named by the places of the `Y`s: creatable, intake, poll, tickets, reread, write-back, progress
/// labels, review section, review label.
pub fn capabilities(flags: &str) -> Capabilities {
    let flags: Vec<bool> = flags.bytes().map(|flag| flag == b'Y').collect();
    let [
        creatable,
        intake,
        poll,
        tickets,
        reread,
        write_back,
        label_progress,
        ticket_review_section,
        ticket_review_label,
    ] = flags[..]
    else {
        panic!("nine flags")
    };
    Capabilities {
        creatable,
        intake,
        poll,
        tickets,
        reread,
        write_back,
        label_progress,
        ticket_review_section,
        ticket_review_label,
    }
}

/// A tracker that offers the operations `polls` to `reviews` say, whatever it declares.
pub struct Tracker {
    pub provider: EventProvider,
    pub declared: Capabilities,
    pub polls: bool,
    pub fetches: bool,
    pub writes: bool,
    pub reviews: bool,
    /// What its check of the ticket access fails with.
    pub access_failure: Option<Error>,
}

impl Tracker {
    pub fn new(provider: EventProvider, declared: Capabilities) -> Tracker {
        Tracker {
            provider,
            declared,
            polls: false,
            fetches: false,
            writes: false,
            reviews: false,
            access_failure: None,
        }
    }

    /// A tracker that offers every operation and declares these capabilities.
    pub fn full(provider: EventProvider, declared: &str) -> Tracker {
        let declared = capabilities(declared);
        Tracker { polls: true, fetches: true, writes: true, reviews: true, ..Tracker::new(provider, declared) }
    }
}

impl Adapter for Tracker {
    fn provider(&self) -> EventProvider {
        self.provider
    }

    fn capabilities(&self) -> Capabilities {
        self.declared
    }

    fn poller(&self) -> Option<&dyn Poller> {
        self.polls.then_some(self as _)
    }

    fn issue_fetcher(&self) -> Option<&dyn IssueFetcher> {
        self.fetches.then_some(self as _)
    }

    fn ticket_writer(&self) -> Option<&dyn TicketWriter> {
        self.writes.then_some(self as _)
    }

    fn ticket_reviewer(&self) -> Option<&dyn TicketReviewer> {
        self.reviews.then_some(self as _)
    }
}

#[async_trait]
impl Poller for Tracker {
    async fn poll(&self, _: &Ctx, _: &EventConnection, _: &Credential, _: Option<&str>) -> Result<PolledPage> {
        Ok(PolledPage::default())
    }
}

#[async_trait]
impl IssueFetcher for Tracker {
    /// Answers an event of each id it is asked for.
    async fn fetch_issues(
        &self,
        _: &Ctx,
        _: &EventConnection,
        _: &Credential,
        ids: &[String],
        _: &HashMap<String, String>,
    ) -> Result<Vec<TicketEvent>> {
        Ok(ids.iter().map(|id| event(id, 0.0)).collect())
    }
}

#[async_trait]
impl TicketWriter for Tracker {
    async fn ticket_access(&self, _: &Ctx, _: &EventConnection, _: &Credential) -> Result<TicketAccess> {
        match &self.access_failure {
            Some(failure) => Err(failure.clone()),
            None => Ok(TicketAccess { state: EventConnectionWriteAccessState::Confirmed, reason: None }),
        }
    }

    async fn ticket_write(
        &self,
        _: &Ctx,
        _: &EventConnection,
        _: &Credential,
        _: &TicketWrite,
        _: Option<&dyn BeforeTransition>,
    ) -> Result<TicketWriteOutcome> {
        Ok(TicketWriteOutcome::default())
    }
}

#[async_trait]
impl TicketReviewer for Tracker {
    async fn ticket_review(
        &self,
        _: &Ctx,
        _: &EventConnection,
        _: &Credential,
        _: &TicketReviewWrite,
        unchanged: &Unchanged<'_>,
    ) -> Result<TicketReviewOutcome> {
        let is_unchanged = unchanged("Issue", "");
        Ok(if is_unchanged { TicketReviewOutcome::Written } else { TicketReviewOutcome::Skipped })
    }
}

pub fn event(id: &str, occurred_at: f64) -> TicketEvent {
    TicketEvent {
        object_id: id.into(),
        revision: js::iso_string(occurred_at),
        occurred_at,
        title: "Issue".into(),
        ..TicketEvent::new(cruntime::EventKind::Updated)
    }
}
