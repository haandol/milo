//! Reading the tickets of unfinished work again and applying the state they are in.

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex, PoisonError};

use async_trait::async_trait;
use base::{Error, Result};
use cstore::{
    EventConnection, Profile, Project, ProjectStatus, Role, Run, TicketSnapshot, TicketStatusRecord, WorkRequest,
    WorkRequestOrigin,
};
use ctx::Ctx;
use domain::{Code, Failure};
use events::TicketEvent;
use futures::future::join_all;
use platform::{Context, LogKeys, source_credential};
use projects::project_operations;
use records::{listed, put, required, stored};
use requests::ProjectRecords;
use store::atomic;
use work_domain::tickets::{ticket_groups, ticket_key, ticket_snapshot};
use workscope::ticket::written_by_milo;

use crate::settings::{capabilities, tracker};
use crate::snapshots::{identifier_of, newest, newly_observed, requests_of};
use crate::ticket_states::{Judged, Outcome, decide, vanished};
use crate::{Removals, ticket_status_id};

/// How long after its first attempt a transition Milo is still sending keeps the ticket's state from being judged.
/// Retries of the same stage do not extend it.
const WRITING_MS: f64 = 10.0 * 60_000.0;

/// What the reconciliation asks of the runs.
#[async_trait]
pub trait RunControl: Send + Sync {
    /// Stops this process's execution of a run whose cancellation was recorded.
    async fn interrupt(&self, ctx: &Ctx, run_id: &str) -> Result<()>;

    /// Resumes a run its request's hold stopped, now that the hold is released. A run that cannot resume stays visible
    /// as held work for its owner.
    async fn resume_held(&self, ctx: &Ctx, run_id: &str) -> Result<()>;
}

/// A connection's tickets with work, as one read sees them.
pub struct Pending {
    /// The tickets whose requests are held or still have work to do, in the order their first request is stored.
    pub ids: Vec<String>,
    /// The persisted readable key of each ticket that has one.
    pub identifiers: HashMap<String, String>,
}

/// What one read of a connection's tickets returned, to be applied once it lands.
pub struct TicketRead {
    pub connection: EventConnection,
    /// The tickets it read; none when there was nothing to read.
    pub ids: Vec<String>,
    pub events: Vec<TicketEvent>,
    /// When the read was sent. A label missing from what it returned counts as taken off only when Milo confirmed it
    /// before then, so a read already on its way while Milo put its label on is not taken for a person's removal.
    pub started_at: i64,
}

/// What applying a read did.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct AppliedRead {
    /// How many of the tickets it read came back.
    pub count: usize,
    /// The tickets whose state was judged. One whose write failed is not among them.
    pub settled: Vec<String>,
    /// Whether a ticket's state held, released or ended work.
    pub changed: bool,
}

impl AppliedRead {
    fn settle(&mut self, object_id: &str, applied: Applied) {
        if applied != Applied::Failed {
            self.settled.push(object_id.to_owned());
        }
        self.changed |= applied == Applied::Changed;
    }
}

/// What applying one ticket's state did.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Applied {
    /// Its write failed: its authority was lost or the requests changed meanwhile. They are as they were.
    Failed,
    Unchanged,
    /// It held, released or ended work.
    Changed,
}

/// The ticket a run works for and the connection that reads it again.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct TicketRef {
    pub connection_id: String,
    pub object_id: String,
}

/// Reads the tickets of requests that still have work again, by id, at each project's poll interval, once per connection
/// and tick whatever the number of runs, and applies their current state under the adopted profile's selection, as
/// Symphony's tick refreshes the tracker state of its running issues (SPEC 8.5).
///
/// - A terminal ticket stops its work like a closed one.
/// - A ticket outside the active states, or without a required label, holds its request: no new run starts, running work
///   receives stop intent, and branch, pull request and usage stay. When the ticket is back the hold is released, and the
///   stopped work resumes within its remaining allowance.
/// - A ticket the read no longer returns, because it was deleted or the connection can no longer see it, holds its
///   request the same way until it is seen again.
/// - A hold and an end apply to the subtasks split from the request and their runs as well: a hold stops their running
///   work and they wait with their parent until its release resumes it; an end cancels those that have not ended.
/// - A state Milo itself wrote is never read as a person's change, and never undoes a person's move out of the work
///   states either.
/// - A read that fails changes nothing until the next interval.
///
/// A dispatcher pass reads beside its ticks (see [`TrackerReads`](crate::TrackerReads)) and applies each read here as it
/// lands.
pub struct TicketReconciliation {
    context: Arc<Context>,
    runs: Arc<dyn RunControl>,
    /// When each connection's tickets with work were last read together, in this process.
    refreshed: Mutex<HashMap<String, i64>>,
}

