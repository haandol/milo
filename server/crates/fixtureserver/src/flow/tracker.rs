//! The tracker of a delivery flow.

#[cfg(test)]
#[path = "tracker_tests.rs"]
mod tracker_tests;

use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use async_trait::async_trait;
use base::Result;
use cruntime::{EventKind, TicketMetadata};
use cstore::{EventConnection, EventConnectionWriteAccessState, EventProvider, TicketStatusRecordStage as Stage};
use ctx::Ctx;
use domain::Code;
use events::{
    BeforeTransition, Capabilities, Connector, Credential, LabelChange, PollOptions, PollResult, Port,
    TicketAccess, TicketEvent, TicketReviewOutcome, TicketReviewWrite, TicketWrite, TicketWriteOutcome, Unchanged,
};
use platform::Clock;
use workscope::ticket::{REVIEW_LABEL, with_section};

/// A state of the team's tickets, in the order work goes through them. The factory definition of the flow's repositories
/// names them; a ticket in the backlog is out of work.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum State {
    Backlog,
    Todo,
    InProgress,
    InReview,
    Done,
}

impl State {
    const ALL: [State; 5] = [State::Backlog, State::Todo, State::InProgress, State::InReview, State::Done];

    pub fn name(self) -> &'static str {
        match self {
            State::Backlog => "Backlog",
            State::Todo => "Todo",
            State::InProgress => "In Progress",
            State::InReview => "In Review",
            State::Done => "Done",
        }
    }
}

/// A ticket as its tracker holds it.
#[derive(Clone, Debug, PartialEq)]
pub struct Ticket {
    id: String,
    title: String,
    pub body: String,
    pub state: State,
    pub labels: Vec<String>,
    /// The comments by their ids.
    pub comments: HashMap<String, String>,
    created: i64,
    updated: i64,
}

/// A tracker with one ticket for each team, which a connection's scope names. It keeps what Milo and people write on the
/// tickets: polls and reads answer them as they are, and Milo's comments, transitions and review marks stay on them as the
/// shipped Linear adapter leaves them on an issue.
pub struct FlowTracker {
    shipped: Arc<Connector>,
    clock: Clock,
    /// By team.
    tickets: Mutex<HashMap<String, Ticket>>,
}

impl FlowTracker {
    pub fn new(shipped: Arc<Connector>, clock: Clock) -> FlowTracker {
        FlowTracker { shipped, clock, tickets: Mutex::default() }
    }

    fn tickets(&self) -> MutexGuard<'_, HashMap<String, Ticket>> {
        self.tickets.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Files the team's ticket, as a person does.
    pub fn file(&self, team: &str, title: &str, body: &str) {
        let now = (self.clock)();
        let ticket = Ticket {
            id: format!("issue-{team}"),
            title: title.to_owned(),
            body: body.to_owned(),
            state: State::Todo,
            labels: Vec::new(),
            comments: HashMap::new(),
            created: now,
            updated: now,
        };
        self.tickets().insert(team.to_owned(), ticket);
    }

    /// The team's ticket as it is; None before it is filed.
    pub fn ticket(&self, team: &str) -> Option<Ticket> {
        self.tickets().get(team).cloned()
    }

    /// Changes the team's ticket, as a person does.
    pub fn edit(&self, team: &str, change: impl FnOnce(&mut Ticket)) {
        if let Some(ticket) = self.tickets().get_mut(team) {
            change(ticket);
            self.touch(ticket);
        }
    }

    /// Dates a change of the ticket, which the next poll then reads.
    fn touch(&self, ticket: &mut Ticket) {
        ticket.updated = (self.clock)().max(ticket.updated + 1);
    }

    /// Changes the connection's ticket of this id and answers what the change does.
    fn on_ticket<T>(
        &self,
        connection: &EventConnection,
        id: &str,
        change: impl FnOnce(&mut Ticket) -> T,
    ) -> Result<T> {
        let mut tickets = self.tickets();
        let ticket = tickets.get_mut(&connection.scope).filter(|ticket| ticket.id == id);
        Ok(change(ticket.ok_or(Code::NotFound)?))
    }
}

