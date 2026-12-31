//! A dispatcher pass: a run of ticks.
//!
//! A pass does what Symphony's poll loop does at its polling interval (SPEC 8.1). EventBridge Scheduler starts one every
//! minute. A change announcement, or the end of a conductor's execution, starts one of a single tick without project ticks
//! from the conductor step, which the dispatcher's one pass at a time never holds back.
//!
//! # A tick
//!
//! A tick holds the controller lease only while its own steps run, and works on one read of the canonical work list (see
//! [`Context::reading`](platform::Context::reading)). A scheduled pass runs one tick of projects, for those whose tick
//! comes due before the next scheduled pass, which would run it late. A project's ticks are so never further apart than its
//! polling interval, and an interval that is no whole number of minutes ticks at the scheduled minute before each tick
//! comes due (see [`ProjectTicks`]).
//!
//! The first tick
//!
//! 1. judges the work that has to stop, from the canonical store alone (SPEC 8.5): a cancellation, an allowance's end, a
//!    ticket moved out of the work states. A stall is judged by the conductor step that follows the work; the tick gives
//!    work whose conductor was lost a new one, whose first step judges it.
//! 2. does the duties of every project, active or not: stopped publications are recovered, unconfirmed ends are read again,
//!    unclear write receipts are read back, and the merge queue of a project that is not active any more is withdrawn. It
//!    also ends executions nothing follows, records the gauges, and in a scheduled pass reads the open pull requests of
//!    CodeCommit projects in apply mode for a new head, so its hold comes within a minute whatever the polling interval.
//! 3. with a project due, or in a pass a notification starts, queues the work of requests, claims queued work for new
//!    conductors within the concurrency limits, reconciles the due projects' pull requests and admits the control jobs.
//!    With no project due nothing new starts.
//!
//! # Tracker reads
//!
//! No tick waits for a tracker (see [`tickets::ReadSession`]). A scheduled pass reads the tickets with work and polls each
//! connection beside its ticks. What a read returns is written as it lands, under the reads lease, and a read still under
//! way at the handoff is let go and begun again by the next pass. A read that landed something a tick should see runs a tick
//! of its own, which claims. A claim picks the queued work that would take the free places now, in order, and claims ticket
//! work only on a read of its ticket sent after the pick (see [`tickets::Claims`]). A failed read claims nothing and keeps no
//! place (SPEC 8.1, 11.4, 16.2).
//!
//! # Work beside the ticks
//!
//! The control jobs, the reads of factory definitions and the ticket write-back go on under the background lease, land
//! through conditional writes, and hold back no tick. A tick whose process cannot take that lease starts none of them. A
//! scheduled pass that can announce starts only the jobs that can continue in a later pass, the validations. Any other job
//! runs to its end, so the pass announces it once it holds no background lease, and it runs in a pass of its own in the
//! conductor step. Every scheduled pass announces a queued job of that kind again, so a lost announcement delays the job by
//! one pass at most.
//!
//! # How long a pass stays
//!
//! No polling interval is shorter than the schedule's minute, so no pass waits for a later tick of projects. After its tick
//! a scheduled pass stays only for what it knows comes before the next scheduled pass: the reads under way and the claims
//! they land, and a stop or grace end. A pass that knows of neither ends at once. A pass a notification starts judges stops
//! for as long as a grace, and one it knows of until a scheduled pass has surely judged it too. So, when every notice of a
//! stop is lost, the next tick judges it, and the run stops or shows that its end could not be confirmed within 30 seconds of
//! that judgement, never before its grace is over.
//!
//! A scheduled pass lets the work beside its ticks go on until its handoff, [`HANDOFF_MS`](crate::HANDOFF_MS) before the
//! next one. Then it detaches the validations, and one that announces the other jobs ends whatever still runs, which is a
//! definition read or a ticket write. Every other pass waits for what still runs within what is left of its budget, judging
//! stops meanwhile, then detaches it or waits for its end, which the invocation must not outlive.

mod leases;
mod reads;
mod run;
mod tick;
mod times;
#[cfg(test)]
mod times_tests;

use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use base::Result;
use ctx::Ctx;
use jsjson::obj;
use observability::TELEMETRY_WAIT;
use platform::{Context, random_uuid};
use ports::ConductorPort;
use runtime_client::Announce;
use services::Services;
use store::Store;
use tickets::ReadSession;

use crate::pass::leases::PassLeases;
use crate::pass::reads::ReadsOfPass;
use crate::pass::run::Background;
use crate::pass::times::PassTimes;
use crate::ports::{ControlTelemetry, LeaseStore, PassRuns};
use crate::schedule::ProjectTicks;
use crate::times::{BUSY_JUDGE_MS, DISPATCH_PASS_MS, LEASE_WAIT_MS, RENEW_EVERY};

/// What passes run on. A process keeps one for all its passes.
#[derive(Clone)]
pub struct Application {
    /// The store of the leases.
    pub leases: Arc<dyn LeaseStore>,
    pub services: Arc<Services>,
    pub project_ticks: Arc<ProjectTicks>,
    #[doc(hidden)]
    pub runs: Arc<dyn PassRuns>,
    #[doc(hidden)]
    pub telemetry: Arc<dyn ControlTelemetry>,
}

