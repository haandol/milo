use std::collections::VecDeque;
use std::ops::Deref;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use async_trait::async_trait;
use base::Result;
use control::{Application, PassOptions, PassRuns, SCHEDULE_MS, Status, dispatch_pass, record_conductor_end};
use ctx::Ctx;
use futures::FutureExt;
use futures::future::BoxFuture;
use platform::Dependencies;
use ports::{ConductorPort, StepOutcome};
use runs::ClaimPicks;
use store::Kind;
use tokio::task::JoinHandle;

use crate::events::{MACHINE, execution_end};
use crate::{Case, Provider, TestClock, World, number_at, recorded, text_at};

/// The dispatcher of a recorded test: its world, whose ports answer as they answered the test, and the passes a deployment
/// runs over it.
pub struct Dispatch {
    pub world: World,
    pub case: &'static Case,
    pub provider: Arc<Provider>,
    /// The runs as the passes use them.
    pub runs: Arc<JudgedRuns>,
}

impl Deref for Dispatch {
    type Target = World;

    fn deref(&self) -> &World {
        &self.world
    }
}

/// Something that happens at an instant, whether a pass runs then or not.
pub struct Happening {
    pub at: i64,
    pub act: BoxFuture<'static, ()>,
}

impl Happening {
    pub fn new(at: i64, act: impl Future<Output = ()> + Send + 'static) -> Happening {
        Happening { at, act: act.boxed() }
    }
}

/// A notification that starts a pass through the conductor step: a change announcement, or the end of the execution of
/// `ended`, which the step records first.
pub struct Notice {
    pub at: i64,
    pub ended: Option<String>,
}

/// How the schedule runs its passes.
#[derive(Default)]
pub struct Schedule {
    /// When the first pass comes; the others follow a minute apart.
    pub start: i64,
    /// How many passes come at most.
    pub passes: usize,
    /// How long it takes to take the controller lease, and to read work whose end was not confirmed again.
    pub latency_ms: i64,
    pub happenings: Vec<Happening>,
    pub notices: Vec<Notice>,
    /// Asked after each pass; no other pass comes once it answers true.
    pub is_settled: Option<Box<dyn Fn() -> BoxFuture<'static, bool> + Send + Sync>>,
    /// Whether the scheduled passes announce the jobs that need a pass of their own, each of which then runs beside them.
    pub announces: bool,
    /// How many of the first announcements are lost.
    pub lost: usize,
}

/// A scheduled pass that ran.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Ran {
    pub scheduled: i64,
    pub begun: i64,
    pub ended: i64,
}

/// What a schedule ran.
#[derive(Debug)]
pub struct Scheduled {
    pub ran: Vec<Ran>,
    /// How often a tick found the controller lease held by another.
    pub refused: usize,
    /// When each announcement was made.
    pub announced: Vec<i64>,
}

impl Scheduled {
    /// Fails unless every scheduled pass ended before the next came and no tick found the lease held by another.
    #[track_caller]
    pub fn assert_handed_over(&self) {
        assert_eq!(self.refused, 0, "ticks found the lease held by another");
        self.assert_in_time();
    }

    /// Fails unless every scheduled pass ended before the next came.
    #[track_caller]
    pub fn assert_in_time(&self) {
        for pass in &self.ran {
            assert!(pass.ended < pass.scheduled + SCHEDULE_MS, "a pass ended late: {pass:?}");
        }
        assert!(self.ran.is_sorted_by(|one, next| one.ended <= next.begun), "passes overlap: {:?}", self.ran);
    }
}

impl Dispatch {
    /// The dispatcher of the one recorded test whose name contains `test`, with the records its first call `call` began
    /// with, at that instant; None skips the test. See [`World::new`] for `configure`.
    pub async fn at(
        test: &str,
        call: &str,
        configure: impl FnOnce(Dependencies) -> Dependencies,
    ) -> Option<Arc<Dispatch>> {
        let case = recorded().case(test);
        let world = World::at(case.call(call, 0), configure).await?;
        Some(Dispatch::over(world, case))
    }

    /// The dispatcher of a world whose services a test changed.
    pub fn over(world: World, case: &'static Case) -> Arc<Dispatch> {
        let provider = Provider::of(&world, case);
        let runs = Arc::new(JudgedRuns::new(world.services.runs.clone(), world.clock.clone()));
        Arc::new(Dispatch { world, case, provider, runs })
    }

    /// What the passes run on.
    pub fn application(&self) -> Application {
        Application { runs: self.runs.clone(), ..self.world.application() }
    }

    /// Runs a pass, which must dispatch.
    pub async fn pass(&self, options: PassOptions) {
        let options = PassOptions { telemetry_wait: Duration::ZERO, ..options };
        let status = dispatch_pass(&self.ctx, &self.application(), self.conductors.clone(), options).await;
        assert_eq!(status.expect("a pass that ends"), Status::Dispatched);
    }

