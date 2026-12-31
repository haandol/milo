//! The Lambda functions of the control plane.
//!
//! Neither function's failure states more than its category: no provider message, ARN or request text reaches the function's
//! log or the state machine's history. Any failure still fails the invocation, so its caller tries it again.

use std::collections::HashSet;
use std::sync::Arc;

use async_trait::async_trait;
use base::{Result, bail};
use config::{Options, Platform};
use ctx::Ctx;
use domain::code_of;
use futures::FutureExt;
use lambda::Failure;
use logging::Log;
use persistence::Environment;
use ports::ConductorPort;
use runtime_client::{Announce, NotAnnounced, StepFunctionsConductors, change_announcer};
use services::Services;
use telemetry::Component;
use tokio::sync::OnceCell;

use crate::events::{is_announcement, scheduled_for};
use crate::pass::{Application, PassOptions, dispatch_pass};
use crate::recovery::recovered;
use crate::step::{StepLimits, conductor_step, record_conductor_end};
use crate::times::ANNOUNCE_WAIT;

/// Names the state machine whose executions are the conductors.
const STATE_MACHINE: &str = "MILO_CONDUCTOR_STATE_MACHINE_ARN";

/// What the dispatcher passes of a container run on.
pub struct Dispatcher {
    pub application: Application,
    pub conductors: Arc<dyn ConductorPort>,
    /// Starts a pass of its own for the control jobs that a scheduled pass leaves.
    pub announce: Announce,
}

impl Dispatcher {
    /// Assembles the dispatcher of the environment, which is the leased controller.
    async fn assemble(ctx: &Ctx, environment: &Environment) -> Result<Dispatcher> {
        let options = Options { is_controller: true, ..Options::new(Component::Dispatcher) };
        let platform = config::load(ctx, environment, options).await?;
        let (conductors, _) = conductors(ctx, environment, &platform).await?;
        let announce = announcer(&platform);
        let application = Application::new(platform.store, platform.services);
        Ok(Dispatcher { application, conductors, announce })
    }
}

/// What the conductor steps of a container run on.
pub struct Stepper {
    pub services: Arc<Services>,
    pub conductors: Arc<dyn ConductorPort>,
    pub state_machine_arn: String,
}

impl Stepper {
    /// Assembles the conductor steps of the environment, which each run's record fences.
    async fn assemble(ctx: &Ctx, environment: &Environment) -> Result<Stepper> {
        let platform = config::load(ctx, environment, Options::new(Component::ConductorStep)).await?;
        let (conductors, state_machine_arn) = conductors(ctx, environment, &platform).await?;
        Ok(Stepper { services: platform.services, conductors, state_machine_arn })
    }
}

/// The conductors of the platform and the ARN of their state machine. Without one the platform is closed again.
async fn conductors(
    ctx: &Ctx,
    environment: &Environment,
    platform: &Platform,
) -> Result<(Arc<dyn ConductorPort>, String)> {
    let Some(arn) = environment.get(STATE_MACHINE).filter(|arn| !arn.is_empty()) else {
        let _ = platform.close(ctx).await;
        bail!("the conductor state machine is not configured");
    };
    let conductors: Arc<dyn ConductorPort> = match platform.settings.aws() {
        Some(aws) => Arc::new(StepFunctionsConductors::new(&awsconf::with_attempts(aws, 2), arn)),
        None => Arc::new(LocalConductors),
    };
    Ok((conductors, arn.to_owned()))
}

/// The conductors of a local installation, which has no state machine: its resident worker follows the runs. A pass that
/// is run there for development fails only once it needs one.
struct LocalConductors;

#[async_trait]
impl ConductorPort for LocalConductors {
    async fn start(&self, _: &Ctx, _: &str, _: &str) -> Result<()> {
        bail!("a local installation has no conductors")
    }

    async fn live(&self, _: &Ctx) -> Result<Option<HashSet<String>>> {
        bail!("a local installation has no conductors")
    }
}

/// Announces a change once, on the default event bus, and waits for the bus for [`ANNOUNCE_WAIT`] at most.
fn announcer(platform: &Platform) -> Announce {
    let Some(aws) = platform.settings.aws() else {
        return Arc::new(|_: &Ctx| async { Err(NotAnnounced.into()) }.boxed());
    };
    let announce = change_announcer(&awsconf::with_attempts(aws, 1), &platform.services.context.namespace);
    Arc::new(move |ctx: &Ctx| {
        let (announce, ctx) = (announce.clone(), ctx.with_timeout(ANNOUNCE_WAIT));
        async move { announce(&ctx).await }.boxed()
    })
}

