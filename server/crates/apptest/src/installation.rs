use std::sync::Arc;

use access::Access;
use access::auth::{INSTALLATION, Identity};
use connectors::source;
use cstore::{User, decode};
use ctx::Ctx;
use httpapp::{App, Wake};
use jsjson::{Object, arr, obj};
use platform::{Clock, Dependencies};
use replaytest::Time;
use services::{Services, new_context};
use store::{Kind, Store, atomic};
use storetest::Table;

use crate::{ADMIN_TOKEN, Call, Reply, Repositories, post, token};

/// When the tests happen, in milliseconds since the epoch, unless the setup names another time.
pub const NOW: i64 = 1_800_000_000_000;

/// The browser origin that the application accepts.
pub const WEB_ORIGIN: &str = "http://127.0.0.1:4312";

/// How an installation differs from the usual one.
pub struct Setup {
    pub now: i64,
    /// Leaves long work to the worker (see [`application::Options::defers_long_work`]).
    pub defers_long_work: bool,
    pub web_origins: Vec<String>,
    /// The provider origins a project may connect to.
    pub origins: Vec<String>,
    pub concurrency: usize,
    /// Makes the sign-in with Cognito over the installation's store and clock; without it people sign in with a local
    /// token.
    pub identity: Option<MakeIdentity>,
    pub source: Arc<dyn source::Port>,
    pub events: Option<Arc<dyn events::Port>>,
    pub runner: Option<Arc<dyn ports::Runner>>,
    pub wake: Option<Wake>,
}

type MakeIdentity = Box<dyn FnOnce(Arc<Store>, Clock) -> Identity + Send>;

impl Default for Setup {
    fn default() -> Setup {
        let origins = ["https://api.github.com", "https://codecommit.ap-northeast-1.amazonaws.com"];
        Setup {
            now: NOW,
            defers_long_work: false,
            web_origins: vec![WEB_ORIGIN.to_owned()],
            origins: origins.map(str::to_owned).to_vec(),
            concurrency: 2,
            identity: None,
            source: Arc::new(Repositories::default()),
            events: None,
            runner: None,
            wake: None,
        }
    }
}

/// The composed application over a table, with its time standing still until a test moves it.
pub struct Installation {
    pub table: Arc<Table>,
    pub ctx: Ctx,
    /// The store itself; the services use the context's, which wraps it.
    pub store: Arc<Store>,
    pub services: Arc<Services>,
    pub app: App,
    pub access: Arc<Access>,
    pub time: Time,
}

impl Installation {
    /// An installation on a table of the test's own, whose only record is its operator: the user `admin`, who is signed in
    /// with [`ADMIN_TOKEN`]. None skips the test.
    pub async fn new(setup: Setup) -> Option<Installation> {
        let table = Arc::new(Table::create().await?);
        let installation = Installation::on(table, setup);
        installation.add_user("admin", "Test operator", true, ADMIN_TOKEN).await;
        Some(installation)
    }

    /// The application over what this table holds.
    pub fn on(table: Arc<Table>, setup: Setup) -> Installation {
        let store = apitest::store(&table);
        let time = Time::new(setup.now);
        let clock: Clock = Arc::new({
            let time = time.clone();
            move || time.now()
        });
        let context = new_context(Dependencies {
            source: Some(setup.source),
            events: setup.events,
            runner: setup.runner,
            origins: setup.origins,
            concurrency: setup.concurrency,
            clock: clock.clone(),
            ..Dependencies::new(store.clone())
        });
        let services = Arc::new(Services::new(context.expect("the context of an installation")));
        let identity = setup.identity.map(|make| make(store.clone(), clock.clone()));
        let options = application::Options {
            http: httpapp::Options {
                web_origins: setup.web_origins,
                wake: setup.wake,
                now: clock.clone(),
                ..httpapp::Options::default()
            },
            access: access::Options { identity, now: clock, ..access::Options::new(store.clone()) },
            defers_long_work: setup.defers_long_work,
        };
        let (app, access) = application::new(options, services.clone());
        Installation { table, ctx: Ctx::background(), store, services, app, access, time }
    }

    pub async fn send(&self, call: Call) -> Reply {
        Reply(self.app.serve(&self.ctx, call.request()).await)
    }

    /// Records an enabled user of this id who is no operator and is signed in with [`token`].
    pub async fn user(&self, id: &str) -> User {
        self.add_user(id, id, false, &token(id)).await
    }

    async fn add_user(&self, id: &str, name: &str, is_operator: bool, token: &str) -> User {
        let now = self.time.now();
        let user = obj! {
            "id" => id, "projectId" => INSTALLATION, "revision" => 0, "createdAt" => now, "updatedAt" => now,
            "name" => name, "operator" => is_operator, "enabled" => true,
        };
        let user = self.put(Kind::Users, user).await;
        let added =
            atomic(&*self.store, &self.ctx, |ctx| async move { self.store.add_token(&ctx, token, id, None).await });
        added.await.expect("the user's session");
        decode(user.to_json().as_bytes()).expect("a user")
    }

    /// The operator, who administers every project they create.
    pub async fn operator(&self) -> User {
        decode(self.record(Kind::Users, "admin").await.to_json().as_bytes()).expect("the operator")
    }

    /// Creates the project of [`project_input`] as the operator and answers it.
    pub async fn create_project(&self, name: &str, repository: &str) -> Object {
        self.send(post("/projects").json(project_input(name, repository))).await.expect(201, "").object()
    }

    /// The stored record, which must be there.
    pub async fn record(&self, kind: Kind, id: &str) -> Object {
        self.find(kind, id).await.unwrap_or_else(|| panic!("no {kind} {id}"))
    }

    pub async fn find(&self, kind: Kind, id: &str) -> Option<Object> {
        let stored = self.store.get(&self.ctx, kind, id).await.expect("the store's record");
        stored.map(|raw| raw.object().expect("a stored record"))
    }

    /// Every record of the kind.
    pub async fn list(&self, kind: Kind) -> Vec<Object> {
        let stored = self.store.list(&self.ctx, kind, None).await.expect("the store's records");
        stored.iter().map(|raw| raw.object().expect("a stored record")).collect()
    }

    /// Writes the record at the revision it has, 0 for a new one, and answers it as stored.
    pub async fn put(&self, kind: Kind, record: Object) -> Object {
        let revision = record.number("revision").expect("a revision") as i64;
        let record = &record;
        let written = atomic(&*self.store, &self.ctx, |ctx| async move {
            self.store.put(&ctx, kind, record.to_json().into(), revision).await
        });
        written.await.expect("the written record").object().expect("a stored record")
    }

    /// Everything the table holds, for a test that a refused request changed nothing.
    pub async fn everything(&self) -> String {
        self.table.everything().await
    }
}

/// A project of a GitHub repository whose required CI is its one check.
pub fn project_input(name: &str, repository: &str) -> Object {
    obj! {
        "name" => name, "provider" => "github", "origin" => "https://api.github.com", "repository" => repository,
        "branch" => "main", "token" => "fixture-source-secret",
        "checks" => arr![obj! { "name" => "test", "command" => arr!["node", "--test"] }],
        "requiredCi" => arr!["test"], "ontologyEnabled" => false,
    }
}
