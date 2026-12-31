//! The API of the fixture over its substitutes.

use std::sync::Arc;
use std::sync::atomic::{AtomicI64, Ordering};
use std::time::Duration;

use access::auth::INSTALLATION;
use base::{Result, system_now};
use connectors::providerhttp::Client;
use ctx::Ctx;
use events::Connector;
use httpapp::App;
use jsjson::obj;
use persistence::{Environment, repository_root};
use platform::{Clock, Dependencies, OperationsLog};
use rules::run_cost::Prices;
use services::{Services, new_context};
use store::{Kind, Store, atomic};
use tokio::net::TcpListener;
use tokio::sync::Mutex;

use crate::candidates::Candidates;
use crate::identity::identity;
use crate::runner::FixtureRunner;
use crate::source::Source;

/// The installation operator's token.
pub const ADMIN_TOKEN: &str = "test-admin-token";

/// The provider origins a project may connect to.
const ORIGINS: [&str; 3] =
    ["https://api.github.com", "https://codecommit.ap-northeast-1.amazonaws.com", "https://api.linear.app"];

/// How often admission and a pass of the control loop run.
const PASS_EVERY: Duration = Duration::from_secs(1);

/// How long a fixture that was asked to stop waits for its work.
const CLOSE_WAIT: Duration = Duration::from_secs(10);

/// The prices of the fixture's installation, high enough that the few tokens and milliseconds of its runner show as an
/// estimate. No installation has them by default.
const PRICES: Prices = Prices {
    input_per_million: Some(1000.0),
    cached_input_per_million: Some(100.0),
    output_per_million: Some(2000.0),
    runtime_per_hour: Some(3600.0),
};

/// Milo's time: the system's, moved on by what a test let pass.
#[derive(Clone, Default)]
pub struct Time(Arc<AtomicI64>);

impl Time {
    pub fn pass(&self, ms: i64) {
        self.0.fetch_add(ms, Ordering::Relaxed);
    }

    pub fn clock(&self) -> Clock {
        let moved = self.0.clone();
        Arc::new(move || system_now().wrapping_add(moved.load(Ordering::Relaxed)))
    }
}

/// What a fixture is made of before its services are.
pub struct Parts {
    pub store: Arc<Store>,
    pub time: Time,
    pub source: Arc<Source>,
    pub candidates: Arc<Candidates>,
    /// The trackers Milo ships, for what they can do.
    pub trackers: Arc<Connector>,
}

impl Parts {
    /// The parts over the store, with its users: the operator `admin` and the members `viewer`, `contributor` and
    /// `outsider`.
    pub async fn new(ctx: &Ctx, store: Arc<Store>, source: Source) -> Result<Parts> {
        let network = Arc::new(httpc::HttpClient::new(httpc::Options { environment_proxies: false, gzip: false }));
        let trackers = trackers::connector(Arc::new(Client::new(network, vec![ORIGINS[0].to_owned()], false)))?;
        record_user(ctx, &store, "admin", "Test operator", true, ADMIN_TOKEN).await?;
        for id in ["viewer", "contributor", "outsider"] {
            add_member(ctx, &store, id).await?;
        }
        Ok(Parts {
            store,
            time: Time::default(),
            source: Arc::new(source),
            candidates: Arc::new(Candidates::read(&repository_root())?),
            trackers: Arc::new(trackers),
        })
    }
}

/// Records an enabled user who is no operator, signed in with the token `test-<id>-token`.
pub async fn add_member(ctx: &Ctx, store: &Store, id: &str) -> Result<()> {
    record_user(ctx, store, id, id, false, &format!("test-{id}-token")).await
}

