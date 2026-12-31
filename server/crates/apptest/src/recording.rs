use std::collections::BTreeMap;
use std::sync::{Arc, LazyLock};

use ctx::Ctx;
use httpapp::{Headers, Method, Request, request_target};
use jsjson::Object;
use ports::STOPPED_ADMISSION_MS;
use replaytest::{Fixture, RecordedAudit, RecordedSecret, Records, unzipped};
use serde::Deserialize;
use store::{Kind, atomic};
use storetest::{Audit, Document, State, Table, Token};

use crate::{Call, Installation, Setup};

/// The recorded requests of every feature's routes.
pub static RECORDING: LazyLock<Recording> =
    LazyLock::new(|| Recording::read(include_bytes!("../testdata/typescript-http.json.gz")));

/// Recorded requests with the records they started from and left.
pub struct Recording {
    pub cases: Vec<Case>,
    states: Fixture,
}

/// One recorded request.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Case {
    /// The name of the test that sent it.
    pub test: String,
    /// The method and the pattern of its route, as [`App::routes`](httpapp::App::routes) names it.
    pub route: String,
    pub request: RecordedRequest,
    pub(crate) options: RecordedOptions,
    /// The time of the request, which stood still while it ran.
    pub now: i64,
    /// What the source provider was asked and answered.
    pub(crate) source: Vec<Object>,
    secrets: Vec<RecordedSecret>,
    /// The values the installation keeps out of every record.
    sensitive: Vec<String>,
    /// The sessions of its users.
    tokens: Vec<RecordedToken>,
    /// The project's audit entries, for a request that reads them.
    pub(crate) history: Option<Vec<RecordedEntry>>,
    /// The revisions of the record whose revisions the request reads.
    revisions: Option<RecordedRevisions>,
    /// The index of the records before the request.
    pub before: usize,
    pub(crate) after: usize,
    pub(crate) audits: Vec<RecordedAudit>,
    pub response: RecordedResponse,
}