fn event(team: &str, ticket: &Ticket) -> TicketEvent {
    let kind = match ticket.state {
        State::Done => EventKind::Closed,
        _ if ticket.created == ticket.updated => EventKind::Created,
        _ => EventKind::Updated,
    };
    TicketEvent {
        object_id: ticket.id.clone(),
        revision: ticket.updated.to_string(),
        occurred_at: ticket.updated as f64,
        title: ticket.title.clone(),
        body: ticket.body.clone(),
        url: Some(format!("https://linear.app/fixture/issue/{team}-1")),
        ticket: Some(TicketMetadata {
            identifier: Some(format!("{team}-1")),
            state: Some(ticket.state.name().to_owned()),
            labels: ticket.labels.clone(),
            created_at: Some(ticket.created as f64),
            priority: None,
        }),
        ..TicketEvent::new(kind)
    }
}

#[async_trait]
impl Port for FlowTracker {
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
        let Some(ticket) = self.ticket(&connection.scope) else { return Ok(PollResult::default()) };
        Ok(PollResult {
            events: vec![event(&connection.scope, &ticket)],
            cursor: Some(js::iso_string(ticket.updated as f64)),
            ..PollResult::default()
        })
    }

    async fn fetch_issues(
        &self,
        _: &Ctx,
        connection: &EventConnection,
        _: &Credential,
        ids: &[String],
        _: &HashMap<String, String>,
        _: Option<i64>,
    ) -> Result<Vec<TicketEvent>> {
        let ticket = self.ticket(&connection.scope).filter(|ticket| ids.contains(&ticket.id));
        Ok(ticket.iter().map(|ticket| event(&connection.scope, ticket)).collect())
    }

    async fn ticket_access(&self, _: &Ctx, _: &EventConnection, _: &Credential) -> Result<TicketAccess> {
        Ok(TicketAccess { state: EventConnectionWriteAccessState::Confirmed, reason: None })
    }

    /// A transition goes forward only.
    async fn ticket_write(
        &self,
        ctx: &Ctx,
        connection: &EventConnection,
        _: &Credential,
        input: &TicketWrite,
        before: Option<&dyn BeforeTransition>,
    ) -> Result<TicketWriteOutcome> {
        let comment_id = input.comment_id.clone().unwrap_or_else(|| format!("comment-{}", input.object_id));
        let current = self.on_ticket(connection, &input.object_id, |ticket| {
            ticket.comments.insert(comment_id.clone(), input.body.to_string());
            ticket.state
        })?;
        let mut outcome = TicketWriteOutcome { comment_id, ..TicketWriteOutcome::default() };
        let named = match input.stage {
            Some(Stage::Started) => input.states.started.as_deref(),
            Some(Stage::Review) => input.states.review.as_deref(),
            Some(Stage::Done) => input.states.done.as_deref(),
            Some(Stage::TicketReviewed) | None => None,
        };
        let target = State::ALL.into_iter().find(|state| Some(state.name()) == named && *state > current);
        let Some(target) = target else { return Ok(outcome) };
        if let Some(before) = before {
            before.sending(ctx, target.name()).await?;
        }
        self.on_ticket(connection, &input.object_id, |ticket| {
            ticket.state = target;
            self.touch(ticket);
        })?;
        outcome.transitioned = true;
        outcome.state = target.name().to_owned().into();
        Ok(outcome)
    }

    async fn ticket_review(
        &self,
        _: &Ctx,
        connection: &EventConnection,
        _: &Credential,
        input: &TicketReviewWrite,
        unchanged: &Unchanged<'_>,
    ) -> Result<TicketReviewOutcome> {
        self.on_ticket(connection, &input.object_id, |ticket| {
            if !unchanged(&ticket.title, &ticket.body) {
                return TicketReviewOutcome::Skipped;
            }
            if let Some(section) = &input.section {
                ticket.body = with_section(ticket.body.as_str(), section).to_string();
            }
            if let Some(change) = input.label {
                ticket.labels.retain(|label| label != REVIEW_LABEL);
                if change == LabelChange::Add {
                    ticket.labels.push(REVIEW_LABEL.to_owned());
                }
            }
            self.touch(ticket);
            TicketReviewOutcome::Written
        })
    }
}
