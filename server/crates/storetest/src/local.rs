//! The local DynamoDB and how tests call it.

use std::env;
use std::io::Write;
use std::sync::{Arc, LazyLock};

use async_trait::async_trait;
use aws_credential_types::Credentials;
use base::Result;
use ctx::Ctx;
use table::{Action, Client, Database, DynamoDb, Item, Key, Page, Query, Update};
use tokio::runtime::Runtime;

/// Names another DynamoDB than the one below. A test then fails when it cannot be reached.
const ENDPOINT: &str = "MILO_TEST_DYNAMODB_ENDPOINT";
/// The test DynamoDB `bun run local:up` starts, which keeps its tables in memory.
const LOCAL_ENDPOINT: &str = "http://127.0.0.1:8007";

/// Over how many databases the tests' tables are spread. DynamoDB Local serves one database one request at a time, and
/// keeps each access key's tables in a database of its own, which costs it threads until it stops: a few let tests run
/// side by side without one for every table.
const DATABASES: usize = 8;

/// The clients of the local DynamoDB and the runtime their connections live on. A connection belongs to the runtime it
/// was opened on and each test has a runtime of its own, so the tests of a process share this one.
pub struct Local {
    runtime: Runtime,
    /// The clients of the databases that tables are created in.
    pub databases: Vec<Client>,
    /// The client of the database that [`table::local_client`] reaches.
    pub named: Client,
}

/// The local DynamoDB; None when it cannot be reached and no variable names it.
pub static LOCAL: LazyLock<Option<Local>> = LazyLock::new(|| {
    let given = given_endpoint();
    let endpoint = endpoint();
    let named = table::local_client(&endpoint, "us-east-1");
    let database = |number| {
        let credentials = Credentials::new(format!("test{number}"), "local", None, None, "milo-test");
        Client::from_conf(named.config().to_builder().credentials_provider(credentials).build())
    };
    let runtime = tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().build();
    let runtime = runtime.expect("a runtime for the local DynamoDB");
    let answer = block_on(&runtime, named.list_tables().limit(1).send());
    if let Err(error) = answer {
        assert!(given.is_none(), "the DynamoDB at {endpoint} cannot be reached: {error:?}");
        // Written past the test's captured output, so a skipped test is seen.
        let _ = writeln!(std::io::stderr(), "skipped: the local DynamoDB is not running (bun run local:up)");
        // Dropping it would wait for its threads, which the test's runtime forbids.
        runtime.shutdown_background();
        return None;
    }
    Some(Local { databases: (0..DATABASES).map(database).collect(), named, runtime })
});

/// The loopback test DynamoDB: the one `MILO_TEST_DYNAMODB_ENDPOINT` names, or the one `bun run local:up` starts.
pub fn endpoint() -> String {
    let endpoint = given_endpoint().unwrap_or_else(|| LOCAL_ENDPOINT.to_owned());
    assert!(is_loopback(&endpoint), "tests accept a loopback DynamoDB only");
    endpoint
}

fn given_endpoint() -> Option<String> {
    env::var(ENDPOINT).ok().filter(|value| !value.is_empty())
}

/// Whether the address is this machine's, so a test never creates and deletes tables in an account.
pub fn is_loopback(endpoint: &str) -> bool {
    let address = endpoint.parse::<http::Uri>();
    address.is_ok_and(|address| matches!(address.host(), Some("127.0.0.1" | "localhost" | "[::1]")))
}

/// Waits for the future on the runtime from a thread of its own, so also a thread that runs another runtime may call it.
fn block_on<T: Send>(runtime: &Runtime, future: impl Future<Output = T> + Send) -> T {
    let waiting = std::thread::scope(|scope| scope.spawn(|| runtime.block_on(future)).join());
    waiting.unwrap_or_else(|panic| std::panic::resume_unwind(panic))
}

impl Local {
    /// Waits for a call by holding the thread, as a drop must.
    pub fn wait<T: Send>(&self, call: impl Future<Output = T> + Send) -> T {
        block_on(&self.runtime, call)
    }

    /// Runs a call on the runtime the connections live on, waited for by a blocking task of the test's runtime. Tokio
    /// does not advance a paused clock while a blocking task runs, so a test may pause its clock and use the table:
    /// time stands still during a call and moves on, to the next moment somebody waits for, only when every call is
    /// answered and every task waits. `tokio::time::sleep(Duration::from_millis(1))` then ends exactly when all work
    /// is idle.
    pub async fn call<T: Send + 'static>(&'static self, call: impl Future<Output = T> + Send + 'static) -> T {
        match tokio::task::spawn_blocking(|| self.runtime.handle().block_on(call)).await {
            Ok(answer) => answer,
            Err(stopped) => match stopped.try_into_panic() {
                Ok(panic) => std::panic::resume_unwind(panic),
                Err(_) => std::future::pending().await,
            },
        }
    }
}

/// A table of the local DynamoDB for a store, each call made as [`Local::call`] does.
pub struct LocalTable {
    pub local: &'static Local,
    pub table: Arc<DynamoDb>,
}

impl LocalTable {
    /// Runs a call until it is answered or the context ends, by the test's clock.
    async fn call<T, F>(&self, ctx: &Ctx, call: impl FnOnce(Arc<DynamoDb>, Ctx) -> F) -> Result<T>
    where
        T: Send + 'static,
        F: Future<Output = Result<T>> + Send + 'static,
    {
        ctx.run(self.local.call(call(self.table.clone(), Ctx::background()))).await?
    }
}

#[async_trait]
impl Database for LocalTable {
    async fn get(&self, ctx: &Ctx, key: &Key) -> Result<Option<Item>> {
        let key = key.clone();
        self.call(ctx, |table, ctx| async move { table.get(&ctx, &key).await }).await
    }

    async fn query(&self, ctx: &Ctx, query: &Query) -> Result<Page> {
        let query = query.clone();
        self.call(ctx, |table, ctx| async move { table.query(&ctx, &query).await }).await
    }

    async fn update(&self, ctx: &Ctx, update: Update) -> Result<()> {
        self.call(ctx, |table, ctx| async move { table.update(&ctx, update).await }).await
    }

    async fn transact(&self, ctx: &Ctx, actions: Vec<Action>) -> Result<()> {
        self.call(ctx, |table, ctx| async move { table.transact(&ctx, actions).await }).await
    }
}
