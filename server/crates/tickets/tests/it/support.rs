//! A project with the ticket requests recorded in `testdata/typescript-ticket-reviews.json`, in a store of its own.

use std::collections::HashMap;
use std::sync::{Arc, LazyLock, Mutex, PoisonError};

use base::Result;
use cstore::{EventConnection, EventProvider, TicketReview, WorkRequest};
use ctx::Ctx;
use events::Capabilities;
use jsjson::{Object, Value};
use platform::{Context, Dependencies, OperationsLogEntry};
use records::required;
use store::{AuditEntry, Kind, PAGE_SIZE, Store, atomic};
use storetest::{Document, State, Table};
use tickets::{record_ticket_review, settle_ticket_review};
use workscope::ticket::{PayloadRecord, Shown};

use crate::recording::capabilities;
use crate::scripted::ScriptedTracker;

/// What was recorded of ticket reviews: the project's records, and what came of them.
pub static REVIEWS: LazyLock<Object> = LazyLock::new(|| {
    jsjson::decode(include_bytes!("../../testdata/typescript-ticket-reviews.json")).expect("the recorded reviews")
});

/// The id the recording gives this name.
pub fn id(name: &str) -> String {
    REVIEWS.member("ids").member(name).as_js().expect("a recorded id").to_string()
}

/// The recorded ticket requests in the order they were settled.
pub const TICKETS: [&str; 5] = ["plain", "recovered", "recoveredFailure", "otherTicket", "unlabelled"];

/// The recorded verdict on the plain request's content.
pub fn verdict() -> Shown {
    let given = REVIEWS.member("reviewInput");
    fn read<T: serde::de::DeserializeOwned>(given: &Value, key: &str) -> T {
        jsjson::from_value(given.member(key).clone()).expect("a member of the verdict")
    }
    Shown {
        status: read(given, "status"),
        record: PayloadRecord {
            items: read(given, "items"),
            scenarios: read(given, "scenarios"),
            missing: read(given, "missing"),
            questions: read(given, "questions"),
        },
    }
}

/// What the recorded trackers declare; direct requests, which have capabilities too, come from none.
pub fn declared() -> HashMap<EventProvider, Capabilities> {
    let declared = REVIEWS.object("capabilities").expect("the capabilities").iter();
    let declared = declared.filter_map(|(provider, declared)| {
        let provider = EventProvider::parse(&provider.to_string())?;
        Some((provider, capabilities(declared.as_object().expect("a tracker's capabilities"))))
    });
    declared.collect()
}

/// The recorded project in a store of the test's own, with a context at the recorded time.
pub struct World {
    /// Removed as this is dropped.
    _table: Table,
    pub ctx: Ctx,
    pub store: Arc<Store>,
    pub context: Arc<Context>,
    logged: Arc<Mutex<Vec<OperationsLogEntry>>>,
}

impl World {
    /// The recorded project, each record changed by `edit` first; None skips the test.
    pub async fn start(edit: impl Fn(Kind, &mut Object)) -> Option<World> {
        let table = Table::create().await?;
        let ctx = Ctx::background();
        let mut documents = Vec::new();
        for (kind, records) in REVIEWS.object("state").expect("the records").iter() {
            let kind = Kind::parse(&kind.to_string()).expect("a kind");
            for record in records.as_array().expect("the records of a kind") {
                let mut record = record.as_object().expect("a record").clone();
                edit(kind, &mut record);
                let revision = record.number("revision").expect("a revision") as i64;
                let (id, project_id) = (record.text("id"), record.text("projectId"));
                documents.push(Document::new(kind.as_str(), &id, &project_id, revision, record.to_json()));
            }
        }
        table.seed(&State { documents, ..State::default() }).await;
        let store = apitest::store(&table);
        let saved = atomic(&*store, &ctx, |ctx| {
            let store = &store;
            async move {
                for secret in REVIEWS.array("credentials").expect("the credentials") {
                    let credential = jsjson::from_value(secret.member("credential").clone())?;
                    let id = secret.member("id").as_js().expect("an id").to_string();
                    store.save_secret(&ctx, &self::id("project"), &id, &credential).await?;
                }
                Ok(())
            }
        });
        saved.await.expect("the saved credentials");

        let logged = Arc::new(Mutex::new(Vec::new()));
        let log = logged.clone();
        let dependencies = Dependencies {
            operations_log: Some(Arc::new(move |entry| {
                log.lock().unwrap_or_else(PoisonError::into_inner).push(entry);
            })),
            ..dependencies(store.clone())
        };
        Some(World { _table: table, ctx, store, context: context(dependencies), logged })
    }

