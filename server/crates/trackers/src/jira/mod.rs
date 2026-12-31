//! Jira issues: polled, read again, and written back by comment and workflow transition. Milo's ticket review section goes
//! at the end of the issue's description and its ticket review label on the issue.

mod clock;
mod read;
mod review;
mod write;

use std::sync::{Arc, LazyLock, Mutex};

use base::Result;
use base64::Engine;
use base64::prelude::BASE64_STANDARD;
use connectors::providerhttp::Client;
use cstore::{EventConnection, EventProvider};
use ctx::Ctx;
use domain::{Code, ensure};
use events::{Adapter, Capabilities, Credential, IssueFetcher, Poller, Sweeper, TicketReviewer, TicketWriter};
use regex::Regex;
use tokio::time::Instant;
use tz::Zone;

use crate::api::Api;
use crate::recent::Recent;
use crate::tracker::is_number;

/// How many connections' time zones are remembered.
const ZONES_MAX: usize = 1000;

/// The adapter for Jira.
pub struct Jira {
    http: Arc<Client>,
    /// The time zone each connection's user reads JQL in, and when Jira answered it.
    zones: Mutex<Recent<(Zone, Instant)>>,
}

impl Jira {
    pub fn new(http: Arc<Client>) -> Jira {
        Jira { http, zones: Mutex::new(Recent::new(ZONES_MAX)) }
    }

    fn api<'a>(&'a self, ctx: &'a Ctx, connection: &'a EventConnection, credential: &Credential) -> Api<'a> {
        let authorization = match credential.username.as_deref() {
            None | Some("") => format!("Bearer {}", credential.token),
            Some(name) => format!("Basic {}", BASE64_STANDARD.encode(format!("{name}:{}", credential.token))),
        };
        Api { http: &self.http, ctx, connection, headers: vec![("authorization", authorization)] }
    }
}

/// The key of the connection's project, which goes into JQL.
fn project(connection: &EventConnection) -> Result<&str> {
    static SCOPE: LazyLock<Regex> = LazyLock::new(|| js::ascii_pattern("(?i)^[A-Z][A-Z0-9_]*$"));
    ensure(SCOPE.is_match(&connection.scope), Code::InvalidInput)?;
    Ok(&connection.scope)
}

/// The path of an issue.
fn issue_path(id: &str) -> Result<String> {
    ensure(is_number(id), Code::InvalidInput)?;
    Ok(format!("/rest/api/3/issue/{id}"))
}

impl Adapter for Jira {
    fn provider(&self) -> EventProvider {
        EventProvider::Jira
    }

    fn capabilities(&self) -> Capabilities {
        Capabilities {
            creatable: true,
            intake: true,
            poll: true,
            tickets: true,
            reread: true,
            write_back: true,
            label_progress: false,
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
