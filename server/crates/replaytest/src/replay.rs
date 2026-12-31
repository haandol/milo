//! Recorded calls made again.

use std::panic::resume_unwind;
use std::sync::{Arc, Mutex, PoisonError};
use std::thread;

use base::{Error, Result};
use domain::Failure;
use jsjson::Value;
use platform::Dependencies;
use storetest::Table;
use tokio::runtime::Handle;

use crate::{Case, Fixture, RenamedIds, World};

/// How many calls are made at once at most, each thread's on a table of its own.
const THREADS: usize = 8;

/// The stack of such a thread. A suite's `call` holds the futures of every operation of its service, and unoptimized
/// code moves them over the stack.
const STACK: usize = 8 << 20;

/// What a call answered.
pub enum Answer {
    /// The answer is compared with the recorded one.
    Given(Value),
    /// The call compared its answer itself, or its answer says nothing.
    Compared,
}

impl Answer {
    pub fn given(value: impl Into<Value>) -> Answer {
        Answer::Given(value.into())
    }
}

/// Makes every recorded call that `keep` selects again through `call`, and answers what came out differently, each text
/// beginning with its test and call: the failure, the answer, the records, the audit entries, the hooks noted in
/// [`World::hooks`] or the questions to the source provider.
///
/// Each call starts from its own recorded records. The calls are spread over threads of their own, so `call` need not be
/// `Send`; the test's runtime, a multi-threaded one, runs what they spawn. `configure` is that of [`World::start`].
/// Without a local DynamoDB nothing is made and no difference found. It panics when no call is selected.
pub async fn replay(
    fixture: &Fixture,
    keep: impl Fn(&Case) -> bool,
    configure: impl Fn(Dependencies) -> Dependencies + Sync,
    call: impl AsyncFn(&Case, &World) -> Result<Answer> + Sync,
) -> Vec<String> {
    let cases = fixture.cases.iter().filter(|case| keep(case)).collect();
    on_threads(cases, async |table, case: &Case| {
        let world = World::on(table, fixture, case, &configure).await;
        differences_of(fixture, case, &world, &call).await
    })
    .await
}

/// Does `work` for every one of `cases` and answers what each found, in their order, for a suite that compares more than
/// [`replay`]. They are spread over threads that have a table each, which [`World::on`] fills; without a local DynamoDB
/// none is done.
pub async fn on_threads<C: Send>(
    cases: Vec<C>,
    work: impl AsyncFn(Arc<Table>, C) -> Vec<String> + Sync,
) -> Vec<String> {
    assert!(!cases.is_empty(), "no recorded call is selected");
    let threads = THREADS.min(cases.len());
    let waiting = Mutex::new(cases.into_iter().enumerate());
    let next = || waiting.lock().unwrap_or_else(PoisonError::into_inner).next();
    let work = async || {
        let mut found = Vec::new();
        let Some(table) = Table::create().await.map(Arc::new) else { return found };
        while let Some((at, case)) = next() {
            found.push((at, work(table.clone(), case).await));
        }
        found
    };
    let runtime = Handle::current();
    let mut found: Vec<(usize, Vec<String>)> = thread::scope(|scope| {
        let start = |_| {
            let thread = thread::Builder::new().stack_size(STACK);
            thread.spawn_scoped(scope, || runtime.block_on(work())).expect("a thread")
        };
        let threads: Vec<_> = (0..threads).map(start).collect();
        let found = threads.into_iter().map(|thread| thread.join().unwrap_or_else(|panic| resume_unwind(panic)));
        found.flatten().collect()
    });
    found.sort_by_key(|(at, _)| *at);
    found.into_iter().flat_map(|(_, differences)| differences).collect()
}

async fn differences_of(
    fixture: &Fixture,
    case: &Case,
    world: &World,
    call: impl AsyncFn(&Case, &World) -> Result<Answer>,
) -> Vec<String> {
    let result = call(case, world).await;
    let before = fixture.records(case.before);
    let recorded = fixture.records(case.after);
    let after = world.records(&fixture.kinds).await;
    let ids = RenamedIds::between(&fixture.kinds, &before, &after, &recorded);
    let applied = |texts: Vec<String>| texts.iter().map(|text| ids.applied(text)).collect::<Vec<String>>();

    let mut differences = world.source.differences();
    differences.extend(after.renamed(&ids).differences(&recorded, &fixture.kinds));
    let mut differ = |what: &str, got: &str, wanted: &str| {
        if got != wanted {
            differences.push(format!("{what}:\n got {got}\nwant {wanted}"));
        }
    };
    differ("outcome", &outcome(case, &result), case.failure.as_deref().unwrap_or("an answer"));
    if let (Ok(Answer::Given(answer)), None) = (&result, &case.failure) {
        let answer = if answer.is_undefined() { &Value::Null } else { answer };
        differ("answer", &ids.applied(&answer.to_json()), &case.result.to_json());
    }
    differ("hooks", &applied(world.hooks.all()).join("\n"), &case.hooks().join("\n"));
    if let Some(recorded) = case.audits() {
        let mut audits = applied(world.audits().await);
        audits.sort_unstable();
        differ("audit entries", &audits.join("\n"), &recorded.join("\n"));
    }
    differences.into_iter().map(|text| format!("{} / {}: {text}", case.test, case.call)).collect()
}

/// The outcome in the words of the recording. A recorded `thrown` is met by every failure.
fn outcome(case: &Case, result: &Result<Answer>) -> String {
    match result {
        Ok(_) => "an answer".to_owned(),
        Err(_) if case.failure.as_deref() == Some("thrown") => "thrown".to_owned(),
        Err(error) => failure(error),
    }
}

/// The code of a public failure, and the text of any other error.
pub fn failure(error: &Error) -> String {
    error.find::<Failure>().map_or_else(|| format!("thrown: {error}"), |failure| failure.code.to_string())
}
