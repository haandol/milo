//! Tier processing as one service, and what it asks of the services around it.

use std::sync::{Arc, OnceLock, Weak};

use async_trait::async_trait;
use base::{Error, Result};
use connectors::source::{Credential, Port};
use cstore::{Project, Pull, User};
use ctx::Ctx;
use delivery::{Delivery, TicketWaits};
use domain::{Code, Failure};
use landing::{Landing, PullTasks};
use platform::{Context, source_credential};
use ports::ModelCallRound;
use pull_tasks::PullTaskQueue;
use records::Entry;

use crate::inputs::ReviewInputs;

/// What tier processing asks of delivery.
#[async_trait]
pub trait Deliveries: Send + Sync {
    /// Reads the pull request from the provider under the actor's authority and records what it found.
    async fn refresh(&self, ctx: &Ctx, actor: &User, project_id: &str, id: &str) -> Result<Entry<Pull>>;

    /// Follows an observed merge; `is_first` only for the observation that recorded it.
    async fn follow_merge(&self, ctx: &Ctx, pull: &Entry<Pull>, is_first: bool);
}

#[async_trait]
impl Deliveries for Delivery {
    async fn refresh(&self, ctx: &Ctx, actor: &User, project_id: &str, id: &str) -> Result<Entry<Pull>> {
        Delivery::refresh(self, ctx, actor, project_id, id).await
    }

    async fn follow_merge(&self, ctx: &Ctx, pull: &Entry<Pull>, is_first: bool) {
        Delivery::follow_merge(self, ctx, pull, is_first).await;
    }
}

/// The rubric revision a validation round belongs to.
#[derive(Clone, Debug, PartialEq)]
pub struct PolicyRef {
    pub id: String,
    pub project_id: String,
    pub revision: f64,
}

/// Follows the validations of rubrics, for the agent trace. It observes only: its failure changes nothing.
#[async_trait]
pub trait ValidationObserver: Send + Sync {
    /// Receives each review round of a validation once its case's outcome is recorded, or once the validation ended without
    /// recording it.
    async fn validation_round(
        &self,
        ctx: &Ctx,
        policy: &PolicyRef,
        example_ids: &[String],
        round: &ModelCallRound,
    ) -> Result<()>;
}

/// Tier processing (see the crate's documentation). Its public methods are what the routes, the control service and
/// whoever connects the services call.
///
/// Every call that writes to the provider must be awaited to its end: one given up between a write and its record leaves
/// a receipt that only later reads, or an administrator, settle.
pub struct Automation {
    pub(crate) context: Arc<Context>,
    pub(crate) inputs: Arc<ReviewInputs>,
    pub(crate) delivery: Arc<dyn Deliveries>,
    pub(crate) tasks: Arc<dyn PullTaskQueue>,
    pub(crate) landing: Arc<Landing>,
    pub(crate) tickets: Arc<dyn TicketWaits>,
    /// Executes the pull request reviews and re-checks that the run scheduler admitted.
    pub pull_tasks: Arc<PullTasks>,
    validations: OnceLock<Weak<dyn ValidationObserver>>,
    #[cfg(test)]
    pub(crate) seams: crate::tests::Seams,
}

impl Automation {
    /// Tier processing that reads and follows pull requests through `delivery`, has its reviews and re-checks admitted by
    /// `tasks`, lands through `landing`, and knows from `tickets` which requests wait for theirs.
    pub fn new(
        context: Arc<Context>,
        delivery: Arc<dyn Deliveries>,
        tasks: Arc<dyn PullTaskQueue>,
        landing: Arc<Landing>,
        tickets: Arc<dyn TicketWaits>,
    ) -> Automation {
        let inputs = Arc::new(ReviewInputs { context: context.clone() });
        let pull_tasks = Arc::new(PullTasks::new(context.clone(), inputs.clone()));
        Automation {
            context,
            inputs,
            delivery,
            tasks,
            landing,
            tickets,
            pull_tasks,
            validations: OnceLock::new(),
            #[cfg(test)]
            seams: Default::default(),
        }
    }

    /// Tells the observer of every validation round from now on; only the first observer is kept. Tier processing does not
    /// keep it alive: whoever connects the services holds it.
    pub fn observe_validations(&self, observer: Weak<dyn ValidationObserver>) {
        self.validations.get_or_init(|| observer);
    }

    pub(crate) fn validation_observer(&self) -> Option<Arc<dyn ValidationObserver>> {
        self.validations.get()?.upgrade()
    }

    pub(crate) fn source(&self) -> Result<&dyn Port> {
        Ok(self.context.source.as_deref().ok_or(Code::NotReady)?)
    }

    /// The project's source credential.
    pub(crate) async fn credential(&self, ctx: &Ctx, project: &Project) -> Result<Credential> {
        let credential = self.context.store.secret(ctx, &project.id, &project.connection.credential_id).await?;
        Ok(source_credential(credential))
    }
}

/// The public category of a failure; None for one that has none.
pub(crate) fn code_of(error: &Error) -> Option<Code> {
    error.find::<Failure>().map(|failure| failure.code)
}
