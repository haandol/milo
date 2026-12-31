//! The delivery service: what every publication is checked against right before it is sent, and what follows one.

use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::{Arc, OnceLock, Weak};

use async_trait::async_trait;
use base::Result;
use connectors::source::{self, Credential};
use cstore::{
    Baseline, BaselineStatus, Project, Pull, Role, Run, RunKind, RunStatus, User, WorkRequest, WorkRequestState,
};
use ctx::Ctx;
use domain::{Code, RequestHeld, ensure};
use platform::{Context, ensure_active, source_credential};
use projects::DecisionApprovals;
use records::{Entry, required};
use requests::{is_held, wants_no_change};

use crate::flights::Flights;
use crate::pull_work::{TicketWaits, pull_work_stops};

/// What follows the records a delivery makes. None of it changes the recorded remote state or fails the delivery.
#[async_trait]
pub trait DeliveryObserver: Send + Sync {
    /// Removes the tier label Milo applied for an earlier diff once a new diff replaced it, so the label never stands for
    /// unreviewed code. A failure leaves the label recorded, and the next tier processing removes or replaces it.
    async fn release_tier_label(&self, _ctx: &Ctx, _actor: &User, _pull: &Entry<Pull>) -> Result<()> {
        Ok(())
    }

    /// Follows an observed merge: records who merged it and keeps its executed scenarios as evaluation cases. `is_first` only
    /// for the observation that recorded the merge. A later read of the pull request follows it again while its record does
    /// not say who merged it.
    async fn merged(&self, _ctx: &Ctx, _pull: &Entry<Pull>, _is_first: bool) -> Result<()> {
        Ok(())
    }

    /// Observes, once its write committed, a run that recording its publication ended: one that waited for its publication,
    /// after a first one that failed, stayed unclear or was interrupted by a restart, and that the recorded publication
    /// completes or cancels.
    fn run_ended(&self, _run: &Entry<Run>) {}

    /// Observes, once its write committed, how many flaky CI records a read added to the pull request (see
    /// [`observe_flaky`](crate::observe_flaky)).
    fn flaky_ci_added(&self, _pull: &Entry<Pull>, _added: usize) {}
}

/// Delivers checked work as the work branch and pull request of its logical change.
///
/// Before anything is sent, the current authority, project state, basis, baseline and approvals are checked again. Once a
/// publication was submitted, a repeated call only reads the remote state back and records what it finds: a write whose
/// response was lost is never sent again.
///
/// Every call must be awaited to its end: one given up between a write and its record leaves a receipt that only later
/// reads, or an administrator, settle. [`publish_run`](Delivery::publish_run) and [`settle_run`](Delivery::settle_run) see
/// to that themselves.
pub struct Delivery {
    pub(crate) context: Arc<Context>,
    approvals: Arc<DecisionApprovals>,
    pub(crate) tickets: Arc<dyn TicketWaits>,
    pub(crate) flights: Flights,
    observer: OnceLock<Weak<dyn DeliveryObserver>>,
}

impl Delivery {
    pub fn new(
        context: Arc<Context>,
        approvals: Arc<DecisionApprovals>,
        tickets: Arc<dyn TicketWaits>,
    ) -> Delivery {
        Delivery { context, approvals, tickets, flights: Flights::default(), observer: OnceLock::new() }
    }

    /// Tells the observer of everything recorded from now on; only the first observer is kept. The delivery does not keep
    /// it alive: whoever connects the services holds it.
    pub fn observe(&self, observer: Weak<dyn DeliveryObserver>) {
        self.observer.get_or_init(|| observer);
    }

    fn observer(&self) -> Option<Arc<dyn DeliveryObserver>> {
        self.observer.get()?.upgrade()
    }

    /// Whether this service is publishing the run, or reading its publication back, right now; its receipt is then not
    /// settled yet.
    pub fn is_publishing(&self, run_id: &str) -> bool {
        self.flights.has(run_id)
    }

    pub(crate) fn source(&self) -> Result<&dyn source::Port> {
        Ok(self.context.source.as_deref().ok_or(Code::NotReady)?)
    }

    pub(crate) async fn credential(&self, ctx: &Ctx, project: &Project) -> Result<Credential> {
        let credential = self.context.store.secret(ctx, &project.id, &project.connection.credential_id).await?;
        Ok(source_credential(credential))
    }