    /// Takes a conductor's step of the run.
    pub async fn step(&self, run_id: &str, conductor: &str, slice_ms: i64) -> StepOutcome {
        self.services.runs.advance(&self.ctx, run_id, conductor, slice_ms).await.expect("a step that ends")
    }

    /// Takes the first step of the run's conductor, which starts the run's round and leaves it running.
    pub async fn start_round(&self, run_id: &str, conductor: &str) {
        self.runner.glance(true);
        let outcome = self.step(run_id, conductor, ports::STEP_SLICE_MS).await;
        self.runner.glance(false);
        assert_eq!(outcome, StepOutcome::Continue);
        let run = self.record(Kind::Runs, run_id).await;
        assert_eq!(text_at(&run, "status"), "running");
        assert!(number_at(&run, "rounds") >= 1, "no round started: {}", run.to_json());
    }

    /// Cancels the run as the administrator does and answers when that was asked for.
    pub async fn cancel(&self, run_id: &str) -> i64 {
        let run = self.run(run_id).await;
        let runs = &self.services.runs;
        let cancelled = runs.cancel(&self.ctx, "admin", &run.project_id, run_id, run.revision).await;
        cancelled.expect("a cancellation").value.cancel_requested_at.into_option().expect("its instant") as i64
    }

    /// Runs dispatcher passes as a deployment does. The schedule starts one every minute, once the one before it ended. A
    /// notification or an announcement starts one beside it, from the conductor step. What happens at an instant happens
    /// then, whatever a pass does; at the instant of a scheduled pass it comes first. After the last pass its minute still
    /// passes.
    ///
    /// Something that only happens once the test's records say so, such as the steps of a new conductor, is a task of the
    /// test's own that waits on the same clock.
    pub async fn schedule(self: &Arc<Self>, schedule: Schedule) -> Scheduled {
        let refused = self.leases.refused();
        self.set_latency(schedule.latency_ms);
        let beside = Arc::new(Beside { dispatch: self.clone(), passes: Mutex::default() });
        let (schedule_ends, end) = self.ctx.with_cancel();
        let mut happenings = beside.start(schedule.happenings, schedule.notices, &schedule_ends);

        let announcements = Arc::new(Announcements { lost: Mutex::new(schedule.lost), made: Mutex::default() });
        let announce = schedule.announces.then(|| announcements.clone().announcer(&beside));
        let mut ran: Vec<Ran> = Vec::new();
        let mut is_settled = false;
        for scheduled in (schedule.start..).step_by(SCHEDULE_MS as usize).take(schedule.passes) {
            self.clock.until(scheduled).await;
            happenings.happened(self.clock.now()).await;
            let begun = self.clock.now();
            let options =
                PassOptions { scheduled_at: Some(scheduled), announce: announce.clone(), ..PassOptions::default() };
            Box::pin(self.pass(options)).await;
            ran.push(Ran { scheduled, begun, ended: self.clock.now() });
            if let Some(settled) = &schedule.is_settled {
                is_settled = settled().await;
            }
            if is_settled {
                break;
            }
        }
        if let Some(last) = ran.last().filter(|_| !is_settled) {
            self.clock.until(last.scheduled + SCHEDULE_MS - 1).await;
        }
        happenings.happened(self.clock.now()).await;
        drop(end);
        beside.join().await;
        self.set_latency(0);
        let announced = announcements.made().clone();
        Scheduled { ran, refused: self.leases.refused() - refused, announced }
    }

    fn set_latency(&self, latency_ms: i64) {
        self.leases.set_latency(latency_ms);
        self.runs.set_latency(latency_ms);
    }
}

/// The passes that run beside the scheduled ones.
struct Beside {
    dispatch: Arc<Dispatch>,
    passes: Mutex<Vec<JoinHandle<()>>>,
}

/// What happens at its instant, in the order of the instants.
struct Happenings(VecDeque<(i64, JoinHandle<()>)>);

impl Happenings {
    /// Waits until everything of the instants up to `until` happened.
    async fn happened(&mut self, until: i64) {
        while let Some((_, happening)) = self.0.pop_front_if(|(at, _)| *at <= until) {
            happening.await.expect("what happens beside the passes");
        }
    }
}

