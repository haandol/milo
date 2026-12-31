//! The periodic pass, and the work it starts beside itself.

use std::collections::HashSet;
use std::panic::AssertUnwindSafe;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use base::Result;
use cstore::{EventConnection, Project};
use ctx::Ctx;
use futures::FutureExt;
use futures::future::join_all;
use platform::{Context, LogKeys, Panicked};
use projects::project_operations;
use records::listed;
use tokio::sync::watch;
use work_domain::tickets::polled_tracker;

use crate::ports::LoopServices;
use crate::recovery::recovered;

/// How often, at most, a pass without due projects reads the pull requests of every project, in milliseconds.
pub const REMOTE_POLL_MS: i64 = 10_000;

/// The parts a caller does itself and leaves out of a pass.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PassOptions {
    /// The re-read of tickets.
    pub skip_tickets: bool,
    /// The polls of the connections.
    pub skip_polls: bool,
    /// The reconciliation of pull requests and remote receipts.
    pub skip_remote: bool,
    /// The work the pass starts beside itself: factory definition reads, ticket write-back and the gauges.
    pub skip_beside: bool,
}

/// Coordinates durable intake, admitted work and the reconciliation of remote outcomes for one controller.
///
/// Its pass, its reconciliation and each work beside it run once at a time: a call while one runs does nothing. A failure
/// of one duty changes nothing a later pass cannot try again and never stops the others; a failure to read the work
/// itself ends the pass with it.
pub struct Loop {
    pub(crate) context: Arc<Context>,
    pub(crate) services: LoopServices,
    /// The tickets feature's rules, as the request rules ask them.
    pub(crate) ticket_reviews: tickets::Reviews,
    ticking: Turn,
    pub(crate) remoting: Turn,
    /// When a reconciliation without due projects last began.
    pub(crate) last_remote: Mutex<i64>,
    observing: Turn,
    writing: Turn,
    /// How many works run beside the loop.
    working: watch::Sender<usize>,
}

/// What a loop did before: when a reconciliation without due projects last began, and which works beside it still run.
#[doc(hidden)]
#[derive(Clone, Copy, Debug, Default)]
pub struct LoopState {
    pub last_remote: i64,
    pub is_observing: bool,
    pub is_writing: bool,
}

impl Loop {
    pub fn new(context: Arc<Context>, services: LoopServices) -> Loop {
        Loop {
            ticket_reviews: tickets::Reviews(context.clone()),
            context,
            services,
            ticking: Turn::default(),
            remoting: Turn::default(),
            last_remote: Mutex::default(),
            observing: Turn::default(),
            writing: Turn::default(),
            working: watch::Sender::new(0),
        }
    }

    /// The loop in the middle of its life, as a test finds one.
    #[doc(hidden)]
    pub fn starting_from(self, state: LoopState) -> Loop {
        let LoopState { last_remote, is_observing, is_writing } = state;
        let running = |is_running| Turn(Arc::new(AtomicBool::new(is_running)));
        Loop {
            last_remote: Mutex::new(last_remote),
            observing: running(is_observing),
            writing: running(is_writing),
            ..self
        }
    }

    /// The periodic pass.
    ///
    /// Running work is reconciled first, then the connections due are polled, pattern reviews whose slot came start, ended
    /// requests give their cached workspace back, relocated models renew, split requests settle and every request whose work
    /// is due is admitted, signals start their reviews, and last the pull requests and remote receipts are reconciled (see
    /// [`remote`](Loop::remote)) and the work beside the loop starts (see [`beside`](Loop::beside)), without the parts the
    /// options leave out. Intake polls and ticket re-reads each keep their own interval.
    ///
    /// `due` are the projects whose tick the pass is, the only ones whose pull requests it reads; None is no tick, which
    /// reads every project's at most every [`REMOTE_POLL_MS`]. A dispatcher tick leaves the polls and re-reads out, which it
    /// runs beside itself. Nothing a failed pass started stays running but the work beside the loop.
    pub async fn pass(
        self: &Arc<Self>,
        ctx: &Ctx,
        due: Option<&HashSet<String>>,
        options: PassOptions,
    ) -> Result<()> {
        let Some(_turn) = self.ticking.take() else { return Ok(()) };
        let context = &*self.context;
        let store = &*context.store;
        // The tickets of waiting and running work are read again by id, once per connection, at its project's interval.
        // Work keeps running when that fails; the next interval reads again.
        if !options.skip_tickets {
            let read = self.services.ticket_reconciliation.reconcile_all(ctx).await;
            self.log_failed("ticket_reconciliation", read, LogKeys::default());
        }
        if !options.skip_polls {
            let polling = self.connections_to_poll(ctx).await?;
            self.poll_together(ctx, &polling).await;
        }
        // Each slot of an administrator's schedule is recorded only once handled.
        let reviewed = self.services.pattern_periods.due(ctx).await;
        self.log_failed("pattern_reviews", reviewed, LogKeys::default());
        // Each removal is recorded once tried.
        let discarded = runs::discard_ended_workspaces(ctx, context).await;
        self.log_failed("workspace_discard", discarded, LogKeys::default());
        for project in listed::<Project>(ctx, store, None).await? {
            let project_id = project.value.id.as_str();
            // A moved source or a concurrent adoption leaves the result waiting for its owners.
            let renewed = self.renew_finished_reevaluation(ctx, project_id).await;
            let keys = LogKeys { project_id: Some(project_id), ..LogKeys::default() };
            self.log_failed("reevaluation_renewal", renewed, keys);
        }
        // A cancelled parent stops its children before any of them is admitted in this pass.
        let settled = requests::settle_splits(ctx, context).await;
        self.log_failed("split_settlement", settled, LogKeys::default());
        self.admit_requests(ctx).await?;
        self.start_reviews(ctx).await?;
        if !options.skip_remote {
            self.remote(ctx, due, crate::RemoteOptions::default()).await?;
        }
        if !options.skip_beside {
            self.beside(ctx, None);
            self.snapshot_beside(ctx);
        }
        Ok(())
    }

