//! The tracker reads a dispatcher pass runs beside its ticks.
//!
//! Each read is a task of its own, started by [`ReadSession::begin`]. Nothing ends it: not the pass, not a context that
//! was cancelled. It ends by its deadline, and its [`ReadUnderWay`] then takes it off the session, also after a panic.
//! What a read brought back is written in a [`WriteTurn`]: one at a time, by the read's own task under the lease the pass
//! holds for it, or, while the pass holds none, under the context of the pass's next tick, which waits in
//! [`ReadSession::apply`] until the read has finished its turn. A closed session gives no more turns, so what a read
//! still under way brings back is dropped, and the next pass reads again.

use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use async_trait::async_trait;
use base::Result;
use cstore::{EventConnection, Project, ProjectStatus};
use ctx::Ctx;
use domain::{Code, ensure};
use platform::Context;
use records::stored;
use tokio::sync::{Mutex as AsyncMutex, oneshot, watch};
use work_domain::tickets::polled_tracker;

use crate::reconciliation::connections_of;
use crate::settings::capabilities;
use crate::{Intake, POLL_READ_MS, Pending, PollLanding, TicketReconciliation, TicketRef, WriteTurn};

/// How long one read of a connection's tickets beside a dispatcher's ticks takes at most, every provider request of it
/// included: long enough for a normal tracker's answer, whatever the installation's polling intervals.
pub const TICKET_READ_MS: i64 = 20_000;

/// How long before a pass hands over its reads end, so that what the last of them read is written before it does.
pub const LANDING_MS: i64 = 1_000;

/// The least time a read starts with.
const LEAST_READ_MS: i64 = 1_000;

/// One of the reads of a connection beside the ticks.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ReadKind {
    /// Of its tickets with work, at its project's interval.
    Reread,
    /// Of its changes, at its project's interval.
    Poll,
    /// Of the tickets of the work a claim picked that no read sent after the pick reads.
    Claim,
}