impl Beside {
    /// Starts what happens at each instant: the acts in their order, then the notifications' passes. Nothing of it starts
    /// once the schedule ends.
    fn start(
        self: &Arc<Self>,
        happenings: Vec<Happening>,
        notices: Vec<Notice>,
        schedule_ends: &Ctx,
    ) -> Happenings {
        let mut instants: Vec<i64> = happenings.iter().map(|happening| happening.at).collect();
        instants.extend(notices.iter().map(|notice| notice.at));
        instants.sort_unstable();
        instants.dedup();
        let (mut happenings, mut notices) = (happenings, notices);
        let started = instants.into_iter().map(|at| {
            let acts: Vec<Happening> = happenings.extract_if(.., |happening| happening.at == at).collect();
            let notices: Vec<Notice> = notices.extract_if(.., |notice| notice.at == at).collect();
            let (beside, schedule_ends) = (self.clone(), schedule_ends.clone());
            let happening = async move {
                if schedule_ends.run(beside.dispatch.clock.until(at)).await.is_err() {
                    return;
                }
                for happening in acts {
                    happening.act.await;
                }
                for notice in notices {
                    beside.notify(notice.ended);
                }
            };
            (at, tokio::spawn(happening))
        });
        Happenings(started.collect())
    }

    /// Runs the pass of a notification as the conductor step does.
    fn notify(self: &Arc<Self>, ended: Option<String>) {
        let dispatch = self.dispatch.clone();
        let pass = tokio::spawn(async move {
            if let Some(conductor) = ended {
                let runs = &dispatch.services.runs;
                let recorded = record_conductor_end(&dispatch.ctx, runs, &execution_end(&conductor), MACHINE).await;
                assert_eq!(recorded.expect("the record of an end"), Some(conductor));
            }
            Box::pin(dispatch.pass(PassOptions { is_notified: true, ..PassOptions::default() })).await;
        });
        self.passes.lock().unwrap_or_else(PoisonError::into_inner).push(pass);
    }

    async fn join(&self) {
        let next = || self.passes.lock().unwrap_or_else(PoisonError::into_inner).pop();
        while let Some(pass) = next() {
            pass.await.expect("a pass beside the schedule");
        }
    }
}

/// The announcements of the scheduled passes.
struct Announcements {
    lost: Mutex<usize>,
    made: Mutex<Vec<i64>>,
}

impl Announcements {
    fn made(&self) -> MutexGuard<'_, Vec<i64>> {
        self.made.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn is_lost(&self) -> bool {
        let mut lost = self.lost.lock().unwrap_or_else(PoisonError::into_inner);
        let is_lost = *lost > 0;
        *lost -= usize::from(is_lost);
        is_lost
    }

    fn announcer(self: Arc<Self>, beside: &Arc<Beside>) -> runtime_client::Announce {
        let beside = beside.clone();
        Arc::new(move |_: &Ctx| {
            self.made().push(beside.dispatch.clock.now());
            if !self.is_lost() {
                beside.notify(None);
            }
            futures::future::ready(Ok(())).boxed()
        })
    }
}

/// The runs of a world as its passes use them: each judgement of the work that has to stop is noted with its instant, and
/// a read of work whose end was not confirmed takes the latency first.
pub struct JudgedRuns {
    runs: Arc<dyn PassRuns>,
    clock: Arc<TestClock>,
    judged: Mutex<Vec<i64>>,
    latency_ms: Mutex<i64>,
}

impl JudgedRuns {
    pub fn new(runs: Arc<dyn PassRuns>, clock: Arc<TestClock>) -> JudgedRuns {
        JudgedRuns { runs, clock, judged: Mutex::default(), latency_ms: Mutex::default() }
    }

    fn judged(&self) -> MutexGuard<'_, Vec<i64>> {
        self.judged.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// When each judgement so far was made.
    pub fn judgements(&self) -> Vec<i64> {
        self.judged().clone()
    }

    fn set_latency(&self, latency_ms: i64) {
        *self.latency_ms.lock().unwrap_or_else(PoisonError::into_inner) = latency_ms;
    }
}

#[async_trait]
impl PassRuns for JudgedRuns {
    async fn judge_stops(&self, ctx: &Ctx, conductors: &dyn ConductorPort, horizon: f64) -> Result<Option<f64>> {
        self.judged().push(self.clock.now());
        self.runs.judge_stops(ctx, conductors, horizon).await
    }

    /// The runs judge what has to stop before they claim.
    async fn dispatch(
        &self,
        ctx: &Ctx,
        conductors: &dyn ConductorPort,
        picks: &mut dyn ClaimPicks,
    ) -> Result<Option<f64>> {
        self.judged().push(self.clock.now());
        self.runs.dispatch(ctx, conductors, picks).await
    }

    async fn recover_publications(&self, ctx: &Ctx, admitted_before: f64) -> Result<()> {
        self.runs.recover_publications(ctx, admitted_before).await
    }

    async fn confirm_ends(&self, ctx: &Ctx) -> Result<()> {
        let latency_ms = *self.latency_ms.lock().unwrap_or_else(PoisonError::into_inner);
        self.clock.pass(latency_ms).await;
        self.runs.confirm_ends(ctx).await
    }
}
