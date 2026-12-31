//! The recorded calls in `testdata/`, what each is made on again, and what comes of it.

use std::collections::{BTreeMap, HashMap};
use std::sync::{Arc, LazyLock, Mutex, PoisonError};

use base::Result;
use cstore::EventProvider;
use ctx::Ctx;
use events::Capabilities;
use futures::future::join_all;
use jsjson::{Object, Value};
use platform::{Context, Dependencies};
use replaytest::{Fixture, RecordedAudit, RecordedSecret, Records, RenamedIds, Time, unzipped};
use serde::Deserialize;
use store::{Kind, PAGE_SIZE, Store, atomic};
use storetest::Table;

use crate::tracker::{Question, RecordedTracker};

/// The kinds the ticket services read or write.
const KINDS: [Kind; 13] = [
    Kind::Users,
    Kind::Memberships,
    Kind::Projects,
    Kind::Profiles,
    Kind::FactoryDefinitions,
    Kind::Baselines,
    Kind::EventConnections,
    Kind::EventReceipts,
    Kind::Requests,
    Kind::Runs,
    Kind::Pulls,
    Kind::TicketStatuses,
    Kind::TicketReviews,
];

/// How many tests' calls are made at once, each test's on a table of its own.
const WORKERS: usize = 8;

/// The calls that take events in or wait for a ticket; the others judge a ticket or write to it.
const INTAKE: [&str; 6] = ["create", "writeBack", "poll", "pollScheduled", "receive", "waitsForTicket"];

/// The recorded calls of the intake, the ticket write-back, the ticket wait and the ticket's view.
pub static SERVICES: LazyLock<Recording> =
    LazyLock::new(|| Recording::read(include_bytes!("../../testdata/typescript-tickets.json.gz")));

/// The recorded calls of the ticket reconciliation.
pub static RECONCILIATION: LazyLock<Recording> =
    LazyLock::new(|| Recording::read(include_bytes!("../../testdata/typescript-reconciliation.json.gz")));

/// Recorded calls with the records they started from and left and the credentials of their projects.
pub struct Recording {
    pub cases: Vec<Case>,
    states: Fixture,
    secrets: BTreeMap<String, Option<RecordedSecret>>,
}

/// One recorded call. A test changes a copy of it to start from another state or to meet other answers.
#[derive(Clone, Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Case {
    /// The name of the test that made the call.
    pub test: String,
    pub call: String,
    pub args: Value,
    pub now: i64,
    pub origins: Vec<String>,
    /// What each tracker can do, by its name.
    capabilities: Object,
    /// The operations the test's tracker did not have.
    absent: Vec<String>,
    /// Whether the call's first transaction lost against another writer.
    pub conflict_first: bool,
    pub tracker: Vec<Question>,
    pub hooks: Vec<Hook>,
    /// The index of the records before the call.
    pub before: usize,
    pub after: usize,
    pub audits: Vec<RecordedAudit>,
    pub result: Value,
    /// The code of the public failure, or `thrown` for any other error.
    pub failure: Option<String>,
    pub logs: Vec<Value>,
    /// What the reconciliation learned in memory.
    pub state: Object,
}

/// A function of another feature that the call used.
#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default)]
pub struct Hook {
    hook: String,
    args: Vec<String>,
}

impl Recording {
    fn read(gzip: &[u8]) -> Recording {
        #[derive(Deserialize)]
        struct Recorded {
            records: Vec<String>,
            states: Vec<BTreeMap<String, Vec<usize>>>,
            secrets: BTreeMap<String, Option<RecordedSecret>>,
            cases: Vec<Case>,
        }
        let Recorded { records, states, secrets, cases } = jsjson::decode(&unzipped(gzip)).expect("a recording");
        Recording { cases, states: Fixture::new(records, states, Vec::new()), secrets }
    }

    pub fn find(&self, is_wanted: impl Fn(&Case) -> bool) -> &Case {
        self.cases.iter().find(|case| is_wanted(case)).expect("a recorded call of the kind")
    }

    /// The records of the state with this index.
    pub fn records(&self, state: usize) -> Records {
        self.states.records(state)
    }

    /// The state's records of the kind, in the recorded order.
    pub fn listed(&self, state: usize, kind: Kind) -> Vec<Object> {
        let documents = self.states.documents(state).documents;
        let of_kind = documents.iter().filter(|document| document.kind == kind.as_str());
        of_kind.map(|document| jsjson::decode(document.body.as_bytes()).expect("a record")).collect()
    }

    pub fn secret(&self, id: &str) -> Option<&RecordedSecret> {
        self.secrets.values().flatten().find(|secret| secret.id == id)
    }

