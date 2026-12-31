//! The publication of a request's change run.

use std::sync::Arc;

use base::Result;
use connectors::source::CommitLimitExceeded;
use cstore::{Pull, Role, Run, RunKind, RunStatus, User, WorkRequest};
use ctx::Ctx;
use domain::{COMMIT_LIMIT_REASON, Code, ensure, run_ended};
use jsjson::Value;
use records::{Entry, put, required};
use review_domain::business_verification_passed;
use store::atomic;

use crate::delivery::Delivery;
use crate::flights::Flight;
use crate::publication::Publication;
use crate::publication_body::{publication_body, publication_title, with_template_error};

impl Delivery {
    /// Publishes a completed code change, or settles its earlier publication. Concurrent calls for one run share a single
    /// publication, which goes on to its end when a caller goes away.
    ///
    /// Settling an earlier submission skips the authority check on purpose: it only reads the provider and records the
    /// remote result, so a revoked user, a paused project or a moved basis can still learn what an admitted write did, while
    /// every new write is checked again immediately before sending. A result recorded already is only read back, changing
    /// nothing Milo established for it. A call that found such a submission stays a read: if an administrator settles that
    /// submission as not applied meanwhile, it answers `conflict` and sends nothing, and the next call publishes after every
    /// check.
    pub async fn publish_run(
        self: &Arc<Self>,
        ctx: &Ctx,
        actor: &User,
        project_id: &str,
        run_id: &str,
    ) -> Result<Entry<Pull>> {
        self.fly(ctx, Flight::Publication, actor, project_id, run_id).await
    }

    /// Reads a change run's earlier publication back by its receipts alone, as the control pass does for each publication
    /// whose answer was lost: whoever reads, nothing is ever admitted or sent.
    ///
    /// A run without a publication that may have reached the provider, such as one an administrator settled as not applied
    /// after the pass listed it, answers `outcome_unknown`, and so does a read that cannot establish the outcome; a
    /// settlement that lands while the read is under way answers `conflict`. Either leaves the receipt and the run as they
    /// are, for an explicit publication by a member with current authority over the request. A read joins a publication of
    /// the run already in progress here; a publication never joins a read.
    pub async fn settle_run(
        self: &Arc<Self>,
        ctx: &Ctx,
        actor: &User,
        project_id: &str,
        run_id: &str,
    ) -> Result<Entry<Pull>> {
        self.fly(ctx, Flight::ReadBack, actor, project_id, run_id).await
    }

    async fn fly(
        self: &Arc<Self>,
        ctx: &Ctx,
        flight: Flight,
        actor: &User,
        project_id: &str,
        run_id: &str,
    ) -> Result<Entry<Pull>> {
        self.context.project(ctx, &actor.id, project_id, Role::Viewer).await?;
        let run = required::<Run>(ctx, &*self.context.store, run_id).await?.value;
        ensure(run.project_id == project_id, Code::NotFound)?;
        let landing = self.flights.join(ctx, flight, run_id, |ctx| {
            let (delivery, actor, project_id, run_id) =
                (self.clone(), actor.clone(), project_id.to_owned(), run_id.to_owned());
            async move { delivery.deliver_run(&ctx, flight, &actor, &project_id, &run_id).await }
        });
        landing.await
    }

    /// Publishes the change run, or reads its earlier submission back; a read-back never admits a new write.
    async fn deliver_run(
        &self,
        ctx: &Ctx,
        flight: Flight,
        actor: &User,
        project_id: &str,
        run_id: &str,
    ) -> Result<Entry<Pull>> {
        let store = &*self.context.store;
        let run = &required::<Run>(ctx, store, run_id).await?;
        let value = &run.value;
        ensure(value.project_id == project_id && value.kind == RunKind::Change, Code::NotFound)?;
        let is_submitted = !self.submissions(ctx, project_id, run_id).await?.is_empty();
        if !is_submitted {
            // A read with nothing left to read back never becomes a publication.
            ensure(flight == Flight::Publication, Code::OutcomeUnknown)?;
            self.guard(ctx, actor, value, true).await?;
            self.assert_may_begin(ctx, value).await?;
        }
        let may_deliver = match value.status {
            RunStatus::Completed | RunStatus::Failed | RunStatus::AwaitingExternal => true,
            RunStatus::Cancelled | RunStatus::Unknown => is_submitted,
            RunStatus::Queued | RunStatus::Running | RunStatus::AwaitingUser => false,
        };
        ensure(may_deliver && !value.changes.is_empty(), Code::NotReady)?;
        // An improvement batch belongs to no request and is published by its own rules.
        let request_id = value.request_id.as_deref().ok_or(Code::NotFound)?;
        let request = required::<WorkRequest>(ctx, store, request_id).await?.value;
        let publication = Publication {
            run,
            changes: run.object().array("changes").unwrap_or_default(),
            title: &publication_title(&request.title, value),
            body: &publication_body(&request, value, None),
            // A bootstrap change is never ordinary: business verification passes only with registered checks.
            draft: !business_verification_passed(run.object()),
            logical_key: &value.logical_key,
            commit_label: None,
            settle_only: flight == Flight::ReadBack,
        };
        let delivered = self.publish(ctx, actor, &publication).await;
        if let Err(error) = &delivered
            && error.has::<CommitLimitExceeded>()
        {
            self.refuse_over_limits(ctx, run_id).await?;
        }
        delivered
    }

    /// Ends a change run whose publication the provider's commit limits refused: nothing was written, so the run does not
    /// wait for an outcome. It fails with the reason, keeping its changes and any pull request an earlier publication made,
    /// and a later publication of the logical change is admitted as before.
    async fn refuse_over_limits(&self, ctx: &Ctx, run_id: &str) -> Result<()> {
        let store = &*self.context.store;
        let transaction = atomic(store, ctx, |ctx| async move {
            let run = required::<Run>(&ctx, store, run_id).await?;
            if run.value.cancel_requested || run.value.status == RunStatus::Cancelled {
                return Ok(None);
            }
            let next = run
                .object()
                .clone()
                .with("status", RunStatus::Failed.as_str())
                .with("stage", "publication_refused")
                .with("reason", Value::or_null(with_template_error(&run.value, Some(COMMIT_LIMIT_REASON))))
                .with("updatedAt", self.context.now());
            let failed = put::<Run>(&ctx, store, next, run.value.revision).await?;
            Ok((!run_ended(run.value.status)).then_some(failed))
        });
        self.observe_end(transaction.await?.as_ref());
        Ok(())
    }
}