impl Application {
    /// The services with the store they are composed over.
    pub fn new(store: Arc<Store>, services: Arc<Services>) -> Application {
        Application {
            leases: store,
            project_ticks: Arc::default(),
            runs: services.runs.clone(),
            telemetry: services.factory_telemetry.clone(),
            services,
        }
    }
}

/// How a pass ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Status {
    Dispatched,
    /// Another pass held the controller lease for longer than this one waits for it.
    Standby,
}

impl Status {
    /// What the pass answers its invocation.
    pub fn to_json(self) -> String {
        let status = match self {
            Status::Dispatched => "dispatched",
            Status::Standby => "standby",
        };
        obj! { "status" => status }.to_json()
    }
}

/// How a pass runs.
#[derive(Clone)]
pub struct PassOptions {
    /// Whether a notification starts the pass: one tick without project ticks.
    pub is_notified: bool,
    /// The instant the schedule started the pass for (see [`scheduled_for`](crate::scheduled_for)). The schedule starts a
    /// pass every minute from it, and the pass runs the ticks of the last of those instants by its start. The pass's start
    /// when None.
    pub scheduled_at: Option<i64>,
    /// Announces a change, which starts a pass of its own from the conductor step. A scheduled pass given it admits only
    /// the control jobs that can continue in a later pass and announces the others; without it a pass admits every job.
    pub announce: Option<Announce>,
    /// When the pass hands over at the latest, for a caller that starts the next pass itself; None for before the next
    /// scheduled pass.
    pub handoff_by: Option<i64>,
    /// How long, in all, the pass lets the work beside its ticks go on once it has no tick left to run.
    pub budget_ms: i64,
    /// How long a tick waits for the controller lease while another tick holds it.
    pub lease_wait_ms: i64,
    /// How often a long tick has stops judged beside it.
    pub judge_every: Duration,
    /// How often the pass renews the leases it holds.
    pub renew_every: Duration,
    /// How long the pass waits for its telemetry to be sent once its work is done.
    pub telemetry_wait: Duration,
}

impl Default for PassOptions {
    fn default() -> PassOptions {
        PassOptions {
            is_notified: false,
            scheduled_at: None,
            announce: None,
            handoff_by: None,
            budget_ms: DISPATCH_PASS_MS,
            lease_wait_ms: LEASE_WAIT_MS,
            judge_every: Duration::from_millis(BUSY_JUDGE_MS as u64),
            renew_every: RENEW_EVERY,
            telemetry_wait: TELEMETRY_WAIT,
        }
    }
}

/// One pass while it runs.
struct Pass {
    application: Application,
    context: Arc<Context>,
    conductors: Arc<dyn ConductorPort>,
    options: PassOptions,
    times: Arc<PassTimes>,
    /// Until when the pass lets the work beside its ticks go on once it has no tick left to run.
    budget_end: i64,
    /// Who holds the background and the reads lease.
    owner: String,
    leases: Arc<PassLeases>,
    session: Arc<ReadSession>,
    /// Held while the tick judges stops itself.
    judging: tokio::sync::Mutex<()>,
    /// The work beside the ticks, while the pass holds the lease of it.
    background: Mutex<Option<Background>>,
    /// Whether jobs that only a pass of their own runs wait to be announced.
    is_deferring: AtomicBool,
}

impl Pass {
    fn new(
        application: Application,
        conductors: Arc<dyn ConductorPort>,
        options: PassOptions,
    ) -> Result<Arc<Pass>> {
        let context = application.services.context.clone();
        let started = context.now();
        let phase = options.scheduled_at.unwrap_or(started);
        let handoff_by = options.handoff_by.unwrap_or(i64::MAX);
        let times = Arc::new(PassTimes::new(!options.is_notified, phase, started, handoff_by));
        let leases = PassLeases::new(application.leases.clone(), context.clone(), options.renew_every);
        let leases = Arc::new(leases);
        let session = application.services.tracker_reads.open(Arc::new(ReadsOfPass {
            context: context.clone(),
            times: times.clone(),
            leases: leases.clone(),
            project_ticks: application.project_ticks.clone(),
        }));
        Ok(Arc::new(Pass {
            context,
            conductors,
            times,
            budget_end: started + options.budget_ms,
            owner: random_uuid()?,
            leases,
            session,
            judging: tokio::sync::Mutex::default(),
            background: Mutex::default(),
            is_deferring: AtomicBool::new(false),
            options,
            application,
        }))
    }

    fn background(&self) -> MutexGuard<'_, Option<Background>> {
        self.background.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Whether the pass admits only the jobs that can continue in a later pass, and announces the others.
    fn announces_jobs(&self) -> bool {
        self.times.is_scheduled && self.options.announce.is_some()
    }
}

/// Runs one dispatcher pass: a run of ticks, whose course the module of this function describes.
///
/// Its telemetry is sent before it returns, with the leases let go and for [`telemetry_wait`](PassOptions::telemetry_wait)
/// at most, whatever became of the pass.
pub async fn dispatch_pass(
    ctx: &Ctx,
    application: &Application,
    conductors: Arc<dyn ConductorPort>,
    options: PassOptions,
) -> Result<Status> {
    let telemetry_wait = options.telemetry_wait;
    let status = match Pass::new(application.clone(), conductors, options) {
        Ok(pass) => Box::pin(pass.run(ctx)).await,
        Err(error) => Err(error),
    };
    application.telemetry.send(telemetry_wait).await;
    status
}
