use std::collections::HashMap;

use async_trait::async_trait;
use base::Result;
use cstore::{EventConnection, EventProvider};
use ctx::Ctx;

use crate::port::{
    BeforeTransition, Capabilities, Credential, TicketAccess, TicketEvent, TicketReviewOutcome, TicketReviewWrite,
    TicketWrite, TicketWriteOutcome, Unchanged,
};

/// One tracker behind the port. The connector validates the origin, keeps the poll's cursor, bounds the time a call may
/// take, drops repeated ids and maps the failures of an access check before or after it asks an adapter.
///
/// An adapter answers itself for each group of operations it offers, which are exactly the ones its capabilities
/// declare.
pub trait Adapter: Send + Sync {
    /// The provider of the event connections the adapter serves.
    fn provider(&self) -> EventProvider;

    fn capabilities(&self) -> Capabilities;

    fn poller(&self) -> Option<&dyn Poller> {
        None
    }

    fn sweeper(&self) -> Option<&dyn Sweeper> {
        None
    }

    fn issue_fetcher(&self) -> Option<&dyn IssueFetcher> {
        None
    }

    fn ticket_writer(&self) -> Option<&dyn TicketWriter> {
        None
    }

    fn ticket_reviewer(&self) -> Option<&dyn TicketReviewer> {
        None
    }
}

/// The first page of a poll, oldest change first; a tracker without pages answers the whole poll as one.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct PolledPage {
    pub events: Vec<TicketEvent>,
    /// Whether more changes follow the page.
    pub more: bool,
    /// The change time of the page's last item when the tracker listed items that are no events, such as a pull request
    /// in GitHub's list of issues; None means the last event's.
    pub through: Option<f64>,
}

/// Reads what changed.
#[async_trait]
pub trait Poller: Send + Sync {
    /// The first page of the events changed since `since`, which is an ISO time a second before the cursor; None reads
    /// every event.
    async fn poll(
        &self,
        ctx: &Ctx,
        connection: &EventConnection,
        credential: &Credential,
        since: Option<&str>,
    ) -> Result<PolledPage>;
}

/// A window of change times, in milliseconds since the epoch: from `from` on and before `to`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Window {
    pub from: f64,
    pub to: f64,
}

/// One page of a sweep.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct SweepPage {
    pub events: Vec<TicketEvent>,
    /// The key of the page's last change while more of the window follows; None once the window is read.
    pub next: Option<String>,
}

/// Reads every change of a window that has ended, in the order of a key of the tracker's own.
#[async_trait]
pub trait Sweeper: Send + Sync {
    /// The step, in milliseconds and above 0, of the tracker's filter by change time: it cannot tell changes apart
    /// that are closer to each other.
    fn step_ms(&self) -> f64;

    /// The page of the window's changes after the one with the key `after`, or its first page.
    async fn sweep(
        &self,
        ctx: &Ctx,
        connection: &EventConnection,
        credential: &Credential,
        window: Window,
        after: Option<&str>,
    ) -> Result<SweepPage>;
}

/// Reads tickets again.
#[async_trait]
pub trait IssueFetcher: Send + Sync {
    /// The current state of the tickets with these ids, which are distinct and not empty. `identifiers` are readable
    /// keys Milo recorded for ids.
    async fn fetch_issues(
        &self,
        ctx: &Ctx,
        connection: &EventConnection,
        credential: &Credential,
        ids: &[String],
        identifiers: &HashMap<String, String>,
    ) -> Result<Vec<TicketEvent>>;
}

/// Writes Milo's status comment and transition.
#[async_trait]
pub trait TicketWriter: Send + Sync {
    /// Whether the credential may comment on and transition tickets.
    async fn ticket_access(
        &self,
        ctx: &Ctx,
        connection: &EventConnection,
        credential: &Credential,
    ) -> Result<TicketAccess>;

    /// See [`Port::ticket_write`](crate::Port::ticket_write).
    async fn ticket_write(
        &self,
        ctx: &Ctx,
        connection: &EventConnection,
        credential: &Credential,
        input: &TicketWrite,
        before: Option<&dyn BeforeTransition>,
    ) -> Result<TicketWriteOutcome>;
}

/// Writes Milo's review marks.
#[async_trait]
pub trait TicketReviewer: Send + Sync {
    /// See [`Port::ticket_review`](crate::Port::ticket_review).
    async fn ticket_review(
        &self,
        ctx: &Ctx,
        connection: &EventConnection,
        credential: &Credential,
        input: &TicketReviewWrite,
        unchanged: &Unchanged<'_>,
    ) -> Result<TicketReviewOutcome>;
}

/// The capability an adapter's declaration cannot hold: an operation is declared exactly when the adapter offers it, and
/// a policy only where the operations it needs are.
pub(crate) fn misdeclared(adapter: &dyn Adapter) -> Option<&'static str> {
    let declared = adapter.capabilities();
    let reviews = adapter.ticket_reviewer().is_some();
    let problems = [
        ("poll", declared.poll != adapter.poller().is_some()),
        ("reread", declared.reread != adapter.issue_fetcher().is_some()),
        ("writeBack", declared.write_back != adapter.ticket_writer().is_some()),
        ("intake", declared.intake && !declared.poll),
        ("creatable", declared.creatable && !declared.intake),
        ("tickets", (declared.reread || declared.write_back) && !declared.tickets),
        ("labelProgress", declared.label_progress && !declared.write_back),
        ("ticketReviewSection", declared.ticket_review_section != reviews),
        ("ticketReviewSection", declared.ticket_review_section && !declared.write_back),
        ("ticketReviewLabel", declared.ticket_review_label && !declared.ticket_review_section),
    ];
    problems.into_iter().find_map(|(capability, is_wrong)| is_wrong.then_some(capability))
}