/// The scheduled dispatcher pass. A container keeps its dispatcher for later invocations; after a failed start the next
/// invocation starts again.
pub struct DispatcherFunction {
    environment: Environment,
    log: Log,
    dispatcher: OnceCell<Dispatcher>,
}

impl DispatcherFunction {
    pub fn new(environment: Environment, log: Log) -> DispatcherFunction {
        DispatcherFunction { environment, log, dispatcher: OnceCell::new() }
    }

    /// Runs one pass and answers how it ended. The event carries no authority: only the instant the schedule started it for
    /// is read, which times the pass.
    pub async fn answer(&self, ctx: &Ctx, event: &[u8]) -> Result<String, Failure> {
        let answering = async {
            let start = || Dispatcher::assemble(ctx, &self.environment);
            let dispatcher = self.dispatcher.get_or_try_init(start).await?;
            let options = PassOptions {
                scheduled_at: scheduled_for(event),
                announce: Some(dispatcher.announce.clone()),
                ..PassOptions::default()
            };
            let conductors = dispatcher.conductors.clone();
            Ok(dispatch_pass(ctx, &dispatcher.application, conductors, options).await?.to_json())
        };
        answered("dispatch", &self.log, answering).await
    }
}

/// One step of a run's conductor, and the notifications that are served at once, which the dispatcher's one pass at a time
/// would hold back.
pub struct ConductorFunction {
    environment: Environment,
    log: Log,
    stepper: OnceCell<Stepper>,
    dispatcher: OnceCell<Dispatcher>,
}

impl ConductorFunction {
    pub fn new(environment: Environment, log: Log) -> ConductorFunction {
        ConductorFunction { environment, log, stepper: OnceCell::new(), dispatcher: OnceCell::new() }
    }

    /// The function of a container that started already.
    #[doc(hidden)]
    pub fn started(stepper: Stepper, dispatcher: Dispatcher, log: Log) -> ConductorFunction {
        ConductorFunction {
            environment: Environment::from_iter::<[(&str, &str); 0]>([]),
            log,
            stepper: OnceCell::from(stepper),
            dispatcher: OnceCell::from(dispatcher),
        }
    }

    /// Takes the step the event asks for and answers the state machine's next state. A change announcement, and the end of
    /// a conductor's execution once it is recorded, instead run a pass of one tick without project ticks, and it answers
    /// how that ended.
    pub async fn answer(&self, ctx: &Ctx, event: &[u8]) -> Result<String, Failure> {
        answered("advance", &self.log, self.advance(ctx, event)).await
    }

    async fn advance(&self, ctx: &Ctx, event: &[u8]) -> Result<String> {
        let stepper = self.stepper.get_or_try_init(|| Stepper::assemble(ctx, &self.environment)).await?;
        let services = &stepper.services;
        let ended = record_conductor_end(ctx, &services.runs, event, &stepper.state_machine_arn).await?;
        if ended.is_some() || is_announcement(event) {
            let start = || Dispatcher::assemble(ctx, &self.environment);
            let dispatcher = self.dispatcher.get_or_try_init(start).await?;
            let options = PassOptions { is_notified: true, ..PassOptions::default() };
            let conductors = dispatcher.conductors.clone();
            return Ok(dispatch_pass(ctx, &dispatcher.application, conductors, options).await?.to_json());
        }
        let (telemetry, conductors) = (&*services.factory_telemetry, &*stepper.conductors);
        let answer =
            conductor_step(ctx, &*services.runs, telemetry, conductors, event, StepLimits::default()).await?;
        Ok(answer.to_json())
    }
}

/// The answer of the function's `entry`; a failure, or a panic, is logged and answered as its category alone.
#[doc(hidden)]
pub async fn answered(
    entry: &str,
    log: &Log,
    answering: impl Future<Output = Result<String>>,
) -> Result<String, Failure> {
    recovered(answering).await.map_err(|error| {
        let code = code_of(&error).as_str();
        log.error("milo_control_step_failed", &[("entry", entry), ("code", code)]);
        Failure::new("ControlStepFailure", code)
    })
}