    /// Checks the current authority, run state, basis, baseline and approvals immediately before a publication.
    ///
    /// Code work is published, even as a draft, only while its request still stands behind the change, by the same
    /// judgement as Milo's other work on its pull request (see [`pull_work_stops`]). The request is not cancelled. It is
    /// neither split nor done (`not_ready`), since a split parent delivers nothing of its own and its subtasks carry the
    /// work. It is on a confirmed parent revision and still holds the very analysis the change was made under
    /// (`conflict`). An ordinary (non-draft) pull request also needs the request to be ready: while it waits for analysis
    /// or decision confirmation under that same analysis, only a draft for manual review can be published. A newer input
    /// revision does not stop it. Whether it may begin now is judged apart (see
    /// [`assert_may_begin`](Self::assert_may_begin)).
    ///
    /// An improvement batch that ended is presented no more (`cancelled`). As this runs in the transaction that admits
    /// each write, an end recorded first refuses the write, and a write admitted first keeps the end refused until its
    /// outcome is settled.
    pub(crate) async fn guard(&self, ctx: &Ctx, actor: &User, run: &Run, draft: bool) -> Result<()> {
        let context = &*self.context;
        let store = &*context.store;
        let project = match run.request_id.as_deref().filter(|id| !id.is_empty()) {
            Some(request_id) => {
                let request = required::<WorkRequest>(ctx, store, request_id).await?.value;
                ensure(request.state != WorkRequestState::Cancelled, Code::Cancelled)?;
                if run.kind == RunKind::Change {
                    self.assert_stands_behind(ctx, &request, run, draft).await?;
                }
                context.own_request(ctx, &actor.id, &request).await?
            }
            None => context.project(ctx, &actor.id, &run.project_id, Role::Admin).await?,
        };
        ensure_active(&project)?;
        let current = &required::<Run>(ctx, store, &run.id).await?.value;
        ensure(!current.cancel_requested && current.stage != "termination_unknown", Code::Cancelled)?;
        let has_ended_batch = current.improvement.as_ref().is_some_and(|batch| batch.ended.is_some());
        ensure(!has_ended_batch, Code::Cancelled)?;
        ensure(current.basis == context.run_basis(ctx, &project, current).await?, Code::Conflict)?;
        if current.kind != RunKind::Baseline {
            let baseline_id = project.baseline_id.as_deref().filter(|id| !id.is_empty()).ok_or(Code::NotReady)?;
            let baseline = required::<Baseline>(ctx, store, baseline_id).await?.value;
            ensure(baseline.status == BaselineStatus::Adopted, Code::NotReady)?;
        }
        if current.kind == RunKind::Change {
            self.approvals.assert_frozen_decisions(ctx, current).await?;
        }
        Ok(())
    }

    /// Refuses the publication of a change its request no longer stands behind.
    async fn assert_stands_behind(&self, ctx: &Ctx, request: &WorkRequest, run: &Run, draft: bool) -> Result<()> {
        ensure(!matches!(request.state, WorkRequestState::Split | WorkRequestState::Done), Code::NotReady)?;
        ensure(draft || request.state == WorkRequestState::Ready, Code::NotReady)?;
        let store = &*self.context.store;
        let stops = pull_work_stops(ctx, store, &*self.tickets, run, draft).await?;
        ensure(stops.iter().all(|stop| stop.lets_publication_continue()), Code::Conflict)
    }

    /// Refuses to begin the publication of a change run whose logical request asks for no change any more (`cancelled`), or is
    /// held ([`RequestHeld`]): nothing is published for it, and in a hold the change may be published once that ends. Refuses
    /// that of work that was resumed meanwhile too (`not_ready`). A publication that began before is finished.
    pub(crate) async fn assert_may_begin(&self, ctx: &Ctx, run: &Run) -> Result<()> {
        let request_id = run.request_id.as_deref().filter(|id| run.kind == RunKind::Change && !id.is_empty());
        let Some(request_id) = request_id else { return Ok(()) };
        let store = &*self.context.store;
        let status = required::<Run>(ctx, store, &run.id).await?.value.status;
        ensure(!matches!(status, RunStatus::Queued | RunStatus::Running), Code::NotReady)?;
        let request = required::<WorkRequest>(ctx, store, request_id).await?.value;
        ensure(!wants_no_change(ctx, store, &request).await?, Code::Cancelled)?;
        if is_held(ctx, store, &request).await? { Err(RequestHeld.into()) } else { Ok(()) }
    }

    /// Follows an observed merge (see [`DeliveryObserver::merged`]); its failure changes nothing here.
    pub async fn follow_merge(&self, ctx: &Ctx, pull: &Entry<Pull>, is_first: bool) {
        if let Some(observer) = self.observer() {
            let _ = observer.merged(ctx, pull, is_first).await;
        }
    }

    /// Reports the run a committed delivery write ended, if any. Observation never changes the work it describes, not even
    /// by a panic.
    pub(crate) fn observe_end(&self, ended: Option<&Entry<Run>>) {
        if let (Some(observer), Some(run)) = (self.observer(), ended) {
            let _ = catch_unwind(AssertUnwindSafe(|| observer.run_ended(run)));
        }
    }

    pub(crate) fn observe_flaky_ci(&self, pull: &Entry<Pull>, added: usize) {
        if let Some(observer) = self.observer().filter(|_| added > 0) {
            observer.flaky_ci_added(pull, added);
        }
    }

    /// Removes the tier label of an earlier diff from the pull request (see [`DeliveryObserver::release_tier_label`]).
    pub(crate) async fn release_tier_label(&self, ctx: &Ctx, actor: &User, pull: &Entry<Pull>) {
        let labelled = self.observer().filter(|_| pull.object().truthy("tierLabel"));
        if let Some(observer) = labelled {
            let _ = observer.release_tier_label(ctx, actor, pull).await;
        }
    }
}
