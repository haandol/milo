//! GitHub issues: taken in by polling, read again by number, and written back by one Milo comment, progress labels and
//! closing. Milo's ticket review section goes at the end of the issue's body and its ticket review label on the issue.

mod read;
mod write;

use std::sync::{Arc, LazyLock, Mutex, PoisonError};

use base::Result;
use connectors::providerhttp::Client;
use connectors::values::{is_safe_integer, provider_identifier, text};
use cruntime::EventKind;
use cstore::{EventConnection, EventProvider};
use ctx::Ctx;
use domain::{Code, ensure};
use events::{
    Adapter, Capabilities, Credential, IssueFetcher, Poller, Sweeper, TicketEvent, TicketMetadata, TicketReviewer,
    TicketWriter,
};
use js::{ascii_pattern, strict_equal};
use jsjson::{Object, format_number};
use regex::Regex;

use crate::api::Api;
use crate::recent::Recent;
use crate::tracker::{created_time, labels_of, name_or_none, normalized, timestamp};

/// How many issue numbers are remembered.
const NUMBERS_MAX: usize = 10_000;

/// The adapter for GitHub issues.
pub struct Github {
    http: Arc<Client>,
    /// The numbers seen for issue ids, so that a known issue is read directly: GitHub has no read by issue id.
    numbers: Mutex<Recent<u64>>,
}

impl Github {
    pub fn new(http: Arc<Client>) -> Github {
        Github { http, numbers: Mutex::new(Recent::new(NUMBERS_MAX)) }
    }

    /// The connection's API and the path of its repository.
    fn repository<'a>(
        &'a self,
        ctx: &'a Ctx,
        connection: &'a EventConnection,
        credential: &Credential,
    ) -> Result<(Api<'a>, String)> {
        static SCOPE: LazyLock<Regex> = LazyLock::new(|| ascii_pattern(r"^[\w.-]+/[\w.-]+$"));
        ensure(SCOPE.is_match(&connection.scope), Code::InvalidInput)?;
        let headers = vec![
            ("authorization", format!("Bearer {}", credential.token)),
            ("x-github-api-version", "2022-11-28".to_owned()),
        ];
        Ok((Api { http: &self.http, ctx, connection, headers }, format!("/repos/{}", connection.scope)))
    }

    fn recalled(&self, connection: &EventConnection, id: &str) -> Option<u64> {
        let numbers = self.numbers.lock().unwrap_or_else(PoisonError::into_inner);
        numbers.get(&number_key(connection, id)).copied()
    }

    /// The event of an issue as GitHub's REST API writes it, whose number is remembered for its id.
    fn event(&self, connection: &EventConnection, issue: &Object) -> Result<TicketEvent> {
        let object_id = provider_identifier(issue.member("id"))?;
        let (created_at, updated_at) = (issue.member("created_at"), issue.member("updated_at"));
        let occurred_at = timestamp(updated_at)?;
        let kind = if issue.string("state").is_some_and(|state| *state == "closed") {
            EventKind::Closed
        } else if strict_equal(created_at, updated_at) {
            EventKind::Created
        } else {
            EventKind::Updated
        };
        let number = issue.number("number");
        let event = normalized(TicketEvent {
            object_id,
            occurred_at,
            title: text(issue.member("title"))?,
            body: issue.text("body"),
            url: Some(text(issue.member("html_url"))?),
            ticket: Some(TicketMetadata {
                identifier: number.map(|number| format!("#{}", format_number(number))),
                state: name_or_none(issue.member("state")),
                labels: labels_of(issue.member("labels")),
                created_at: created_time(created_at),
                priority: None,
            }),
            ..TicketEvent::new(kind)
        })?;
        if let Some(number) = number.filter(|number| is_safe_integer(*number) && *number > 0.0) {
            let mut numbers = self.numbers.lock().unwrap_or_else(PoisonError::into_inner);
            numbers.set(number_key(connection, &event.object_id), number as u64);
        }
        Ok(event)
    }
}

fn number_key(connection: &EventConnection, id: &str) -> String {
    format!("{}/{}#{id}", connection.origin, connection.scope)
}

impl Adapter for Github {
    fn provider(&self) -> EventProvider {
        EventProvider::Github
    }

    fn capabilities(&self) -> Capabilities {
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

    fn poller(&self) -> Option<&dyn Poller> {
        Some(self)
    }

    fn sweeper(&self) -> Option<&dyn Sweeper> {
        Some(self)
    }

    fn issue_fetcher(&self) -> Option<&dyn IssueFetcher> {
        Some(self)
    }

    fn ticket_writer(&self) -> Option<&dyn TicketWriter> {
        Some(self)
    }

    fn ticket_reviewer(&self) -> Option<&dyn TicketReviewer> {
        Some(self)
    }
}
