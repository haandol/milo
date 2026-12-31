//! What every feature works through.

use std::sync::{Arc, Weak};

use base::{Result, system_now};
use connectors::source;
use ctx::Ctx;
use jsjson::{Object, Value};
use ports::Runner;
use rules::run_cost::Prices;
use rules::telemetry::AlarmMetrics;
use store::Guard;

use crate::contract_runner::ContractRunner;
use crate::operations_log::OperationsLogEntry;
use crate::run_ends::{RunEndStore, RunEnds};
use crate::settings::{
    DEFAULT_CONCURRENCY, DEFAULT_DAILY_TOKEN_LIMIT, DEFAULT_NAMESPACE, InvalidConcurrency, InvalidDailyTokenLimit,
    MAX_CONCURRENCY, MAX_DAILY_TOKEN_LIMIT,
};
use crate::source::ContextSource;
use crate::tick_snapshot::{self, SnapshotStore};
use crate::{RunEndObserver, StateStore, random_uuid};

/// Milliseconds since the epoch.
pub type Clock = Arc<dyn Fn() -> i64 + Send + Sync>;

/// Receives operational log entries.
pub type OperationsLog = Arc<dyn Fn(OperationsLogEntry) + Send + Sync>;

/// The part of a request's analysed scope that its decisions and work rest on, with the adopted model's relevant
/// meaning; None when the scope cannot be resolved. It gets the request and the ontology as stored. The requests
/// feature owns the rule.
pub type DecisionBasis = Arc<dyn Fn(&Object, Option<&Object>) -> Option<Value> + Send + Sync>;

/// What a [`Context`] is made of: `Dependencies { runner: Some(runner), ..Dependencies::new(store) }`.
#[derive(Clone)]
pub struct Dependencies {
    pub store: Arc<dyn StateStore>,
    pub source: Option<Arc<dyn source::Port>>,
    pub events: Option<Arc<dyn events::Port>>,
    pub runner: Option<Arc<dyn Runner>>,
    /// The browser origins the API accepts.
    pub origins: Vec<String>,
    pub clock: Clock,
    /// Checks a worker's lease authority at each admission; the API's contexts have none.
    pub control_guard: Option<Guard>,
    /// The operator telemetry; the disabled one leaves dashboard metrics unknown.
    pub telemetry: Arc<dyn telemetry::Port>,
    /// Where the metrics of the installation's own alarms go; the default records none.
    pub alarm_metrics: AlarmMetrics,
    /// The installation-wide concurrent work the operator chose, 1 to [`MAX_CONCURRENCY`].
    pub concurrency: usize,
    /// None drops the operational log.
    pub operations_log: Option<OperationsLog>,
    /// Without it a request's basis is not ready.
    pub decision_basis: Option<DecisionBasis>,
    /// The project the operator named for the factory canary; None leaves the canary off.
    pub canary_project: Option<String>,
    /// The prices a run's cost is estimated with when it ends; while any is unset no amount is estimated.
    pub prices: Prices,
    /// The installation's rolling token cap the operator chose, an integer from 1 to [`MAX_DAILY_TOKEN_LIMIT`].
    pub daily_token_limit: f64,
    /// The installation's namespace, which its own resources' names begin with; empty is [`DEFAULT_NAMESPACE`].
    pub namespace: String,
}

impl Dependencies {
    /// A context of this store with the system clock, the product defaults, and nothing optional.
    pub fn new(store: Arc<dyn StateStore>) -> Dependencies {
        Dependencies {
            store,
            source: None,
            events: None,
            runner: None,
            origins: Vec::new(),
            clock: Arc::new(system_now),
            control_guard: None,
            telemetry: Arc::new(telemetry::Disabled),
            alarm_metrics: AlarmMetrics::default(),
            concurrency: DEFAULT_CONCURRENCY,
            operations_log: None,
            decision_basis: None,
            canary_project: None,
            prices: Prices::default(),
            daily_token_limit: DEFAULT_DAILY_TOKEN_LIMIT,
            namespace: DEFAULT_NAMESPACE.to_owned(),
        }
    }
}