/// The tickets one read reads, of a connection's tickets with work.
struct Selection {
    connection_id: String,
    /// The tickets to read; None for all of them.
    object_ids: Option<HashSet<String>>,
}

#[async_trait]
impl Removals for TicketReconciliation {
    /// Holds the work of the ticket exactly as a re-read that no longer returns it would, and only where that re-read
    /// could later see it again and release the hold.
    async fn removed(&self, ctx: &Ctx, connection_id: &str, object_id: &str) -> Result<()> {
        let context = &*self.context;
        let connection = required::<EventConnection>(ctx, &*context.store, connection_id).await?.value;
        if !self.can_read(ctx, &connection).await? {
            return Ok(());
        }
        if self.pending(ctx, &connection).await?.ids.iter().any(|id| id == object_id) {
            self.apply(ctx, &connection, object_id, None, context.now()).await?;
        }
        Ok(())
    }
}

impl TicketReconciliation {
    /// The reconciliation of the context's tickets, which interrupts and resumes work through `runs`.
    pub fn new(context: Arc<Context>, runs: Arc<dyn RunControl>) -> TicketReconciliation {
        TicketReconciliation { context, runs, refreshed: Mutex::default() }
    }

    /// When each connection's tickets with work were last read together, for tests to set and read.
    #[doc(hidden)]
    pub fn refreshed(&self) -> &Mutex<HashMap<String, i64>> {
        &self.refreshed
    }

    /// Reads each connection's tickets with work again, all of them in one read, once its project's polling interval
    /// passed since they were last read. The connections are read side by side, each read applied as it lands.
    ///
    /// A connection whose read failed changes nothing, as Symphony keeps its workers running when their refresh fails
    /// (SPEC 8.5): work of its tickets is judged on what was last read.
    pub async fn reconcile_all(&self, ctx: &Ctx) -> Result<()> {
        let context = &*self.context;
        let mut reading = Vec::new();
        for connection in connections_of(ctx, context, None).await? {
            if !connection.enabled || !capabilities(context, connection.provider).reread {
                continue;
            }
            let now = context.now();
            // A connection whose project cannot be read now is read again at its next interval.
            let Ok(operations) = project_operations(ctx, context, &connection.project_id).await else { continue };
            if self.is_due(&connection.id, now, operations.poll_interval_ms) {
                reading.push(Selection { connection_id: connection.id, object_ids: None });
            }
        }
        self.refresh_together(ctx, reading).await;
        Ok(())
    }

    /// Whether the connection's tickets are due to be read together; then their read counts from now.
    fn is_due(&self, connection_id: &str, now: i64, interval_ms: f64) -> bool {
        let mut refreshed = self.refreshed.lock().unwrap_or_else(PoisonError::into_inner);
        let is_due = refreshed.get(connection_id).is_none_or(|last| (now - last) as f64 >= interval_ms);
        if is_due {
            refreshed.insert(connection_id.to_owned(), now);
        }
        is_due
    }

    /// Reads again, right before the runs may start, the ticket each of them works for (see
    /// [`TicketReconciliation::ticket_of`]), once per connection however many they are, and applies their state as a
    /// re-read does. So work whose ticket closed or left the work states since its last read never starts, as Symphony
    /// reads an issue again before it dispatches its retry (SPEC 8.4).
    ///
    /// Answers the connections whose read failed, which changed nothing: no work of their tickets should start then, as
    /// Symphony schedules a retry whose refresh failed again (SPEC 16.6). Work without a ticket its connection can read
    /// again needs no read.
    pub async fn before_start(&self, ctx: &Ctx, starting: &[&Run]) -> Result<HashSet<String>> {
        let mut tickets: HashMap<String, HashSet<String>> = HashMap::new();
        for run in starting {
            if let Some(ticket) = self.ticket_of(ctx, run).await? {
                tickets.entry(ticket.connection_id).or_default().insert(ticket.object_id);
            }
        }
        let reading = tickets
            .into_iter()
            .map(|(connection_id, ids)| Selection { connection_id, object_ids: Some(ids) })
            .collect();
        Ok(self.refresh_together(ctx, reading).await)
    }