    /// The calls of each recorded test, in the order they were made.
    fn by_test(&self) -> Vec<Vec<&Case>> {
        let mut tests: Vec<Vec<&Case>> = Vec::new();
        let mut places: HashMap<&str, usize> = HashMap::new();
        for case in &self.cases {
            let place = *places.entry(&case.test).or_insert(tests.len());
            if place == tests.len() {
                tests.push(Vec::new());
            }
            tests[place].push(case);
        }
        tests
    }

    /// Makes every call again through `replay`, on a table that is given back for the next, and answers what came out
    /// differently, each text beginning with its test and call. Without a local DynamoDB nothing is made.
    pub async fn replay<Made>(&'static self, replay: fn(Arc<Table>, &'static Case) -> Made) -> Vec<String>
    where
        Made: Future<Output = Vec<String>> + Send + 'static,
    {
        let waiting = Arc::new(Mutex::new(self.by_test().into_iter()));
        let work = |waiting: Arc<Mutex<std::vec::IntoIter<Vec<&'static Case>>>>| async move {
            let next = || waiting.lock().unwrap_or_else(PoisonError::into_inner).next();
            let mut found = Vec::new();
            let Some(table) = Table::create().await.map(Arc::new) else { return found };
            while let Some(cases) = next() {
                for case in cases {
                    let differences = replay(table.clone(), case).await;
                    let named = |text| format!("{} / {}: {text}", case.test, case.call);
                    found.extend(differences.into_iter().map(named));
                }
            }
            found
        };
        let workers = (0..WORKERS).map(|_| tokio::spawn(work(waiting.clone())));
        let found = join_all(workers).await.into_iter();
        found.flat_map(|found| found.expect("the replayed calls")).collect()
    }
}

impl Case {
    pub fn arg(&self, key: &str) -> String {
        self.args.member(key).as_js().map(|text| text.to_string()).unwrap_or_default()
    }

    /// The instant the call may go on until; 0 was none.
    pub fn until(&self) -> Option<i64> {
        self.args.member("until").as_number().filter(|until| *until != 0.0).map(|until| until as i64)
    }

    /// The hooks as [`HookCalls`](replaytest::HookCalls) notes them.
    pub fn hooks(&self) -> Vec<String> {
        self.hooks.iter().map(|hook| format!("{} {}", hook.hook, hook.args.join(" "))).collect()
    }

    pub fn logs(&self) -> Vec<String> {
        self.logs.iter().map(Value::to_json).collect()
    }

    pub fn capabilities(&self) -> HashMap<EventProvider, Capabilities> {
        // A tracker that wrote no comment or no review marks made Milo's label no signal and got no marks. The port always
        // has both operations, so its capabilities say so instead.
        let writes_marks = INTAKE.contains(&&*self.call)
            || !self.absent.iter().any(|operation| operation == "ticketWrite" || operation == "ticketReview");
        let declared = self.capabilities.iter().filter_map(|(provider, declared)| {
            let provider = EventProvider::parse(&provider.to_string())?;
            let declared = capabilities(declared.as_object()?);
            let ticket_review_section = declared.ticket_review_section && writes_marks;
            Some((provider, Capabilities { ticket_review_section, ..declared }))
        });
        declared.collect()
    }

    /// How the outcome differs from the recorded one. A recorded `thrown` is met by every failure.
    pub fn outcome_difference<T>(&self, result: &Result<T>) -> Option<String> {
        let wanted = self.failure.as_deref().unwrap_or("an answer");
        let outcome = match result {
            Ok(_) => "an answer".to_owned(),
            Err(_) if wanted == "thrown" => "thrown".to_owned(),
            Err(error) => replaytest::failure(error),
        };
        difference("outcome", &outcome, wanted)
    }
}

/// What a recorded tracker declared.
pub fn capabilities(declared: &Object) -> Capabilities {
    let can = |what: &str| declared.bool(what).unwrap_or_default();
    Capabilities {
        creatable: can("creatable"),
        intake: can("intake"),
        poll: can("poll"),
        tickets: can("tickets"),
        reread: can("reread"),
        write_back: can("writeBack"),
        label_progress: can("labelProgress"),
        ticket_review_section: can("ticketReviewSection"),
        ticket_review_label: can("ticketReviewLabel"),
    }
}

pub fn difference(what: &str, got: &str, wanted: &str) -> Option<String> {
    (got != wanted).then(|| format!("{what}:\n got {got}\nwant {wanted}"))
}

/// What a recorded call is made on: a store that holds the records and credentials it started from, and a context over it
/// with the time of the call and its tracker.
pub struct World {
    recording: &'static Recording,
    /// Which of the recording's records it began with.
    before: usize,
    table: Arc<Table>,
    pub ctx: Ctx,
    /// The store itself; the services use the context's, which may wrap it.
    pub store: Arc<Store>,
    pub context: Arc<Context>,
    pub tracker: Arc<RecordedTracker>,
    pub time: Time,
    logs: Arc<Mutex<Vec<String>>>,
}

