//! How a dispatcher's claim takes queued work whose ticket has to be read first.

use std::collections::HashMap;
use std::sync::Arc;

use base::Result;
use cstore::{EventConnection, Run};
use ctx::Ctx;
use projects::project_operations;
use records::stored;

use crate::TicketRef;
use crate::tracker_reads::{ReadKind, ReadSession};

/// What a claim does with queued work that would take a free place now.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ClaimPick {
    /// It is claimed now.
    Claim,
    /// It keeps the place while its ticket is read.
    Wait,
    /// It keeps no place.
    Skip,
}

/// A claim's judgement of the queued work that would take the free places now, in the claim's order, as Symphony
/// reconciles, reads its candidates and then dispatches them in order (SPEC 8.1, 16.2). The claim asks for each piece of
/// work in order with [`Claims::pick`], and then starts the reads with [`Claims::read`].
///
/// - Work without a ticket its connection reads again is claimed at once.
/// - Ticket work is claimed on a read of its ticket sent after the claims of this pass first picked it. Until that read
///   lands it keeps its place, which no work later in the order takes, while one read per connection of just those tickets
///   is sent, or a re-read that went to its tracker after the pick reads them. The tick that this landing runs claims the
///   work whose ticket is still eligible then.
/// - A connection whose read in this pass failed, reached its limit, or answered without judging a ticket whose work
///   waited for it within its project's interval is not read for a claim, and its work keeps no place, as Symphony skips
///   dispatch when its candidate fetch fails (SPEC 11.4): an unresponsive tracker holds no place another connection's
///   work could take.
/// - Work the claims of this pass no longer pick, a later one in the order having taken its place, gives that place up,
///   and when it is picked again only a read sent after that pick claims it.
pub struct Claims {
    session: Arc<ReadSession>,
    intervals: HashMap<String, f64>,
    /// The work that keeps its place, by when the claims of the pass first picked it.
    picked: HashMap<String, u64>,
    /// The tickets of that work, each by the latest pick of its work.
    waiting: HashMap<TicketRef, u64>,
    reading: Vec<ConnectionTickets>,
}

/// The tickets of one connection a claim reads.
struct ConnectionTickets {
    connection_id: String,
    project_id: String,
    object_ids: Vec<String>,
}

impl ReadSession {
    /// Begins a claim's judgement.
    pub fn claims(self: &Arc<Self>) -> Claims {
        Claims {
            session: Arc::clone(self),
            intervals: HashMap::new(),
            picked: HashMap::new(),
            waiting: HashMap::new(),
            reading: Vec::new(),
        }
    }
}

impl Claims {
    /// Whether a read of the connection failed in this pass within its project's interval.
    async fn failed_recently(&mut self, ctx: &Ctx, connection_id: &str, project_id: &str) -> Result<bool> {
        let context = &*self.session.shared.context;
        let interval = match self.intervals.get(project_id) {
            Some(interval) => *interval,
            None => {
                let interval = project_operations(ctx, context, project_id).await?.poll_interval_ms;
                *self.intervals.entry(project_id.to_owned()).or_insert(interval)
            }
        };
        let failed_at = self.session.state().failed.get(connection_id).copied();
        Ok(failed_at.is_some_and(|at| at as f64 > context.now() as f64 - interval))
    }

    /// How the queued run, which would take a free place now, is claimed.
    pub async fn pick(&mut self, ctx: &Ctx, run: &Run) -> Result<ClaimPick> {
        let Some(ticket) = self.session.shared.tickets.ticket_of(ctx, run).await? else {
            return Ok(ClaimPick::Claim);
        };
        if self.failed_recently(ctx, &ticket.connection_id, &run.project_id).await? {
            return Ok(ClaimPick::Skip);
        }
        let picked_at = {
            let mut state = self.session.state();
            let earlier = state.picked.get(&run.id).copied();
            let picked_at = earlier.unwrap_or_else(|| state.next_order());
            if state.landed.get(&ticket).is_some_and(|landed| *landed > picked_at) {
                return Ok(ClaimPick::Claim);
            }
            picked_at
        };
        self.picked.insert(run.id.clone(), picked_at);
        let latest = self.waiting.entry(ticket.clone()).or_insert(picked_at);
        *latest = picked_at.max(*latest);
        let TicketRef { connection_id, object_id } = ticket;
        match self.reading.iter_mut().find(|reading| reading.connection_id == connection_id) {
            Some(reading) if reading.object_ids.contains(&object_id) => {}
            Some(reading) => reading.object_ids.push(object_id),
            None => self.reading.push(ConnectionTickets {
                connection_id,
                project_id: run.project_id.clone(),
                object_ids: vec![object_id],
            }),
        }
        Ok(ClaimPick::Wait)
    }

    /// Starts the reads due now, then for each connection one read of the tickets of the work that keeps its place that no
    /// read sent after the pick reads. It answers once each went to its tracker.
    pub async fn read(mut self, ctx: &Ctx) -> Result<()> {
        let session = Arc::clone(&self.session);
        {
            let mut state = session.state();
            state.picked = std::mem::take(&mut self.picked);
            state.waiting = self.waiting.clone();
        }
        // The reads due now start first: a re-read among them reads the tickets of the work picked as well.
        session.start(ctx).await?;
        let mut sending = Vec::new();
        for ConnectionTickets { connection_id, project_id, object_ids } in std::mem::take(&mut self.reading) {
            // A connection whose read failed meanwhile is not read again for a claim within its interval.
            if self.failed_recently(ctx, &connection_id, &project_id).await? {
                continue;
            }
            let left = session.unread(&connection_id, object_ids);
            if left.is_empty() {
                continue;
            }
            let connection = stored::<EventConnection>(ctx, &*session.shared.context.store, &connection_id).await?;
            if let Some(connection) = connection {
                sending.extend(session.begin(ctx, ReadKind::Claim, connection.value, Some(left)));
            }
        }
        for sending in sending {
            sending.wait().await;
        }
        // A read that landed while the claim judged is for the next tick to claim on.
        let mut state = session.state();
        let is_landed = self
            .waiting
            .iter()
            .any(|(ticket, picked_at)| state.landed.get(ticket).is_some_and(|landed| landed > picked_at));
        if is_landed {
            session.want(&mut state);
        }
        Ok(())
    }
}

impl ReadSession {
    /// The tickets that no read sent after their pick reads.
    fn unread(&self, connection_id: &str, object_ids: Vec<String>) -> Vec<String> {
        let state = self.state();
        let is_unread = |object_id: &String| {
            let ticket = TicketRef { connection_id: connection_id.to_owned(), object_id: object_id.clone() };
            !state.is_read_after_pick(&ticket)
        };
        object_ids.into_iter().filter(is_unread).collect()
    }
}
