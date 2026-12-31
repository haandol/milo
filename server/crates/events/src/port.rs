use std::collections::HashMap;
use std::fmt;

use async_trait::async_trait;
use base::Result;
use cstore::{
    EventConnection, EventConnectionWriteAccessState, EventPollSweep, EventProvider, Nullable,
    ProfileFactoryTrackerStates, TicketStatusRecordStage,
};
use ctx::Ctx;
use jsjson::JsString;

/// An event connection's sealed secret.
pub use connectors::source::Credential;
/// One event of a tracker, with the ticket's metadata when the tracker has tickets; an alarm has none. The kind
/// `removed` reports the ticket deleted. A ticket's labels are normalized: trimmed, lowercase, without blanks or
/// repeats.
pub use cruntime::{TicketEvent, TicketMetadata};
/// What Milo does with the event connections of one tracker, as its adapter declares it.
pub use workscope::ticket::TrackerCapabilities as Capabilities;

/// A time that is no readable one, in a cursor, a sweep or a tracker's answer. It is no public failure, so it reaches
/// people only as an internal error.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct UnreadableTime;

impl fmt::Display for UnreadableTime {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("an unreadable time")
    }
}

impl std::error::Error for UnreadableTime {}

/// The ISO form of a time in milliseconds since the epoch, for one that JavaScript's dates can hold.
pub fn iso_time(millis: f64) -> Result<String, UnreadableTime> {
    // No comparison holds for NaN.
    if millis.abs() <= 8.64e15 { Ok(js::iso_string(millis)) } else { Err(UnreadableTime) }
}

/// What bounds a poll.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PollOptions {
    /// When the poll began, in milliseconds since the epoch: it says which changes the tracker surely lists by now, and
    /// whether a window of changes has ended.
    pub now: i64,
    /// Every request of the call ends within this many milliseconds; within its own limit when there is none.
    pub timeout_ms: Option<i64>,
}

/// What a poll read, and what the connection records once these events are taken in.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct PollResult {
    pub events: Vec<TicketEvent>,
    pub cursor: Option<String>,
    /// Whether the tracker has changes after these.
    pub more: bool,
    /// The sweep that goes on, or null for one that is over; absent when the poll was no part of one.
    pub sweep: Nullable<EventPollSweep>,
}

/// Whether the credential may comment on and transition tickets.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TicketAccess {
    pub state: EventConnectionWriteAccessState,
    /// A fixed explanation, never the provider's text; none once the access is confirmed.
    pub reason: Option<String>,
}

/// Milo's status comment on a ticket and, with a stage, the ticket's transition.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct TicketWrite {
    pub object_id: String,
    pub url: Option<String>,
    /// The comment Milo recorded; None finds it again by its marker.
    pub comment_id: Option<String>,
    /// The comment's text, which holds the marker.
    pub body: JsString,
    pub marker: String,
    pub stage: Option<TicketStatusRecordStage>,
    /// The provider's state names from the factory definition. A stage it names none for falls back to the provider's
    /// categories.
    pub states: ProfileFactoryTrackerStates,
}

/// What a ticket write did.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TicketWriteOutcome {
    pub comment_id: String,
    pub transitioned: bool,
    /// The provider state the ticket moved to: null for one without a name, absent when the ticket's own state stayed.
    pub state: Nullable<String>,
}

/// Milo's review marks on a ticket.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TicketReviewWrite {
    pub object_id: String,
    pub url: Option<String>,
    /// Milo's ticket review section; None leaves the body as it is.
    pub section: Option<JsString>,
    /// None leaves the ticket review label as it is.
    pub label: Option<LabelChange>,
}

/// What a review write does with the ticket review label.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LabelChange {
    Add,
    Remove,
}

/// Whether a review write left its marks.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TicketReviewOutcome {
    Written,
    /// The ticket no longer holds the reviewed content, so nothing was written.
    Skipped,
}

/// Whether a ticket with this title and body, read right before the write, still holds the reviewed content. A refusal
/// writes nothing.
pub type Unchanged<'a> = dyn Fn(&str, &str) -> bool + Send + Sync + 'a;

/// Learns of a ticket's transition right before it is sent. A closure is one:
/// `&|ctx: Ctx, state: String| async move { self.record(&ctx, state).await }`.
#[async_trait]
pub trait BeforeTransition: Send + Sync {
    /// The transition moves the ticket to the provider's state `state`; a failure keeps it from being sent.
    async fn sending(&self, ctx: &Ctx, state: &str) -> Result<()>;
}

#[async_trait]
impl<F, Fut> BeforeTransition for F
where
    F: Fn(Ctx, String) -> Fut + Send + Sync,
    Fut: Future<Output = Result<()>> + Send,
{
    async fn sending(&self, ctx: &Ctx, state: &str) -> Result<()> {
        self(ctx.clone(), state.to_owned()).await
    }
}

/// The tracker connectors as the server uses them. What a connection's tracker does not offer is refused (`not_ready`),
/// and an origin that is not allowed is `invalid_input`.
#[async_trait]
pub trait Port: Send + Sync {
    /// What Milo does with connections of the tracker; nothing for a tracker that is not served.
    fn capabilities(&self, provider: EventProvider) -> Capabilities;

    /// Reads one page of the changes after the connection's cursor, oldest first.
    async fn poll(
        &self,
        ctx: &Ctx,
        connection: &EventConnection,
        credential: &Credential,
        options: PollOptions,
    ) -> Result<PollResult>;

    /// Reads tickets again by their ids. `identifiers` are the readable keys Milo recorded for ids, for a tracker that
    /// has no read by id. A ticket the connection's scope no longer shows is left out; one that cannot be read fails the
    /// whole read, and so does a request still under way after `timeout_ms`. Empty and overlong ids are dropped, and
    /// repeated ones read once.
    async fn fetch_issues(
        &self,
        ctx: &Ctx,
        connection: &EventConnection,
        credential: &Credential,
        object_ids: &[String],
        identifiers: &HashMap<String, String>,
        timeout_ms: Option<i64>,
    ) -> Result<Vec<TicketEvent>>;

    /// Whether the credential may comment on and transition tickets of the connection's scope: denied for a tracker
    /// without write-back and for one that refuses the credential, unknown after any other failure.
    async fn ticket_access(
        &self,
        ctx: &Ctx,
        connection: &EventConnection,
        credential: &Credential,
    ) -> Result<TicketAccess>;

    /// Creates or updates the one Milo status comment and, with a stage, transitions the ticket. A body without its
    /// marker is `invalid_input`.
    async fn ticket_write(
        &self,
        ctx: &Ctx,
        connection: &EventConnection,
        credential: &Credential,
        input: &TicketWrite,
        before: Option<&dyn BeforeTransition>,
    ) -> Result<TicketWriteOutcome>;

    /// Writes Milo's review marks on a ticket that is still `unchanged`. A section that is not Milo's ticket review
    /// section is `invalid_input` before anything is read.
    async fn ticket_review(
        &self,
        ctx: &Ctx,
        connection: &EventConnection,
        credential: &Credential,
        input: &TicketReviewWrite,
        unchanged: &Unchanged<'_>,
    ) -> Result<TicketReviewOutcome>;
}
