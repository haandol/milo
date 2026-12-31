//! The tracker of the recorded requests.

use std::collections::HashMap;

use async_trait::async_trait;
use base::Result;
use cstore::{EventConnection, EventProvider};
use ctx::Ctx;
use events::{
    BeforeTransition, Capabilities, Credential, PollOptions, PollResult, Port, TicketAccess, TicketEvent,
    TicketReviewOutcome, TicketReviewWrite, TicketWrite, TicketWriteOutcome, Unchanged,
};

/// What GitHub's issues can do. An acceptance asks a tracker nothing else and never reaches it.
pub struct Github;

#[async_trait]
impl Port for Github {
    fn capabilities(&self, provider: EventProvider) -> Capabilities {
        assert_eq!(provider, EventProvider::Github);
        Capabilities {
            creatable: true,
            intake: true,
            poll: true,
            tickets: true,
            reread: true,
            write_back: true,
            label_progress: true,
            ticket_review_section: true,
            ticket_review_label: true,
        }
    }

    async fn poll(&self, _: &Ctx, _: &EventConnection, _: &Credential, _: PollOptions) -> Result<PollResult> {
        panic!("a poll")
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
        panic!("a read of the tickets")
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
        panic!("a review written to a ticket")
    }
}