    /// Reads the tickets of each selection, the connections side by side, and applies each read as it lands, one
    /// connection's at a time, so a slow connection delays no other's judgement. Answers the connections whose read
    /// failed or could not be applied; a later tick reads them again.
    async fn refresh_together(&self, ctx: &Ctx, reading: Vec<Selection>) -> HashSet<String> {
        let applying = &tokio::sync::Mutex::new(());
        let refresh = |selection: Selection| async move {
            let read = self.read(ctx, &selection.connection_id, |pending| selection.of(pending), None, || {}).await;
            let applied = match read {
                Ok(Some(read)) => {
                    let _one_at_a_time = applying.lock().await;
                    self.apply_read(ctx, &read).await.is_ok()
                }
                Ok(None) | Err(_) => false,
            };
            (!applied).then_some(selection.connection_id)
        };
        join_all(reading.into_iter().map(refresh)).await.into_iter().flatten().collect()
    }

    /// The ticket the run works for and the connection that reads it again: its request's own ticket, or for a subtask
    /// the ticket of the request it was split from, through the enabled connection it came from when that can read
    /// tickets again. None otherwise.
    pub async fn ticket_of(&self, ctx: &Ctx, run: &Run) -> Result<Option<TicketRef>> {
        let (context, store) = (&*self.context, &*self.context.store);
        let request_id = run.request_id.as_deref().filter(|id| !id.is_empty());
        let Some(request) = stored_request(ctx, context, request_id).await? else { return Ok(None) };
        let is_subtask = request.origin.get() == Some(&WorkRequestOrigin::Subtask);
        let parent_id = request.parent_id.as_deref().filter(|id| is_subtask && !id.is_empty());
        let owner = stored_request(ctx, context, parent_id).await?.unwrap_or(request);
        if !owner.ticket.is_value() {
            return Ok(None);
        }
        let object_id = &owner.source.object_id;
        let reads_it = |connection: &EventConnection| {
            connection.enabled
                && owner.source.provider == *connection.provider.as_str()
                && capabilities(context, connection.provider).reread
                && owner.logical_key == ticket_key(&connection.id, object_id)
        };
        let connections = listed::<EventConnection>(ctx, store, Some(&owner.project_id)).await?;
        let connection = connections.into_iter().map(|connection| connection.value).find(reads_it);
        Ok(connection.map(|connection| TicketRef { connection_id: connection.id, object_id: object_id.clone() }))
    }

    /// Reads one connection's tickets with work now and applies them. Answers how many came back, none when the read
    /// failed.
    pub async fn reconcile(&self, ctx: &Ctx, connection_id: &str) -> Result<usize> {
        let read = self.read(ctx, connection_id, |pending| pending.ids.clone(), None, || {}).await?;
        let Some(read) = read else { return Ok(0) };
        Ok(self.apply_read(ctx, &read).await?.count)
    }

    /// Whether the connection's tickets with work are read again: it is enabled, its tracker reads tickets by id, and
    /// its project is active.
    async fn can_read(&self, ctx: &Ctx, connection: &EventConnection) -> Result<bool> {
        if !connection.enabled || !capabilities(&self.context, connection.provider).reread {
            return Ok(false);
        }
        let project = required::<Project>(ctx, &*self.context.store, &connection.project_id).await?;
        Ok(project.value.status == ProjectStatus::Active)
    }

