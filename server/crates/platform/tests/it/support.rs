//! A canonical store in memory, and the recordings of `testdata/`.

use std::collections::{BTreeMap, HashMap};
use std::sync::{Arc, Mutex, MutexGuard};

use async_trait::async_trait;
use base::Result;
use cstore::Document;
use ctx::Ctx;
use domain::{Code, Failure, fail};
use jsjson::{Object, Raw, Value};
use platform::{Context, Dependencies, StateStore};
use store::{Boxed, Credential, Kind, Redactor, Transactions};

/// The secret of the recordings' project.
pub const SECRET: &str = "sk-live-123";

/// A recording: what the platform answered for fixed inputs, with the mark its redaction wrote as the store writes it.
pub fn recorded(name: &str) -> Value {
    let path = format!("{}/testdata/{name}", env!("CARGO_MANIFEST_DIR"));
    let text = std::fs::read_to_string(&path).unwrap_or_else(|error| panic!("{path}: {error}"));
    jsjson::parse(text.replace("[REDACTED]", "[redacted]")).unwrap_or_else(|error| panic!("{path}: {error}"))
}

/// The recorded cases under a name.
pub fn cases(recording: &Value, name: &str) -> Vec<Object> {
    let cases = recording.member(name).as_array().unwrap_or_else(|| panic!("no recorded {name}"));
    assert!(!cases.is_empty(), "no recorded {name}");
    cases.iter().map(|case| case.as_object().expect("a recorded case is an object").clone()).collect()
}

pub fn decode<T: Document>(value: &Value) -> T {
    cstore::decode(value.to_json().as_bytes()).unwrap_or_else(|error| panic!("{}: {error}", T::NAME))
}

/// The public code a call failed with; None when it answered.
pub fn code<T>(result: &Result<T>) -> Option<Code> {
    let error = result.as_ref().err()?;
    Some(error.find::<Failure>().unwrap_or_else(|| panic!("not a public failure: {error}")).code)
}

/// The part of the canonical store the platform uses, in memory. An operation it does not have panics.
pub struct Memory {
    pub state: Mutex<State>,
    /// How often a transaction runs before it commits, as if it had lost to other writers.
    pub attempts: usize,
    pub redactor: Redactor,
}

#[derive(Default)]
pub struct State {
    documents: BTreeMap<(Kind, String), Raw>,
    puts: Vec<(Kind, Raw)>,
    audits: Vec<String>,
    lists: HashMap<Kind, usize>,
    /// The project every credential belongs to.
    owner: String,
    failure: Option<Code>,
}

impl Default for Memory {
    fn default() -> Memory {
        let state = Mutex::new(State { owner: "p-1".to_owned(), ..State::default() });
        Memory { state, attempts: 1, redactor: Redactor::of([SECRET.to_owned()]) }
    }
}

fn parsed(raw: &Raw) -> Object {
    raw.object().expect("a stored document is an object")
}

impl Memory {
    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap()
    }

    /// Keeps the document as it is, revision included.
    pub fn add(&self, kind: Kind, document: impl Into<Value>) {
        let raw = Raw::from(document.into().to_json());
        self.state().documents.insert((kind, parsed(&raw).text("id")), raw);
    }

    /// Keeps the recorded documents, by kind.
    pub fn add_all(&self, documents: &Value) {
        for (kind, documents) in documents.as_object().expect("documents by kind").iter() {
            let kind = Kind::parse(&kind.lossy()).expect("a record kind");
            for document in documents.as_array().expect("a list of documents") {
                self.add(kind, document);
            }
        }
    }

    pub fn remove(&self, kind: Kind, id: &str) {
        self.state().documents.remove(&(kind, id.to_owned()));
    }

    pub fn document(&self, kind: Kind, id: &str) -> Object {
        parsed(&self.state().documents[&(kind, id.to_owned())])
    }

    /// What was put, committed or not, as the callers sent it.
    pub fn puts(&self) -> Vec<(Kind, Raw)> {
        self.state().puts.clone()
    }

    pub fn audits(&self) -> Vec<String> {
        self.state().audits.clone()
    }

    /// How often the kind was listed.
    pub fn lists(&self, kind: Kind) -> usize {
        self.state().lists.get(&kind).copied().unwrap_or_default()
    }

    pub fn own_credentials_by(&self, project: &str) {
        self.state().owner = project.to_owned();
    }

    /// Makes every later put and redactor fail.
    pub fn fail_with(&self, code: Code) {
        self.state().failure = Some(code);
    }

    fn check(&self) -> Result<()> {
        let failure = self.state().failure;
        failure.map_or(Ok(()), fail)
    }
}

