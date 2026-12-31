//! The trackers of a fixture that serves tests.

use std::collections::HashMap;
use std::sync::Arc;

use async_trait::async_trait;
use base::Result;
use cstore::{EventConnection, EventProvider};
use ctx::Ctx;
use domain::{Code, fail};
use events::{
    BeforeTransition, Capabilities, Connector, Credential, PollOptions, PollResult, Port, TicketAccess,
    TicketEvent, TicketReviewOutcome, TicketReviewWrite, TicketWrite, TicketWriteOutcome, Unchanged,
};

/// The trackers Milo ships, by what they can do, without what they do at their provider: a poll finds nothing, every
/// status write succeeds, and nothing answers a read of tickets, the check of the write access or a ticket's review
/// marks.
pub struct QuietTrackers(pub Arc<Connector>);

#[async_trait]
impl Port for QuietTrackers {
    fn capabilities(&self, provider: EventProvider) -> Capabilities {
        self.0.capabilities(provider)
    }

    async fn poll(&self, _: &Ctx, _: &EventConnection, _: &Credential, _: PollOptions) -> Result<PollResult> {
        Ok(PollResult::default())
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
        fail(Code::ProviderUnavailable)
    }

    async fn ticket_access(&self, _: &Ctx, _: &EventConnection, _: &Credential) -> Result<TicketAccess> {
        fail(Code::ProviderUnavailable)
    }

    async fn ticket_write(
        &self,
        _: &Ctx,
        _: &EventConnection,
        _: &Credential,
        input: &TicketWrite,
        _: Option<&dyn BeforeTransition>,
    ) -> Result<TicketWriteOutcome> {
        let comment_id = format!("comment-{}", input.object_id);
        Ok(TicketWriteOutcome { comment_id, ..TicketWriteOutcome::default() })
    }

    async fn ticket_review(
        &self,
        _: &Ctx,
        _: &EventConnection,
        _: &Credential,
        _: &TicketReviewWrite,
        _: &Unchanged<'_>,
    ) -> Result<TicketReviewOutcome> {
        fail(Code::ProviderUnavailable)
    }
}