    /// The current state of the connection's tickets with work that `pick` picks, by one read of the tracker port
    /// however many they are (the adapter batches and pages it). It writes nothing: [`TicketReconciliation::apply_read`]
    /// applies it.
    ///
    /// Every provider request ends by `until`, in milliseconds since the epoch, and none is sent once that has passed.
    /// `sending` learns when the read goes to the tracker. With nothing to read the answer is a read of no tickets; a
    /// read the tracker failed is None, logged with its bounded category.
    pub async fn read(
        &self,
        ctx: &Ctx,
        connection_id: &str,
        pick: impl FnOnce(&Pending) -> Vec<String> + Send,
        until: Option<i64>,
        sending: impl FnOnce() + Send,
    ) -> Result<Option<TicketRead>> {
        let context = &*self.context;
        let connection = required::<EventConnection>(ctx, &*context.store, connection_id).await?.value;
        let mut read = TicketRead { connection, ids: Vec::new(), events: Vec::new(), started_at: context.now() };
        let connection = &read.connection;
        let Some(events) = &context.events else { return Ok(Some(read)) };
        if !self.can_read(ctx, connection).await? {
            return Ok(Some(read));
        }
        let mut pending = self.pending(ctx, connection).await?;
        // Every ticket with work is read again, whatever the profile selects: a deleted ticket holds its work either way.
        let ids = pick(&pending);
        if ids.is_empty() {
            return Ok(Some(read));
        }
        let secret = context.store.secret(ctx, &connection.project_id, &connection.credential_id).await?;
        let left = until.map(|until| until - context.now());
        if left.is_some_and(|left| left <= 0) {
            return Ok(self.failed(connection, &Code::ProviderUnavailable.into()));
        }
        sending();
        let started_at = context.now();
        let asked: HashSet<&String> = ids.iter().collect();
        pending.identifiers.retain(|id, _| asked.contains(id));
        let credential = source_credential(secret);
        let fetched = events.fetch_issues(ctx, connection, &credential, &ids, &pending.identifiers, left).await;
        match fetched {
            Ok(events) => {
                (read.ids, read.events, read.started_at) = (ids, events, started_at);
                Ok(Some(read))
            }
            Err(error) => Ok(self.failed(connection, &error)),
        }
    }

    /// Logs the bounded category of a failed read. Work goes on with what was last known; the next interval reads again.
    fn failed(&self, connection: &EventConnection, error: &Error) -> Option<TicketRead> {
        let code = error.find::<Failure>().map_or(Code::ProviderUnavailable, |failure| failure.code);
        let keys = LogKeys {
            project_id: Some(&connection.project_id),
            connection_id: Some(&connection.id),
            code: Some(code.as_str()),
            ..LogKeys::default()
        };
        self.context.log("ticket.refresh_failed", keys);
        None
    }

    /// The connection's tickets whose requests are held or still have work to do.
    async fn pending(&self, ctx: &Ctx, connection: &EventConnection) -> Result<Pending> {
        let records = ProjectRecords::read(ctx, &*self.context.store, &connection.project_id).await?;
        let work = records.work();
        let mut pending = Pending { ids: Vec::new(), identifiers: HashMap::new() };
        for group in ticket_groups(connection, records.requests.iter().map(|request| &request.value)) {
            let latest = newest(group.requests.iter().copied(), |request| request.created_at);
            let is_held = group.requests.iter().any(|request| request.hold.is_value());
            if !is_held && latest.is_none_or(|latest| work.is_finished(latest)) {
                continue;
            }
            pending.ids.push(group.object_id.to_owned());
            // The persisted key lets an adapter read the ticket directly after a restart.
            if let Some(identifier) = identifier_of(group.requests.iter().copied()) {
                pending.identifiers.insert(group.object_id.to_owned(), identifier.to_owned());
            }
        }
        Ok(pending)
    }

    /// Applies the state a read returned to each ticket it asked for, one ticket's transaction at a time. A ticket the
    /// read did not return is gone from the connection's view. Fails only when interrupting work a state stopped failed.
    pub async fn apply_read(&self, ctx: &Ctx, read: &TicketRead) -> Result<AppliedRead> {
        let mut applied = AppliedRead::default();
        for event in &read.events {
            let Some(ticket) = &event.ticket else { continue };
            applied.count += 1;
            let snapshot = ticket_snapshot(ticket, self.context.now() as f64);
            let result =
                self.apply(ctx, &read.connection, &event.object_id, Some(&snapshot), read.started_at).await?;
            applied.settle(&event.object_id, result);
        }
        let returned: HashSet<&String> = read.events.iter().map(|event| &event.object_id).collect();
        for object_id in read.ids.iter().filter(|id| !returned.contains(id)) {
            let result = self.apply(ctx, &read.connection, object_id, None, read.started_at).await?;
            applied.settle(object_id, result);
        }
        Ok(applied)
    }