#[async_trait]
impl StateStore for Memory {
    fn inner(&self) -> &dyn StateStore {
        unimplemented!("an operation these tests do not use")
    }

    async fn get(&self, _: &Ctx, kind: Kind, id: &str) -> Result<Option<Raw>> {
        Ok(self.state().documents.get(&(kind, id.to_owned())).cloned())
    }

    async fn require(&self, ctx: &Ctx, kind: Kind, id: &str) -> Result<Raw> {
        Ok(self.get(ctx, kind, id).await?.ok_or(Code::NotFound)?)
    }

    async fn list(&self, _: &Ctx, kind: Kind, project: Option<&str>) -> Result<Vec<Raw>> {
        let mut state = self.state();
        *state.lists.entry(kind).or_default() += 1;
        let of_project = |raw: &Raw| project.is_none_or(|project| parsed(raw).text("projectId") == project);
        let documents = state.documents.iter().filter(|((of, _), raw)| *of == kind && of_project(raw));
        Ok(documents.map(|(_, raw)| raw.clone()).collect())
    }

    async fn put(&self, _: &Ctx, kind: Kind, value: Raw, expected: i64) -> Result<Raw> {
        self.state().puts.push((kind, value.clone()));
        self.check()?;
        let document = parsed(&value);
        let key = (kind, document.text("id"));
        let stored = self.state().documents.get(&key).map(|stored| parsed(stored).number("revision"));
        if stored.is_some_and(|revision| revision != Some(expected as f64)) {
            return fail(Code::Conflict);
        }
        let stored = Raw::from(document.with("revision", expected + 1).to_json());
        self.state().documents.insert(key, stored.clone());
        Ok(stored)
    }

    fn audit(&self, _: &Ctx, project: &str, actor: &str, action: &str, target: &str, _at: i64) -> Result<()> {
        self.state().audits.push(format!("{project} {actor} {action} {target}"));
        Ok(())
    }

    async fn secret(&self, _: &Ctx, _: &str, _: &str) -> Result<Credential> {
        Ok(Credential { token: "token-1".to_owned(), ..Credential::default() })
    }

    async fn secret_owner(&self, _: &Ctx, _: &str) -> Result<String> {
        Ok(self.state().owner.clone())
    }

    async fn redactor(&self, _: &Ctx, _: &str) -> Result<Redactor> {
        self.check()?;
        Ok(self.redactor.clone())
    }
}

/// A transaction inside another one joins it.
struct Transaction;

impl Transactions for Memory {
    fn atomic_dyn<'a>(
        &'a self,
        ctx: &'a Ctx,
        operation: &'a (dyn Fn(Ctx) -> Boxed<'a, Result<()>> + Send + Sync),
    ) -> Boxed<'a, Result<()>> {
        Box::pin(async move {
            if ctx.value::<Transaction>().is_some() {
                return operation(ctx.clone()).await;
            }
            let before = self.state().documents.clone();
            for _ in 1..self.attempts {
                operation(ctx.with_value(Transaction)).await?;
                self.state().documents = before.clone();
            }
            let result = operation(ctx.with_value(Transaction)).await;
            if result.is_err() {
                self.state().documents = before;
            }
            result
        })
    }
}

pub fn context(dependencies: Dependencies) -> Context {
    Context::new(dependencies).expect("the dependencies make a context")
}

/// A context of the store and nothing else.
pub fn context_of(store: &Arc<Memory>) -> Context {
    context(Dependencies::new(store.clone()))
}