/// Records the user with the token, unless there is one of this id.
async fn record_user(ctx: &Ctx, store: &Store, id: &str, name: &str, is_operator: bool, token: &str) -> Result<()> {
    let now = system_now();
    let user = &obj! {
        "id" => id, "projectId" => INSTALLATION, "revision" => 0, "createdAt" => now, "updatedAt" => now,
        "name" => name, "operator" => is_operator, "enabled" => true,
    };
    let recording = atomic(store, ctx, |ctx| async move {
        if store.get(&ctx, Kind::Users, id).await?.is_none() {
            store.put(&ctx, Kind::Users, user.to_json().into(), 0).await?;
            store.add_token(&ctx, token, id, None).await?;
        }
        Ok(())
    });
    recording.await
}

/// What stands outside the services of a fixture, besides its source provider.
pub struct Outside {
    pub events: Arc<dyn events::Port>,
    pub runner: Arc<dyn ports::Runner>,
    pub operations_log: Option<OperationsLog>,
}

/// The composed API of one fixture and what its controls arrange.
pub struct Fixture {
    pub store: Arc<Store>,
    pub time: Time,
    pub source: Arc<Source>,
    /// Set when the fixture serves tests; a delivery flow has the real Code Runtime.
    pub runner: Option<Arc<FixtureRunner>>,
    pub services: Arc<Services>,
    pub app: App,
    /// Held by each pass and each control, so that no pass acts on what a control is arranging, and none that began before
    /// undoes it.
    pub passing: Mutex<()>,
}

impl Fixture {
    /// Composes the API that its clients reach at `origin`, with the sign-in the environment gives, and recovers its runs.
    pub async fn new(
        ctx: &Ctx,
        parts: Parts,
        outside: Outside,
        runner: Option<Arc<FixtureRunner>>,
        origin: String,
        environment: &Environment,
    ) -> Result<Fixture> {
        let Parts { store, time, source, .. } = parts;
        let clock = time.clock();
        let context = new_context(Dependencies {
            source: Some(source.clone()),
            events: Some(outside.events),
            runner: Some(outside.runner),
            origins: ORIGINS.map(str::to_owned).to_vec(),
            clock: clock.clone(),
            operations_log: outside.operations_log,
            prices: PRICES,
            ..Dependencies::new(store.clone())
        })?;
        let services = Arc::new(Services::new(context));
        let pool = environment.get("MILO_FIXTURE_COGNITO").filter(|pool| !pool.is_empty());
        let identity = pool.map(|pool| identity(pool, store.clone(), clock.clone())).transpose()?;
        let options = application::Options {
            http: httpapp::Options {
                web_origins: vec![origin],
                api_not_found: true,
                now: clock.clone(),
                ..httpapp::Options::default()
            },
            access: access::Options { identity, now: clock, ..access::Options::new(store.clone()) },
            defers_long_work: false,
        };
        let (app, _) = application::new(options, services.clone());
        services.runs.recover(ctx).await?;
        Ok(Fixture { store, time, source, runner, services, app, passing: Mutex::default() })
    }

    /// Serves the API and the controls on the listener, with a pass every second, until `ctx` ends. Then it stops its work.
    pub async fn serve(self: Arc<Self>, ctx: &Ctx, listener: TcpListener) {
        let passes = tokio::spawn({
            let (fixture, ctx) = (self.clone(), ctx.clone());
            async move {
                while ctx.sleep(PASS_EVERY).await.is_ok() {
                    fixture.pass(&ctx, 0).await;
                }
            }
        });
        let stop = async {
            ctx.done().await;
        };
        httpapp::local::serve(listener, self.clone(), stop).await;
        // The process, or a flow's end, does not wait longer for work that does not stop.
        let closing = Ctx::background().with_timeout(CLOSE_WAIT);
        let _ = closing.run(passes).await;
        let _ = closing.run(self.services.close(&closing)).await;
    }

    /// Lets time pass, then admits queued work and runs a pass of the control loop. The next pass makes up for what one
    /// that fails left.
    pub async fn pass(&self, ctx: &Ctx, ms: i64) {
        let _passing = self.passing.lock().await;
        self.time.pass(ms);
        let _ = self.services.tick(ctx).await;
    }
}