    /// Applies a ticket's current state, read at `read_at`, to its requests, and stops and resumes the work it concerns.
    /// Without a snapshot the read no longer returns the ticket. Fails only when interrupting the work it stopped failed.
    async fn apply(
        &self,
        ctx: &Ctx,
        connection: &EventConnection,
        object_id: &str,
        snapshot: Option<&TicketSnapshot>,
        read_at: i64,
    ) -> Result<Applied> {
        let judged = atomic(&*self.context.store, ctx, |ctx| async move {
            self.judge(&ctx, connection, object_id, snapshot, read_at).await
        });
        // Lost authority or a concurrent change leaves the requests as they were; the next interval reads again.
        let Ok(outcome) = judged.await else { return Ok(Applied::Failed) };
        let Some(Outcome { stopped, resume }) = outcome else { return Ok(Applied::Unchanged) };
        for run_id in &resume {
            let _ = self.runs.resume_held(ctx, run_id).await;
        }
        for run_id in &stopped {
            self.runs.interrupt(ctx, run_id).await?;
        }
        Ok(Applied::Changed)
    }

    /// Judges a ticket's state in the caller's transaction; None when it changed nothing.
    async fn judge(
        &self,
        ctx: &Ctx,
        connection: &EventConnection,
        object_id: &str,
        snapshot: Option<&TicketSnapshot>,
        read_at: i64,
    ) -> Result<Option<Outcome>> {
        let (context, store) = (&*self.context, &*self.context.store);
        context.check_control(ctx).await?;
        // Like a delivered event, a refresh acts on the word of a current administrator who connected it.
        let owner = context.on_behalf_of(ctx, &connection.owner_id, &connection.project_id).await?;
        let project = context.project(ctx, &owner.id, &connection.project_id, Role::Admin).await?;
        if project.status != ProjectStatus::Active {
            return Ok(None);
        }
        let profile = required::<Profile>(ctx, store, &project.profile_id).await?.value;
        let settings = tracker(&profile);
        let logical_key = &ticket_key(&connection.id, object_id);
        let group = requests_of(ctx, context, &project.id, logical_key).await?;
        if group.is_empty() {
            return Ok(None);
        }
        let Some(snapshot) = snapshot else {
            return vanished(ctx, context, &owner.id, &project.id, logical_key).await;
        };
        for request in &group {
            if let Some(record) = newly_observed(request, Some(snapshot)) {
                let record = record.with("updatedAt", context.now());
                put::<WorkRequest>(ctx, store, record, request.value.revision).await?;
            }
        }
        let status = stored::<TicketStatusRecord>(ctx, store, &ticket_status_id(logical_key)).await?;
        let status = status.as_ref().map(|status| &status.value);
        // Milo's own transition may be on its way: the state is judged once it is recorded, or once it reads back as that
        // transition's named target.
        let is_writing = status
            .and_then(|status| status.writing.get())
            .is_some_and(|writing| context.now() as f64 - writing.at < WRITING_MS);
        let states = settings.and_then(|settings| settings.states.as_ref());
        if is_writing && !written_by_milo(snapshot.state.as_deref(), status, states) {
            return Ok(None);
        }
        // Whether Milo's label is a signal is judged on the connection as it stands now, not as it was read.
        let current = required::<EventConnection>(ctx, store, &connection.id).await?.value;
        let judged = Judged {
            connection: &current,
            actor_id: &owner.id,
            project_id: &project.id,
            logical_key,
            snapshot,
            settings,
            status,
            read_at,
        };
        decide(ctx, context, judged).await
    }
}

impl Selection {
    fn of(&self, pending: &Pending) -> Vec<String> {
        let is_selected = |id: &&String| self.object_ids.as_ref().is_none_or(|selected| selected.contains(*id));
        pending.ids.iter().filter(is_selected).cloned().collect()
    }
}

/// The event connections of the project, or of every project without one, in the store's order.
pub(crate) async fn connections_of(
    ctx: &Ctx,
    context: &Context,
    project_id: Option<&str>,
) -> Result<Vec<EventConnection>> {
    let connections = listed::<EventConnection>(ctx, &*context.store, project_id).await?;
    Ok(connections.into_iter().map(|connection| connection.value).collect())
}

async fn stored_request(ctx: &Ctx, context: &Context, id: Option<&str>) -> Result<Option<WorkRequest>> {
    let Some(id) = id else { return Ok(None) };
    Ok(stored::<WorkRequest>(ctx, &*context.store, id).await?.map(|request| request.value))
}
