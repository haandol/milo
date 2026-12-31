use std::collections::HashMap;
use std::sync::Arc;

use async_trait::async_trait;
use base::{Error, Result};
use cstore::{EventConnection, EventProvider};
use ctx::Ctx;
use events::{
    BeforeTransition, Capabilities, Credential, PollOptions, PollResult, Port, TicketAccess, TicketEvent,
    TicketReviewOutcome, TicketReviewWrite, TicketWrite, TicketWriteOutcome, Unchanged,
};
use jsjson::Object;

/// The trackers of a recorded call, which was only told what they can do. No recorded call asks a tracker anything else.
pub struct Trackers {
    /// What each tracker that was asked for can do, by its name.
    pub capabilities: Object,
    /// Receives each question the recording does not have.
    pub note: Arc<dyn Fn(String) + Send + Sync>,
}

impl Trackers {
    fn unrecorded<T>(&self, operation: &str) -> Result<T> {
        (self.note)(format!("an unrecorded {operation} call"));
        Err(Error::msg("an unexpected tracker call"))
    }
}

#[async_trait]
impl Port for Trackers {
    fn capabilities(&self, provider: EventProvider) -> Capabilities {
        let Some(recorded) = self.capabilities.object(provider.as_str()) else {
            (self.note)(format!("the capabilities of {provider} were not asked for"));
            return Capabilities::default();
        };
        Capabilities {
            creatable: recorded.truthy("creatable"),
            intake: recorded.truthy("intake"),
            poll: recorded.truthy("poll"),
            tickets: recorded.truthy("tickets"),
            reread: recorded.truthy("reread"),
            write_back: recorded.truthy("writeBack"),
            label_progress: recorded.truthy("labelProgress"),
            ticket_review_section: recorded.truthy("ticketReviewSection"),
            ticket_review_label: recorded.truthy("ticketReviewLabel"),
        }
    }

    async fn poll(&self, _: &Ctx, _: &EventConnection, _: &Credential, _: PollOptions) -> Result<PollResult> {
        self.unrecorded("poll")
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
        self.unrecorded("fetchIssues")
    }

    async fn ticket_access(&self, _: &Ctx, _: &EventConnection, _: &Credential) -> Result<TicketAccess> {
        self.unrecorded("ticketAccess")
    }

    async fn ticket_write(
        &self,
        _: &Ctx,
        _: &EventConnection,
        _: &Credential,
        _: &TicketWrite,
        _: Option<&dyn BeforeTransition>,
    ) -> Result<TicketWriteOutcome> {
        self.unrecorded("ticketWrite")
    }

    async fn ticket_review(
        &self,
        _: &Ctx,
        _: &EventConnection,
        _: &Credential,
        _: &TicketReviewWrite,
        _: &Unchanged<'_>,
    ) -> Result<TicketReviewOutcome> {
        self.unrecorded("ticketReview")
    }
}