impl ReadKind {
    /// How long one read takes at most.
    fn limit_ms(self) -> i64 {
        match self {
            ReadKind::Reread | ReadKind::Claim => TICKET_READ_MS,
            ReadKind::Poll => POLL_READ_MS,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct ReadKey {
    connection_id: String,
    kind: ReadKind,
}

/// What a dispatcher pass tells the reads beside its ticks.
#[async_trait]
pub trait PassReads: Send + Sync {
    /// Whether the pass reads each connection's tickets with work and polls it at its project's interval, as a scheduled
    /// pass does, or only reads the tickets of the work it is about to start, as one a notification starts does.
    fn is_periodic(&self) -> bool;

    /// The instant every read of the pass has ended by: [`LANDING_MS`] before it hands over or ends.
    fn until(&self) -> i64;

    /// The scheduled instant of the next pass, which reads what comes due from then; None when none is scheduled.
    fn next_pass_at(&self) -> Option<i64>;

    /// The polling interval that times the periodic reads of the project's connections: the one its next tick was
    /// scheduled by, so a change of the interval keeps a read already scheduled and times the ones after it, as it does
    /// the project's ticks.
    async fn interval_ms(&self, ctx: &Ctx, project_id: &str) -> Result<f64>;

    /// Whether the pass holds the lease that what its reads landed is written under, renewing it when its end is near.
    /// Without it the pass's next tick has them write under its own.
    async fn leased(&self, ctx: &Ctx) -> Result<bool>;
}

/// The tracker reads of this process and what it learned from them, which every dispatcher pass goes by.
pub struct TrackerReads {
    pub(crate) context: Arc<Context>,
    intake: Arc<Intake>,
    pub(crate) tickets: Arc<TicketReconciliation>,
    learned: Mutex<Learned>,
}

#[derive(Default)]
struct Learned {
    /// When each connection's periodic read of each kind last began.
    began: HashMap<ReadKey, i64>,
    /// How long each connection's last successful read of each kind took to answer; of a poll, its first page.
    answers: HashMap<ReadKey, i64>,
}

impl TrackerReads {
    /// The reads of the context's trackers, which poll through `intake` and apply what they read through `tickets`.
    pub fn new(context: Arc<Context>, intake: Arc<Intake>, tickets: Arc<TicketReconciliation>) -> TrackerReads {
        TrackerReads { context, intake, tickets, learned: Mutex::default() }
    }

    /// Begins the reads of one pass, which closes them as it hands over or ends.
    pub fn open(self: &Arc<Self>, pass: Arc<dyn PassReads>) -> Arc<ReadSession> {
        Arc::new(ReadSession {
            shared: Arc::clone(self),
            pass,
            state: Mutex::default(),
            landings: watch::Sender::new(()),
            writing: Arc::default(),
        })
    }

    /// Records how long the last answer of the connection's reads of the kind took. Public for tests to set.
    #[doc(hidden)]
    pub fn answered(&self, connection_id: &str, kind: ReadKind, took_ms: i64) {
        self.learn(&ReadKey { connection_id: connection_id.to_owned(), kind }, took_ms);
    }

    fn learn(&self, key: &ReadKey, took_ms: i64) {
        self.learned().answers.insert(key.clone(), took_ms);
    }

    fn learned(&self) -> MutexGuard<'_, Learned> {
        self.learned.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl Learned {
    /// The least time a read may start with: no read starts with less than its connection's last answer took. An answer
    /// that landed just past its limit counts as the limit. Otherwise a read that is due could never start, and the pass
    /// would wake for it again and again until it hands over.
    fn least_ms(&self, key: &ReadKey) -> i64 {
        let answer = self.answers.get(key).copied().unwrap_or_default();
        answer.min(key.kind.limit_ms()).max(LEAST_READ_MS)
    }
}

/// A read under way.
struct Flight {
    /// When it ends at the latest.
    deadline: i64,
    /// The tickets it reads, once it knows them.
    ids: HashSet<String>,
    /// Its place in the session's order, once it went to its tracker.
    order: Option<u64>,
}

/// What a session knows of its reads and of the work that waits for them. Its lock is never held across a wait, and it is
/// taken before the lock of what the process learned.
#[derive(Default)]
pub(crate) struct State {
    is_closed: bool,
    flights: HashMap<ReadKey, Flight>,
    /// The reads that wait for a tick to give them their write turn.
    queued: VecDeque<oneshot::Sender<WriteTurn>>,
    /// Whether something landed that a tick should see: a change to work, events taken in, the read of a ticket whose
    /// work waits for it, or the end of a read that work waited for.
    is_wanted: bool,
    /// Counts the session's picks and its reads as each goes to its tracker, so that a read after a pick shows as such.
    order: u64,
    /// The work the last claim picked that keeps its place while its ticket is read, by when the claims first picked it.
    pub(crate) picked: HashMap<String, u64>,
    /// The tickets of that work, each by the latest pick of its work.
    pub(crate) waiting: HashMap<TicketRef, u64>,
    /// Each ticket's latest read of this session whose state was judged, by when it went to its tracker.
    pub(crate) landed: HashMap<TicketRef, u64>,
    /// When each connection's last read of this pass failed.
    pub(crate) failed: HashMap<String, i64>,
}

impl State {
    pub(crate) fn next_order(&mut self) -> u64 {
        self.order += 1;
        self.order
    }

    fn is_due(&self) -> bool {
        !self.is_closed && (self.is_wanted || !self.queued.is_empty())
    }

    /// Whether the work that waits for the ticket was picked before the read of this order was sent.
    fn waited_before(&self, ticket: &TicketRef, order: u64) -> bool {
        self.waiting.get(ticket).is_some_and(|picked| *picked < order)
    }

    /// Whether a read of the ticket went to its tracker after the latest pick of the work that waits for it: one whose
    /// state was judged, or a re-read or a claim's read of it still under way.
    pub(crate) fn is_read_after_pick(&self, ticket: &TicketRef) -> bool {
        let picked = self.waiting.get(ticket).copied();
        let is_on_its_way = |kind| {
            let key = ReadKey { connection_id: ticket.connection_id.clone(), kind };
            self.flights
                .get(&key)
                .is_some_and(|flight| flight.order > picked && flight.ids.contains(&ticket.object_id))
        };
        self.landed.get(ticket).copied() > picked
            || is_on_its_way(ReadKind::Reread)
            || is_on_its_way(ReadKind::Claim)
    }
}

/// The tracker reads of one dispatcher pass. No tick waits for one, as Symphony keeps its workers running and tries again
/// at its next tick when a refresh fails (SPEC 8.5).
///
/// - A scheduled pass reads each enabled connection of an active project, its tickets with work and its changes, once the
///   polling interval since the connection's last read of the kind began passes before the next scheduled pass. So
///   consecutive reads are at most an interval apart.
/// - Every pass reads, after a claim, the tickets of the work the claim picked (see [`Claims`](crate::Claims)).
/// - At most one read of each kind runs per connection, each ending within its own time ([`TICKET_READ_MS`], a poll's
///   [`POLL_READ_MS`]) and never after [`PassReads::until`], so a slow or unresponsive tracker delays no other connection,
///   tick or handoff.
/// - What a read returns is written as it lands, one read's writes at a time, under the lease the pass holds for them, or
///   under the pass's next tick's when it holds none (see [`ReadSession::apply`]).
/// - Once the pass closed the session nothing it read is written: a read still under way is let go, and the next pass
///   begins it again.
pub struct ReadSession {
    pub(crate) shared: Arc<TrackerReads>,
    pass: Arc<dyn PassReads>,
    state: Mutex<State>,
    /// Says that something landed or a read ended. Sent under the state's lock.
    landings: watch::Sender<()>,
    /// Lets one read's writes happen at a time.
    writing: Arc<AsyncMutex<()>>,
}

/// The wait until a read that was begun went to its tracker or ended without a request.
pub(crate) struct Sending(oneshot::Receiver<()>);

impl Sending {
    pub(crate) async fn wait(self) {
        // Closed without a word: the read ended.
        let _ = self.0.await;
    }
}

impl ReadSession {
    pub(crate) fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn now(&self) -> i64 {
        self.shared.context.now()
    }

    /// Whether the session was closed: nothing more it reads is written.
    pub fn is_ended(&self) -> bool {
        self.state().is_closed
    }

    /// Whether a read is under way.
    pub fn is_busy(&self) -> bool {
        !self.state().flights.is_empty()
    }

    /// Whether something landed that a tick should handle now: a write that waits for one, a change to work, events a
    /// poll took in, or the read of a ticket whose work the last claim picked, answered, failed or not needed.
    pub fn is_due(&self) -> bool {
        self.state().is_due()
    }

    /// Ends once something lands or a read ends, which the pass's wait between its ticks ends on; at once while the
    /// session is due.
    pub fn signal(&self) -> impl Future<Output = ()> + Send + 'static {
        let state = self.state();
        let landings = (!state.is_due()).then(|| self.landings.subscribe());
        async move {
            if let Some(mut landings) = landings {
                let _ = landings.changed().await;
            }
        }
    }

    /// Ends the waits on the session's signal. The caller holds the state's lock, so no wait begins in between.
    fn notify(&self, _state: &mut State) {
        self.landings.send_replace(());
    }

    /// Has a tick look at what landed.
    pub(crate) fn want(&self, state: &mut State) {
        state.is_wanted = true;
        self.notify(state);
    }

    /// Starts each periodic read due now. It answers once each went to its tracker, never waiting for an answer.
    pub async fn start(self: &Arc<Self>, ctx: &Ctx) -> Result<()> {
        let due = self.periodic(ctx).await?;
        let sending: Vec<_> =
            due.into_iter().filter_map(|(kind, connection)| self.begin(ctx, kind, connection, None)).collect();
        for sending in sending {
            sending.wait().await;
        }
        Ok(())
    }

    /// When the pass should next wake for its reads: now while the session or a periodic read is due, else at the end of
    /// a read under way. None without either.
    pub async fn wake_at(&self, ctx: &Ctx) -> Result<Option<i64>> {
        let now = self.now();
        let ends = {
            let state = self.state();
            if state.is_closed {
                return Ok(None);
            }
            if state.is_due() {
                return Ok(Some(now));
            }
            // A read past its end that has not settled is looked at again shortly; its settling wakes the pass sooner.
            let end = |flight: &Flight| (flight.deadline + LANDING_MS / 2).max(now + LANDING_MS / 4);
            state.flights.values().map(end).min()
        };
        Ok(if self.periodic(ctx).await?.is_empty() { ends } else { Some(now) })
    }

    /// Gives, inside a tick and under its lease (`ctx`), the reads that landed while the pass held no lease of its own
    /// their write turn, one after the other, each to its end. Answers whether there was any.
    pub async fn apply(&self, ctx: &Ctx) -> bool {
        self.state().is_wanted = false;
        let mut is_any = false;
        while let Some(read) = self.next_queued() {
            is_any = true;
            let _writing = self.writing.lock().await;
            let (held, ended) = oneshot::channel::<()>();
            // A read that is gone hands its turn back.
            let _ = read.send(WriteTurn::holding(ctx.clone(), held));
            let _ = ended.await;
        }
        is_any
    }

    fn next_queued(&self) -> Option<oneshot::Sender<WriteTurn>> {
        self.state().queued.pop_front()
    }

    /// Closes the session: nothing more it reads is written, what waits for a tick is dropped, and each periodic read
    /// still under way is begun again by the next pass.
    pub fn close(&self) {
        let mut state = self.state();
        if state.is_closed {
            return;
        }
        state.is_closed = true;
        state.queued.clear();
        let mut learned = self.shared.learned();
        for (key, _) in state.flights.drain().filter(|(key, _)| key.kind != ReadKind::Claim) {
            learned.began.remove(&key);
        }
        self.notify(&mut state);
    }

    /// Waits for the write in progress of what a read landed, so that the lease it is made under can be let go after it.
    pub async fn drain(&self) {
        drop(self.writing.lock().await);
    }

    /// The periodic reads due now in a scheduled pass; none comes due later within it.
    async fn periodic(&self, ctx: &Ctx) -> Result<Vec<(ReadKind, EventConnection)>> {
        let context = &*self.shared.context;
        if self.is_ended() || !self.pass.is_periodic() {
            return Ok(Vec::new());
        }
        let now = self.now();
        let left = self.pass.until() - now;
        let next_pass_at = self.pass.next_pass_at();
        if left < LEAST_READ_MS {
            return Ok(Vec::new());
        }
        // A poll checks its owner's authority as it begins, which needs the pass's lease.
        let may_poll = self.pass.leased(ctx).await?;
        let mut due = Vec::new();
        let mut intervals: HashMap<String, f64> = HashMap::new();
        for connection in connections_of(ctx, context, None).await? {
            let declared = capabilities(context, connection.provider);
            let kinds =
                [(ReadKind::Reread, declared.reread), (ReadKind::Poll, may_poll && polled_tracker(declared))];
            let kinds: Vec<_> = kinds.into_iter().filter(|(_, is_read)| *is_read).map(|(kind, _)| kind).collect();
            if !connection.enabled || kinds.is_empty() {
                continue;
            }
            let interval = match intervals.get(&connection.project_id) {
                Some(interval) => *interval,
                None => {
                    let interval = self.interval_of(ctx, &connection.project_id).await?;
                    *intervals.entry(connection.project_id.clone()).or_insert(interval)
                }
            };
            if interval == 0.0 || interval.is_nan() {
                continue;
            }
            for kind in kinds {
                let key = ReadKey { connection_id: connection.id.clone(), kind };
                let state = self.state();
                let learned = self.shared.learned();
                // A read is due once its interval passed, or when it would pass before the next scheduled pass, where
                // the read would come late. None comes due later within the pass, which ends without waiting for one.
                let is_due = learned.began.get(&key).is_none_or(|began| {
                    let due_at = *began as f64 + interval;
                    next_pass_at.map_or(due_at <= now as f64, |next| due_at < next as f64)
                });
                if is_due && !state.flights.contains_key(&key) && left >= learned.least_ms(&key) {
                    due.push((kind, connection.clone()));
                }
            }
        }
        Ok(due)
    }

    /// The interval of the project's periodic reads; 0 while it is not active.
    async fn interval_of(&self, ctx: &Ctx, project_id: &str) -> Result<f64> {
        let project = stored::<Project>(ctx, &*self.shared.context.store, project_id).await?;
        let is_active = project.is_some_and(|project| project.value.status == ProjectStatus::Active);
        if is_active { self.pass.interval_ms(ctx, project_id).await } else { Ok(0.0) }
    }

    /// Begins a read of the connection, a claim's of only the tickets `object_ids`, unless one of the kind runs already
    /// or too little time is left for it. The caller waits for what the read prepares from the store, never for the
    /// tracker. The read goes on apart from the cancellation of `ctx`.
    pub(crate) fn begin(
        self: &Arc<Self>,
        ctx: &Ctx,
        kind: ReadKind,
        connection: EventConnection,
        object_ids: Option<Vec<String>>,
    ) -> Option<Sending> {
        let key = ReadKey { connection_id: connection.id, kind };
        let began = self.now();
        let until = self.pass.until().min(began + kind.limit_ms());
        {
            let mut state = self.state();
            let mut learned = self.shared.learned();
            let is_short = until - began < learned.least_ms(&key);
            if state.is_closed || state.flights.contains_key(&key) || is_short {
                return None;
            }
            state.flights.insert(key.clone(), Flight { deadline: until, ids: HashSet::new(), order: None });
            if kind != ReadKind::Claim {
                learned.began.insert(key.clone(), began);
            }
        }
        let (sent, sending) = oneshot::channel();
        let read = ReadUnderWay { session: Arc::clone(self), key, began, until, sent: Mutex::new(Some(sent)) };
        let ctx = ctx.without_cancel();
        // The read's failure category is kept with the connection or logged; a later read tries again.
        tokio::spawn(async move {
            match kind {
                ReadKind::Poll => read.poll(&ctx).await,
                ReadKind::Reread | ReadKind::Claim => read.tickets(&ctx, object_ids.as_deref()).await,
            }
        });
        Some(Sending(sending))
    }

    /// Waits for the turn to write what a read landed: under the pass's lease for them when it holds it, otherwise its
    /// next tick gives it. Refused with `not_ready` once the session is closed.
    async fn turn(&self, ctx: &Ctx) -> Result<WriteTurn> {
        let writing = Arc::clone(&self.writing).lock_owned().await;
        ensure(!self.is_ended(), Code::NotReady)?;
        if self.pass.leased(ctx).await.unwrap_or(false) {
            return Ok(WriteTurn::holding(ctx.clone(), writing));
        }
        let given = {
            let mut state = self.state();
            ensure(!state.is_closed, Code::NotReady)?;
            let (give, given) = oneshot::channel();
            state.queued.push_back(give);
            self.want(&mut state);
            given
        };
        drop(writing);
        given.await.map_err(|_| Code::NotReady.into())
    }
}

/// One read under way, which ends when this is dropped.
struct ReadUnderWay {
    session: Arc<ReadSession>,
    key: ReadKey,
    began: i64,
    until: i64,
    /// Tells who began the read that it went to its tracker; dropping it, that it ended without.
    sent: Mutex<Option<oneshot::Sender<()>>>,
}

impl Drop for ReadUnderWay {
    fn drop(&mut self) {
        let mut state = self.session.state();
        state.flights.remove(&self.key);
        self.session.notify(&mut state);
    }
}

impl ReadUnderWay {
    fn sending(&self) {
        let sent = self.sent.lock().unwrap_or_else(PoisonError::into_inner).take();
        if let Some(sent) = sent {
            let _ = sent.send(());
        }
    }

    fn ticket(&self, object_id: &str) -> TicketRef {
        TicketRef { connection_id: self.key.connection_id.clone(), object_id: object_id.to_owned() }
    }

    /// Polls the connection, each page written as it lands.
    async fn poll(&self, ctx: &Ctx) {
        let landing = Pages { read: self, is_first: Mutex::new(true) };
        let polled = self.session.shared.intake.poll_scheduled(
            ctx,
            &self.key.connection_id,
            Some(self.until),
            Some(&landing),
        );
        let _ = polled.await;
    }

    /// Reads the connection's tickets with work, only `asked` when given, and writes their state as it lands, noting for
    /// the claims each ticket whose state was judged, or is being read, and when its read went to the tracker.
    ///
    /// A tick is wanted once the read changed work, judged a ticket whose work waits for it, or failed while such work
    /// waited: that work then keeps its place no longer. So it is when the read answered but left such a ticket unjudged,
    /// which counts as a failed read of the connection, and once a claim's read ended while work waited for a ticket it
    /// did not read.
    async fn tickets(&self, ctx: &Ctx, asked: Option<&[String]>) {
        let session = &*self.session;
        let shared = &*session.shared;
        let connection_id = &self.key.connection_id;
        let mut order = None;
        let read = shared
            .tickets
            .read(
                ctx,
                connection_id,
                |pending| self.pick(pending, asked),
                Some(self.until),
                || order = Some(self.went_out()),
            )
            .await;
        let landed_at = session.now();
        let Ok(Some(read)) = read else {
            let mut state = session.state();
            state.failed.insert(connection_id.clone(), landed_at);
            if state.waiting.keys().any(|ticket| ticket.connection_id == *connection_id) {
                session.want(&mut state);
            }
            return;
        };
        if let Some(asked) = asked {
            // One claim's read runs per connection: work picked while it was under way has its ticket read next.
            let mut state = session.state();
            let is_missed =
                |ticket: &TicketRef| ticket.connection_id == *connection_id && !asked.contains(&ticket.object_id);
            if state.waiting.keys().any(is_missed) {
                session.want(&mut state);
            }
        }
        let Some(order) = order else { return };
        shared.learn(&self.key, landed_at - read.started_at);
        // The turn goes on until what the read says of the waiting work is noted: the tick that gave it claims on that.
        let Ok(turn) = session.turn(ctx).await else { return };
        let Ok(applied) = shared.tickets.apply_read(&turn.ctx, &read).await else { return };
        let mut state = session.state();
        for object_id in &applied.settled {
            state.landed.insert(self.ticket(object_id), order);
        }
        // A ticket whose work waits for this read but whose state it left unjudged, because the connection's owner is no
        // longer an administrator, say, is read no better than by a failed read: that work keeps its place no longer, and
        // the connection is not read for a claim within its interval (SPEC 11.4).
        let is_settled = |object_id: &String| applied.settled.contains(object_id);
        let is_waited_for = |state: &State, object_id: &String| state.waited_before(&self.ticket(object_id), order);
        let is_unjudged = read.ids.iter().any(|id| !is_settled(id) && is_waited_for(&state, id));
        if is_unjudged {
            state.failed.insert(connection_id.clone(), landed_at);
        }
        if is_unjudged || applied.changed || applied.settled.iter().any(|id| is_waited_for(&state, id)) {
            session.want(&mut state);
        }
    }

    /// The tickets to read, noted with the flight. A ticket asked for without work to read again needs no read for its
    /// work to be claimed.
    fn pick(&self, pending: &Pending, asked: Option<&[String]>) -> Vec<String> {
        let is_asked = |id: &&String| asked.is_none_or(|asked| asked.contains(id));
        let ids: Vec<String> = pending.ids.iter().filter(is_asked).cloned().collect();
        let mut state = self.session.state();
        if let Some(flight) = state.flights.get_mut(&self.key) {
            flight.ids = ids.iter().cloned().collect();
        }
        for id in asked.unwrap_or_default().iter().filter(|id| !ids.contains(id)) {
            let ticket = self.ticket(id);
            if state.waiting.contains_key(&ticket) {
                self.session.want(&mut state);
            }
            let order = state.next_order();
            state.landed.insert(ticket, order);
        }
        ids
    }

    /// Notes that the read goes to its tracker now and answers its place in the session's order.
    fn went_out(&self) -> u64 {
        let order = {
            let mut state = self.session.state();
            let order = state.next_order();
            if let Some(flight) = state.flights.get_mut(&self.key) {
                flight.order = Some(order);
            }
            order
        };
        self.sending();
        order
    }
}

/// The pages of a session's periodic poll as they land.
struct Pages<'a> {
    read: &'a ReadUnderWay,
    is_first: Mutex<bool>,
}

#[async_trait]
impl PollLanding for Pages<'_> {
    async fn turn(&self, ctx: &Ctx) -> Result<WriteTurn> {
        self.read.session.turn(ctx).await
    }

    fn sending(&self) {
        self.read.sending();
    }

    /// Notes how long the first page took to answer, and has a tick look at the events a page took in.
    fn took(&self, count: usize) {
        let session = &*self.read.session;
        let is_first = std::mem::take(&mut *self.is_first.lock().unwrap_or_else(PoisonError::into_inner));
        if is_first {
            session.shared.learn(&self.read.key, session.now() - self.read.began);
        }
        if count > 0 {
            session.want(&mut session.state());
        }
    }
}