    pub fn logged(&self) -> Vec<OperationsLogEntry> {
        self.logged.lock().unwrap_or_else(PoisonError::into_inner).clone()
    }

    /// The JSON object of the stored record.
    pub async fn object(&self, kind: Kind, id: &str) -> Object {
        self.store.require(&self.ctx, kind, id).await.expect("the record").object().expect("an object")
    }

    /// The recorded request of this name as it is stored now.
    pub async fn request(&self, name: &str) -> WorkRequest {
        required(&self.ctx, &*self.context.store, &id(name)).await.expect("the request").value
    }

    pub async fn connection(&self) -> EventConnection {
        required(&self.ctx, &*self.context.store, &id("connection")).await.expect("the connection").value
    }

    /// Stores the record in the place of its revision `expected`; 0 stores a new one.
    pub async fn put(&self, kind: Kind, record: Object, expected: i64) {
        let put = atomic(&*self.store, &self.ctx, |ctx| {
            let raw = record.to_json().into();
            async move { self.store.put(&ctx, kind, raw, expected).await }
        });
        put.await.expect("the stored record");
    }

    /// Stores that a person withdrew the review, at the instant 5.
    pub async fn withdraw(&self, review_id: &str) {
        let review = self.object(Kind::TicketReviews, review_id).await;
        let revision = review.number("revision").expect("a revision") as i64;
        self.put(Kind::TicketReviews, review.with("withdrawnAt", 5), revision).await;
    }

    pub async fn settle(&self, request: &WorkRequest) -> Result<Option<TicketReview>> {
        let context = &*self.context;
        atomic(&*context.store, &self.ctx, |ctx| async move { settle_ticket_review(&ctx, context, request).await })
            .await
    }

    /// Records the verdict on the request's content, and answers the record.
    pub async fn record(&self, request: &WorkRequest, run_id: &str, verdict: &Shown) -> Result<Object> {
        let context = &*self.context;
        let recorded = atomic(&*context.store, &self.ctx, |ctx| async move {
            record_ticket_review(&ctx, context, request, run_id, verdict).await
        });
        Ok(recorded.await?.object().clone())
    }

    /// The project's audit entries, the first written first.
    pub async fn audits(&self) -> Vec<AuditEntry> {
        self.store.history(&self.ctx, &id("project"), 0, PAGE_SIZE).await.expect("the audit entries")
    }

    /// Who did what to ticket reviews, in the order it was done.
    pub async fn review_audits(&self) -> Vec<String> {
        let entries = self.audits().await.into_iter();
        let entries = entries.filter(|entry| entry.action.starts_with("ticket_review."));
        entries.map(|entry| format!("{} {}", entry.actor_id, entry.action)).collect()
    }
}

/// The recorded trackers and time over the store.
pub fn dependencies(store: Arc<Store>) -> Dependencies {
    Dependencies {
        events: Some(Arc::new(ScriptedTracker::new(declared(), None))),
        clock: Arc::new(|| REVIEWS.number("now").expect("the time") as i64),
        ..Dependencies::new(store)
    }
}

/// The context of these dependencies.
pub fn context(dependencies: Dependencies) -> Arc<Context> {
    Arc::new(Context::new(dependencies).expect("a context"))
}

/// Changes no record.
pub fn as_recorded(_: Kind, _: &mut Object) {}

/// Changes the recorded request of this name.
pub fn edited_request(name: &str, edit: impl Fn(&mut Object)) -> impl Fn(Kind, &mut Object) {
    let id = id(name);
    move |kind, record| {
        if kind == Kind::Requests && record.text("id") == id {
            edit(record);
        }
    }
}

/// Changes every record of the kind.
pub fn edited(changed: Kind, edit: impl Fn(&mut Object)) -> impl Fn(Kind, &mut Object) {
    move |kind, record| {
        if kind == changed {
            edit(record);
        }
    }
}