/// What every API feature works through: the canonical store, the source, tracker and runner ports, the clock, telemetry
/// and the operational log, and the authority checks. Roles are read from current state at each admission; a frozen job
/// never carries authority.
pub struct Context {
    /// The canonical store: its lists come from the tick's snapshot while one runs (see [`Context::reading`]), and the
    /// write that ends a run freezes its cost estimate (see [`RunEndObserver`]).
    pub store: Arc<dyn StateStore>,
    /// The source connector: what it answers is checked against the owning project's credentials before it is kept or
    /// dispatched, and its reads of pull requests judge exactly the project's current required external CI.
    pub source: Option<Arc<dyn source::Port>>,
    pub events: Option<Arc<dyn events::Port>>,
    /// The runner of isolated work, which is sent only what the runtime contract defines of each input.
    pub runner: Option<Arc<dyn Runner>>,
    pub origins: Vec<String>,
    pub telemetry: Arc<dyn telemetry::Port>,
    pub alarm_metrics: AlarmMetrics,
    /// The installation-wide concurrent work.
    pub concurrency: usize,
    /// The factory canary's project; None while the canary is off.
    pub canary_project: Option<String>,
    /// What the write that ends a run estimates its cost at.
    pub prices: Prices,
    /// While the installation's runs recorded this many tokens within
    /// [`DAILY_TOKEN_WINDOW_MS`](crate::DAILY_TOKEN_WINDOW_MS), no new work is assigned.
    pub daily_token_limit: f64,
    /// The installation's own alarms are named `<namespace>-…`.
    pub namespace: String,
    pub(crate) clock: Clock,
    pub(crate) control_guard: Option<Guard>,
    pub(crate) operations_log: Option<OperationsLog>,
    pub(crate) decision_basis: Option<DecisionBasis>,
    run_ends: Arc<RunEnds>,
}

impl Context {
    /// Refuses a concurrency and a daily token limit outside their bounds.
    pub fn new(dependencies: Dependencies) -> Result<Context> {
        let Dependencies { concurrency, daily_token_limit, .. } = dependencies;
        if !(1..=MAX_CONCURRENCY).contains(&concurrency) {
            Err(InvalidConcurrency)?;
        }
        if !(1.0..=MAX_DAILY_TOKEN_LIMIT).contains(&daily_token_limit) || daily_token_limit.fract() != 0.0 {
            Err(InvalidDailyTokenLimit)?;
        }
        let run_ends = Arc::new(RunEnds::new(dependencies.prices, dependencies.clock.clone()));
        let snapshots = Arc::new(SnapshotStore(dependencies.store));
        let store: Arc<dyn StateStore> = Arc::new(RunEndStore { store: snapshots, run_ends: run_ends.clone() });
        let source = dependencies
            .source
            .map(|port| -> Arc<dyn source::Port> { Arc::new(ContextSource { port, store: store.clone() }) });
        let runner = dependencies.runner.map(|runner| -> Arc<dyn Runner> { Arc::new(ContractRunner(runner)) });
        let named = !dependencies.namespace.is_empty();
        Ok(Context {
            store,
            source,
            events: dependencies.events,
            runner,
            origins: dependencies.origins,
            telemetry: dependencies.telemetry,
            alarm_metrics: dependencies.alarm_metrics,
            concurrency,
            canary_project: dependencies.canary_project.filter(|project| !project.is_empty()),
            prices: dependencies.prices,
            daily_token_limit,
            namespace: if named { dependencies.namespace } else { DEFAULT_NAMESPACE.to_owned() },
            clock: dependencies.clock,
            control_guard: dependencies.control_guard,
            operations_log: dependencies.operations_log,
            decision_basis: dependencies.decision_basis,
            run_ends,
        })
    }

    /// The time now, in milliseconds since the epoch.
    pub fn now(&self) -> i64 {
        (self.clock)()
    }

    /// A new record's identity in the project, created and updated now.
    pub fn entity(&self, project_id: &str, id: impl Into<String>) -> Entity {
        Entity {
            id: id.into(),
            project_id: project_id.to_owned(),
            revision: 0,
            created_at: self.now(),
            updated_at: self.now(),
        }
    }

    /// The [`entity`](Self::entity) with a new UUID.
    pub fn new_entity(&self, project_id: &str) -> Result<Entity> {
        Ok(self.entity(project_id, random_uuid()?))
    }

    /// Runs work, a dispatcher tick, on one read of the canonical work list
    /// (see [`is_work_list_kind`](crate::is_work_list_kind)): what it lists through the context's store is read once, and
    /// again only after it wrote that kind. Transactions still read and check the store itself, and so does work the
    /// tick started that goes on after it.
    pub async fn reading<Fut: Future>(&self, ctx: &Ctx, work: impl FnOnce(Ctx) -> Fut) -> Fut::Output {
        tick_snapshot::reading(ctx, work).await
    }

    /// Reports each run a write through the context's store ended from now on to this observer, in place of an earlier
    /// one. The context does not keep it alive: whoever connects the services holds it.
    pub fn observe_run_ends(&self, observer: Weak<dyn RunEndObserver>) {
        self.run_ends.set_observer(observer);
    }
}

/// The identity and timestamps every record starts with.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Entity {
    pub id: String,
    pub project_id: String,
    pub revision: i64,
    pub created_at: i64,
    pub updated_at: i64,
}

impl Entity {
    /// The first members of a record: id, projectId, revision, createdAt, updatedAt.
    pub fn object(&self) -> Object {
        Object::new()
            .with("id", &self.id)
            .with("projectId", &self.project_id)
            .with("revision", self.revision)
            .with("createdAt", self.created_at)
            .with("updatedAt", self.updated_at)
    }
}