    /// Starts the work the loop runs beside itself, each unless it runs already: the read of the repositories' factory
    /// definitions, whose large snapshots never delay work, and the ticket write-back, so a slow tracker never delays or
    /// changes work.
    ///
    /// Neither starts a project's read or a ticket's write once the time is `until`, in milliseconds (None for no bound);
    /// a later pass does what it leaves. It answers at once: the work goes on without the cancellation of `ctx`, and
    /// [`settled`](Loop::settled) waits for it.
    pub fn beside(self: &Arc<Self>, ctx: &Ctx, until: Option<i64>) {
        let ctx = ctx.without_cancel();
        if let Some(turn) = self.observing.take() {
            let (ctx, definitions) = (ctx.clone(), self.services.factory_definitions.clone());
            self.run_beside("factory_definitions", async move {
                let _turn = turn;
                definitions.observe_all(&ctx, until).await
            });
        }
        if let Some(turn) = self.writing.take() {
            let write_back = self.services.ticket_write_back.clone();
            self.run_beside("ticket_write_back", async move {
                let _turn = turn;
                write_back.reconcile_all(&ctx, until).await
            });
        }
    }

    /// Reads the gauges beside the loop and only queues them: whoever runs the pass sends them when it ends, so a slow or
    /// failing provider never holds it.
    fn snapshot_beside(self: &Arc<Self>, ctx: &Ctx) {
        let (ctx, telemetry) = (ctx.without_cancel(), self.services.telemetry.clone());
        self.run_beside("telemetry_snapshot", async move { telemetry.snapshot(&ctx).await });
    }

    /// Runs one work beside the loop, counted until it ends. Its failure, a panic included, is logged under the part's name
    /// and changes nothing else.
    fn run_beside(self: &Arc<Self>, part: &'static str, work: impl Future<Output = Result<()>> + Send + 'static) {
        let control = self.clone();
        self.working.send_modify(|count| *count += 1);
        tokio::spawn(async move {
            control.log_failed(part, recovered(work).await, LogKeys::default());
            control.working.send_modify(|count| *count -= 1);
        });
    }

    /// Waits for the work a pass or [`beside`](Loop::beside) started beside the loop, which a pass that ends with its
    /// process, as in a Lambda invocation, waits for. Sending telemetry is not part of it.
    pub async fn settled(&self) {
        let mut working = self.working.subscribe();
        // The sender lives as long as the loop, so the wait ends only with the work.
        let _ = working.wait_for(|count| *count == 0).await;
    }

    /// Whether no work runs beside the loop now.
    pub fn is_quiet(&self) -> bool {
        *self.working.borrow() == 0
    }

    /// The enabled connections of polled trackers whose project's poll interval passed since their last poll.
    async fn connections_to_poll(&self, ctx: &Ctx) -> Result<Vec<EventConnection>> {
        let context = &*self.context;
        let mut due = Vec::new();
        for connection in listed::<EventConnection>(ctx, &*context.store, None).await? {
            let connection = connection.value;
            let capabilities = context.events.as_ref().map(|events| events.capabilities(connection.provider));
            if !connection.enabled || !capabilities.is_some_and(polled_tracker) {
                continue;
            }
            if let Some(polled_at) = connection.last_polled_at.filter(|at| *at != 0.0) {
                let operations = project_operations(ctx, context, &connection.project_id).await?;
                if context.now() as f64 - polled_at < operations.poll_interval_ms {
                    continue;
                }
            }
            due.push(connection);
        }
        Ok(due)
    }

    /// Polls the connections side by side, each within the time of one poll, so no tracker delays another connection's.
    async fn poll_together(&self, ctx: &Ctx, connections: &[EventConnection]) {
        let polls = connections.iter().map(|connection| async {
            // The connection keeps a failure's category; only a panic is logged.
            let poll = AssertUnwindSafe(self.services.intake.poll(ctx, &connection.id));
            if poll.catch_unwind().await.is_err() {
                let keys = LogKeys {
                    project_id: Some(&connection.project_id),
                    connection_id: Some(&connection.id),
                    ..LogKeys::default()
                };
                self.context.log_unrecorded("intake_poll", &Panicked.into(), keys);
            }
        });
        join_all(polls).await;
    }

    /// Logs what failed a part of the control work that no record keeps and a later pass does again.
    pub(crate) fn log_failed(&self, part: &str, ended: Result<()>, keys: LogKeys<'_>) {
        if let Err(error) = ended {
            self.context.log_unrecorded(part, &error, keys);
        }
    }
}

/// The turn of a work that runs once at a time.
#[derive(Default)]
pub(crate) struct Turn(Arc<AtomicBool>);

impl Turn {
    /// The turn until the answer is dropped; None while someone has it.
    pub(crate) fn take(&self) -> Option<TurnHeld> {
        (!self.0.swap(true, Ordering::AcqRel)).then(|| TurnHeld(self.0.clone()))
    }
}

pub(crate) struct TurnHeld(Arc<AtomicBool>);

impl Drop for TurnHeld {
    fn drop(&mut self) {
        self.0.store(false, Ordering::Release);
    }
}