#[derive(Deserialize)]
pub struct RecordedRequest {
    pub method: String,
    pub url: String,
    pub headers: Headers,
    pub payload: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct RecordedOptions {
    pub long_work: bool,
    pub web_origins: Vec<String>,
    pub origins: Vec<String>,
    pub concurrency: usize,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RecordedToken {
    hash: String,
    user_id: String,
    expires_at: Option<i64>,
}

#[derive(Deserialize)]
pub(crate) struct RecordedEntry {
    pub sequence: i64,
    #[serde(flatten)]
    entry: RecordedAudit,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RecordedRevisions {
    kind: String,
    project_id: String,
    records: Vec<Object>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RecordedResponse {
    pub status: u16,
    pub content_type: Option<String>,
    pub body: String,
}

impl Recording {
    fn read(gzip: &[u8]) -> Recording {
        #[derive(Deserialize)]
        struct Recorded {
            records: Vec<String>,
            states: Vec<BTreeMap<String, Vec<usize>>>,
            cases: Vec<Case>,
        }
        let Recorded { records, states, cases } = jsjson::decode(&unzipped(gzip)).expect("a recording");
        Recording { cases, states: Fixture::new(records, states, Vec::new()) }
    }

    /// The first recorded request of the route that was answered with the status, in a test whose name contains `test`.
    pub fn find(&self, route: &str, test: &str, status: u16) -> &Case {
        let is_wanted =
            |case: &&Case| case.route == route && case.test.contains(test) && case.response.status == status;
        let found = self.cases.iter().find(is_wanted);
        found.unwrap_or_else(|| panic!("no recorded {route} answered {status} in {test:?}"))
    }

    /// The records of the state with this index.
    pub fn records(&self, state: usize) -> Records {
        self.states.records(state)
    }

    /// The records the request started from as the table held them.
    pub fn documents(&self, case: &Case) -> Vec<Document> {
        self.states.documents(case.before).documents
    }

    /// The installation that the request started from, on a table of the test's own; None skips the test. Its users are
    /// signed in as those of [`Installation::new`] are. The time is the request's, whatever `setup` names.
    pub async fn start(&self, case: &Case, setup: Setup) -> Option<Installation> {
        Some(self.start_on(Arc::new(Table::create().await?), case, setup).await)
    }

    /// The same on this table, which then holds nothing of a request before it.
    pub(crate) async fn start_on(&self, table: Arc<Table>, case: &Case, setup: Setup) -> Installation {
        self.restore(case, &table).await;
        let installation = Installation::on(table, Setup { now: case.now, ..setup });
        for value in &case.sensitive {
            installation.store.register_sensitive_value(value);
        }
        installation
    }

    /// Makes the table hold what the request started from and nothing else.
    async fn restore(&self, case: &Case, table: &Table) {
        let revisions = case.revisions.iter().flat_map(|RecordedRevisions { kind, project_id, records }| {
            records.iter().map(move |record| {
                let revision = record.number("revision").unwrap_or_default() as i64;
                Document::new(kind, record.text("id"), project_id, revision, record.to_json())
            })
        });
        let tokens = case.tokens.iter().map(|RecordedToken { hash, user_id, expires_at }| Token {
            hash: hash.clone(),
            user_id: user_id.clone(),
            expires_at: *expires_at,
        });
        let mut documents = self.documents(case);
        if let Some(id) = case.settled_as_not_applied() {
            let mut receipts = documents.iter_mut().filter(|document| document.kind == Kind::Operations.as_str());
            if let Some(receipt) = receipts.find(|receipt| receipt.id == id) {
                receipt.body = aged(&receipt.body, case.now);
            }
        }
        let audit = case.history.iter().flatten().map(RecordedEntry::audit).collect();
        let state = State {
            documents,
            revisions: revisions.collect(),
            audit,
            tokens: tokens.collect(),
            ..State::default()
        };
        table.replace(&state).await;
        let (store, ctx) = (apitest::store(table), Ctx::background());
        let saved = atomic(&*store, &ctx, |ctx| {
            let store = &store;
            async move {
                for secret in &case.secrets {
                    store.save_secret(&ctx, &secret.project_id, &secret.id, &secret.credential).await?;
                }
                Ok(())
            }
        });
        saved.await.expect("the saved credentials");
    }
}

impl Case {
    /// The request as it was sent.
    pub(crate) fn request(&self) -> Request {
        let RecordedRequest { method, url, headers, payload } = &self.request;
        let mut headers = headers.clone();
        headers.insert("host".to_owned(), "localhost:80".to_owned());
        if let Some(payload) = payload {
            headers.insert("content-length".to_owned(), payload.len().to_string());
        }
        let method: Method = method.parse().expect("a recorded method");
        Request::new(method, request_target(url), headers, payload.clone().unwrap_or_default())
    }

    /// The path below `/api`, for a [`Call`] of a test's own.
    pub fn path(&self) -> &str {
        self.request.url.strip_prefix("/api").expect("a path below /api")
    }

    /// The object that the request sent.
    pub fn input(&self) -> Object {
        jsjson::decode(self.request.payload.as_deref().expect("a body").as_bytes()).expect("an object")
    }

    /// The value of the path's segment `at`, counted from the one after `/api/`.
    pub fn segment(&self, at: usize) -> &str {
        self.path().split('/').nth(at + 1).expect("a segment of the path")
    }

    /// The call, by the one who sent the request.
    pub fn sign(&self, call: Call) -> Call {
        call.header("authorization", &*self.request.headers["authorization"])
    }

    /// The write that the request settled as not applied. The recording settled one whose answer was lost at once; the
    /// contract now makes it wait until the write can no longer be under way, so its receipt is [`aged`] first.
    fn settled_as_not_applied(&self) -> Option<&str> {
        let is_settlement = self.route == "POST /api/projects/:projectId/operations/:id/settle";
        if !is_settlement || self.response.status != 200 {
            return None;
        }
        let payload = jsjson::parse(self.request.payload.as_ref()?).ok()?;
        let outcome = payload.member("outcome");
        (outcome.is_undefined() || *outcome == "not_applied".into()).then(|| self.segment(3))
    }
}

impl RecordedEntry {
    fn audit(&self) -> Audit {
        let RecordedAudit { project_id, actor_id, action, target_id, at } = self.entry.clone();
        Audit { sequence: self.sequence, project_id, actor_id, action, target_id, at }
    }
}

/// The receipt of a write whose answer was lost, last recorded as long ago as a settlement as not applied waits at
/// least; any other receipt as it is.
fn aged(receipt: &str, now: i64) -> String {
    let receipt: Object = jsjson::decode(receipt.as_bytes()).expect("a receipt");
    let latest = (now - STOPPED_ADMISSION_MS) as f64;
    let is_recent = receipt.number("updatedAt").is_some_and(|updated| updated > latest);
    if receipt.text("state") == "unknown" && is_recent {
        receipt.with("updatedAt", latest).to_json()
    } else {
        receipt.to_json()
    }
}