impl World {
    /// The world of the call on a table of the test's own; None skips the test. `configure` changes the dependencies of the
    /// context.
    pub async fn start(
        recording: &'static Recording,
        case: &Case,
        configure: impl FnOnce(Dependencies) -> Dependencies,
    ) -> Option<World> {
        let table = Arc::new(Table::create().await?);
        Some(World::on(table, recording, case, configure).await)
    }

    /// The world of the call on this table, which then holds nothing of a call before it.
    pub async fn on(
        table: Arc<Table>,
        recording: &'static Recording,
        case: &Case,
        configure: impl FnOnce(Dependencies) -> Dependencies,
    ) -> World {
        let ctx = Ctx::background();
        table.replace(&recording.states.documents(case.before)).await;
        let store = apitest::store(&table);
        let before = recording.records(case.before);
        let is_theirs = |secret: &&RecordedSecret| before.json(Kind::Projects, &secret.project_id).is_some();
        let secrets: &Vec<&RecordedSecret> = &recording.secrets.values().flatten().filter(is_theirs).collect();
        let saved = atomic(&*store, &ctx, |ctx| {
            let store = &store;
            async move {
                for secret in secrets {
                    store.save_secret(&ctx, &secret.project_id, &secret.id, &secret.credential).await?;
                }
                Ok(())
            }
        });
        saved.await.expect("the saved credentials");

        let time = Time::new(case.now);
        let is_side_by_side = std::ptr::eq(recording, &*RECONCILIATION);
        let tracker = Arc::new(RecordedTracker::new(
            case.capabilities(),
            case.tracker.clone(),
            is_side_by_side,
            time.clone(),
        ));
        let logs = Arc::new(Mutex::new(Vec::new()));
        let dependencies = Dependencies {
            events: Some(tracker.clone()),
            origins: case.origins.clone(),
            clock: Arc::new({
                let time = time.clone();
                move || time.now()
            }),
            operations_log: Some(Arc::new({
                let logs = logs.clone();
                move |entry| {
                    let mut logs = logs.lock().unwrap_or_else(PoisonError::into_inner);
                    logs.push(entry.object().to_json());
                }
            })),
            ..Dependencies::new(store.clone())
        };
        let context = Arc::new(Context::new(configure(dependencies)).expect("the context of a recorded call"));
        World { recording, before: case.before, table, ctx, store, context, tracker, time, logs }
    }

    /// The operational log entries, each as its JSON.
    pub fn logs(&self) -> Vec<String> {
        self.logs.lock().unwrap_or_else(PoisonError::into_inner).clone()
    }

    /// The records as the table holds them, with members this release does not know.
    async fn records(&self) -> Records {
        let store = apitest::recorded(&self.table);
        let mut records = Records::default();
        for kind in KINDS {
            for raw in store.list(&self.ctx, kind, None).await.expect("the store's records") {
                let record = raw.object().expect("a stored record");
                records.insert(kind, record.text("id"), record.to_json());
            }
        }
        records
    }

    /// How the records differ from the wanted ones, once the ids of new records are matched, and those ids.
    pub async fn compared_with(&self, wanted: &Records) -> (RenamedIds, Vec<String>) {
        let after = self.records().await;
        let ids = RenamedIds::between(&KINDS, &self.recording.records(self.before), &after, wanted);
        let differences = after.renamed(&ids).differences(wanted, &KINDS);
        (ids, differences)
    }

    /// Checks that the store holds the records of the recorded state with this index.
    pub async fn expect_state(&self, state: usize) {
        let (_, differences) = self.compared_with(&self.recording.records(state)).await;
        assert!(differences.is_empty(), "{}", differences.join("\n"));
    }

    /// How the audit entries of the world's projects differ from the recorded ones.
    pub async fn audit_difference(&self, ids: &RenamedIds, recorded: &[RecordedAudit]) -> Option<String> {
        let mut audits = Vec::new();
        for (project_id, _) in self.recording.records(self.before).of(Kind::Projects) {
            let entries = self.store.history(&self.ctx, project_id, 0, PAGE_SIZE).await;
            for entry in entries.expect("the audit entries") {
                let store::AuditEntry { actor_id, action, target_id, at, .. } = &entry;
                audits.push(ids.applied(&format!("{project_id} {actor_id} {action} {target_id} {at}")));
            }
        }
        let recorded = recorded.iter().map(|entry| {
            let RecordedAudit { project_id, actor_id, action, target_id, at } = entry;
            format!("{project_id} {actor_id} {action} {target_id} {at}")
        });
        difference("audit entries", &sorted(audits), &sorted(recorded.collect()))
    }
}

fn sorted(mut lines: Vec<String>) -> String {
    lines.sort_unstable();
    lines.join("\n")
}
