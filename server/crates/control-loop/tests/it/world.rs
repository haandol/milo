//! What a recorded call of the loop is made on.

use std::sync::atomic::{AtomicUsize, Ordering::SeqCst};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use async_trait::async_trait;
use automation::Automation;
use base::{Error, Result};
use connectors::source::Port;
use control_loop::{Loop, LoopServices, LoopState};
use cstore::User;
use ctx::Ctx;
use delivery::Delivery;
use domain::Code;
use futures::FutureExt;
use jsjson::{Object, Value};
use landing::Landing;
use platform::{Context, Dependencies};
use projects::DecisionApprovals;
use records::{Entry, stored};
use replaytest::ports::{Trackers, sorted_json};
use replaytest::{RecordedAudit, RecordedSource, Records, SourceCall, Time};
use requests::relevant_decision_basis;
use store::{Kind, Store, atomic};
use storetest::{Document, State, Table};

use crate::features::{Answers, reference, services_of};
use crate::recording::{Call, FeatureCall, KINDS, Probe, RECORDING, Write, audit_line};

/// A loop on a store with the records, credentials and sensitive values a recorded call started from, at its time, with
/// its lease checks and the source provider, trackers and features that answer as recorded.
pub struct World {
    pub table: Arc<Table>,
    pub ctx: Ctx,
    pub store: Arc<Store>,
    pub control: Arc<Loop>,
    pub features: Arc<RecordedFeatures>,
    source: Arc<RecordedSource>,
}

/// The features of one recorded call. A call on one is answered by the first recorded answer to the same call that was not
/// given yet, after what it wrote is written; one that was not recorded fails and is noted.
pub struct RecordedFeatures {
    table: Arc<Table>,
    store: Arc<Store>,
    time: Time,
    progress: Mutex<Progress>,
    checks: Checks,
}

#[derive(Default)]
struct Progress {
    recorded: Vec<Recorded>,
    calls: Vec<String>,
    differences: Vec<String>,
    /// How the lease checks still to come are answered.
    controls: std::vec::IntoIter<String>,
    /// Whether the last answer came without a write.
    is_plain: bool,
}

struct Recorded {
    call: FeatureCall,
    args: String,
    is_given: bool,
}

/// Review automation over the same store. It has a context of its own, so its reads take no lease check of the loop.
struct Checks {
    automation: Automation,
    /// A provider that answers nothing: what the features asked of it is not recorded.
    source: Arc<RecordedSource>,
    /// How often the provider was asked before the last comparison.
    asked: AtomicUsize,
}

impl World {
    /// The world of the call on a table of the test's own, after `edit` changed the records it starts from; None skips the
    /// test.
    pub async fn start(call: &Call, edit: impl FnOnce(&mut Records)) -> Option<World> {
        World::with(call, edit, |_, _| {}).await
    }

    /// The same, where `change` puts features of the test's own in the place of the recorded ones.
    pub async fn with(
        call: &Call,
        edit: impl FnOnce(&mut Records),
        change: impl FnOnce(&Arc<Context>, &mut LoopServices),
    ) -> Option<World> {
        let table = Arc::new(Table::create().await?);
        let mut records = RECORDING.before(call);
        edit(&mut records);
        Some(World::on(table, call, records, change).await)
    }

    /// The world of the call on this table, which then holds these records and nothing of a call before it.
    pub async fn on(
        table: Arc<Table>,
        call: &Call,
        records: Records,
        change: impl FnOnce(&Arc<Context>, &mut LoopServices),
    ) -> World {
        let documents = records.all().map(|(kind, record)| document(kind, &record)).collect();
        table.replace(&State { documents, ..State::default() }).await;
        let (ctx, store) = (Ctx::background(), apitest::store(&table));
        save_secrets(&ctx, &store, call).await;
        for value in &call.sensitive {
            store.register_sensitive_value(value);
        }

        let time = Time::new(call.now);
        let features = Arc::new(RecordedFeatures {
            table: table.clone(),
            store: store.clone(),
            time: time.clone(),
            progress: Mutex::new(Progress {
                recorded: call.services.iter().cloned().map(Recorded::new).collect(),
                controls: call.controls.clone().into_iter(),
                ..Progress::default()
            }),
            checks: Checks::new(call, &store, &time),
        });
        let source = Arc::new(RecordedSource::new(probes(call, &records), time.clone()));
        let (guard, notes) = (features.clone(), features.clone());
        let dependencies = Dependencies {
            control_guard: Some(Arc::new(move |_| {
                let checked = guard.check_lease();
                async move { checked }.boxed()
            })),
            ..dependencies(call, &store, &time, source.clone(), move |difference| notes.note(difference))
        };
        let context = Arc::new(Context::new(dependencies).expect("the context of a recorded call"));
        let mut services = services_of(&features, &context);
        change(&context, &mut services);

        // A work of an earlier call that ended while this one ran let this one start it again: it was then recorded.
        let starts = |feature: &str| call.services.iter().any(|call| call.service == feature);
        let state = LoopState {
            last_remote: call.state.last_remote,
            is_observing: call.state.observing_factories && !starts("factoryDefinitions"),
            is_writing: call.state.writing_tickets && !starts("tickets"),
        };
        let control = Arc::new(Loop::new(context, services).starting_from(state));
        World { table, ctx, store, control, features, source }
    }

    /// Makes the recorded call again and waits for the work it started beside the loop.
    pub async fn call(&self, call: &Call) -> Result<()> {
        let World { control, ctx, .. } = self;
        let ended = match call.call.as_str() {
            "pass" => control.pass(ctx, call.due(), call.pass_options()).await,
            "remote" => control.remote(ctx, call.due(), call.remote_options()).await,
            "beside" => {
                control.beside(ctx, call.args.until);
                Ok(())
            }
            method => panic!("no method {method} of the loop"),
        };
        control.settled().await;
        ended
    }

    /// The calls made on the features so far, each with its arguments.
    pub fn calls(&self) -> Vec<String> {
        self.features.progress().calls.clone()
    }

    /// The features' methods called for the pull request.
    pub fn calls_on(&self, pull_id: &str) -> Vec<String> {
        let calls = self.calls();
        let on_pull = calls.iter().filter(|call| call.contains(pull_id));
        on_pull.map(|call| call.split(' ').next().unwrap_or_default().to_owned()).collect()
    }

    /// Whether a call on the feature's method was made.
    pub fn called(&self, method: &str) -> bool {
        self.calls().iter().any(|call| call.split(' ').next() == Some(method))
    }

    /// What was asked otherwise than recorded, and what was recorded and not asked.
    pub fn differences(&self) -> Vec<String> {
        let progress = self.features.progress();
        let mut differences = progress.differences.clone();
        differences.extend(self.source.differences());
        let left = progress.controls.len();
        if left > 0 {
            differences.push(format!("{left} lease checks were not made"));
        }
        differences
    }

    /// The records of the kinds a call reads or writes and the audit entries in their order, each as [`audit_line`].
    pub async fn left(&self) -> (Records, Vec<String>) {
        let State { documents, audit, .. } = self.table.state().await;
        let mut records = Records::default();
        for Document { kind, id, body, .. } in documents {
            let kind = Kind::parse(&kind).expect("a kind");
            if KINDS.contains(&kind) {
                records.insert(kind, id, body);
            }
        }
        let audits = audit.into_iter().map(|entry| {
            let storetest::Audit { project_id, actor_id, action, target_id, at, .. } = entry;
            audit_line(&RecordedAudit { project_id, actor_id, action, target_id, at })
        });
        (records, audits.collect())
    }
}

/// A document of the record's own revision.
pub fn document(kind: Kind, record: &Object) -> Document {
    let revision = record.number("revision").unwrap_or_default() as i64;
    Document::new(kind.as_str(), record.text("id"), record.text("projectId"), revision, record.to_json())
}

async fn save_secrets(ctx: &Ctx, store: &Store, call: &Call) {
    let saved = atomic(store, ctx, |ctx| async move {
        for secret in &call.secrets {
            store.save_secret(&ctx, &secret.project_id, &secret.id, &secret.credential).await?;
        }
        Ok(())
    });
    saved.await.expect("the saved credentials");
}

fn dependencies(
    call: &Call,
    store: &Arc<Store>,
    time: &Time,
    source: Arc<dyn Port>,
    note: impl Fn(String) + Send + Sync + 'static,
) -> Dependencies {
    let clock = time.clone();
    Dependencies {
        source: Some(source),
        events: Some(Arc::new(Trackers { capabilities: call.capabilities.clone(), note: Arc::new(note) })),
        clock: Arc::new(move || clock.now()),
        decision_basis: Some(Arc::new(relevant_decision_basis)),
        ..Dependencies::new(store.clone())
    }
}

/// The recorded probes. Only their answers were recorded: each was asked of the project connected to the repository it
/// tells of, with that project's credential.
fn probes(call: &Call, records: &Records) -> Vec<SourceCall> {
    let projects = records.objects(Kind::Projects);
    let connections: Vec<&Object> = projects.iter().filter_map(|project| project.object("connection")).collect();
    let probe = |probe: &Probe| {
        let of_repository =
            |connection: &&&Object| connection.member("repository") == probe.answer.member("repository");
        let connection = connections.iter().find(of_repository).expect("the probed connection");
        let secret = call.secrets.iter().find(|secret| secret.id == connection.text("credentialId"));
        SourceCall {
            operation: "probe".to_owned(),
            connection: (*connection).clone(),
            credential: secret.expect("the connection's credential").credential.clone(),
            input: Vec::new(),
            answer: probe.answer.clone(),
            failure: None,
            now: probe.now.max(call.now),
        }
    };
    call.ports.iter().map(probe).collect()
}

impl Checks {
    fn new(call: &Call, store: &Arc<Store>, time: &Time) -> Checks {
        let source = Arc::new(RecordedSource::new(Vec::new(), time.clone()));
        let context = Context::new(dependencies(call, store, time, source.clone(), |_| {}));
        let context = Arc::new(context.expect("a context"));
        let approvals = Arc::new(DecisionApprovals::new(context.clone()));
        let runs = runs::Runs::new(context.clone(), approvals.clone());
        let delivery = Arc::new(Delivery::new(context.clone(), approvals, runs.clone()));
        let landing = Arc::new(Landing::new(context.clone(), delivery.clone(), runs.clone(), runs.clone()));
        let automation = Automation::new(context, delivery, runs.clone(), landing, runs);
        Checks { automation, source, asked: AtomicUsize::new(0) }
    }
}

impl Recorded {
    fn new(call: FeatureCall) -> Recorded {
        Recorded { args: sorted_json(&call.args), call, is_given: false }
    }
}

impl RecordedFeatures {
    fn progress(&self) -> MutexGuard<'_, Progress> {
        self.progress.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub fn note(&self, difference: impl Into<String>) {
        self.progress().differences.push(difference.into());
    }

    /// Answers a lease check as the next recorded one was. One more holds, and is noted.
    fn check_lease(&self) -> Result<()> {
        let mut progress = self.progress();
        match progress.controls.next() {
            Some(answer) if answer == "ok" => Ok(()),
            Some(code) => Err(Code::parse(&code).expect("a recorded failure's code").error()),
            None => {
                progress.differences.push("one more lease check".to_owned());
                Ok(())
            }
        }
    }

    /// Writes what a feature wrote while it answered.
    async fn apply(&self, writes: &[Write]) {
        for (kind, record) in writes.iter().filter_map(Write::record) {
            self.table.write(&[document(kind, &record)]).await;
        }
        let audits: Vec<&RecordedAudit> = writes.iter().filter_map(Write::audit).collect();
        if audits.is_empty() {
            return;
        }
        let (ctx, store, audits) = (Ctx::background(), &*self.store, &audits);
        let audited = atomic(store, &ctx, |ctx| async move {
            for audit in audits {
                let RecordedAudit { project_id, actor_id, action, target_id, at } = audit;
                store.audit(&ctx, project_id, actor_id, action, target_id, *at)?;
            }
            Ok(())
        });
        if let Err(error) = audited.await {
            self.note(format!("the recorded audit entries: {error}"));
        }
    }

    /// The arguments with the user of a method that is told only an id named as the others are.
    async fn naming_users(&self, call: &str, mut args: Vec<Value>) -> Result<Vec<Value>> {
        if matches!(
            call,
            "runs.enqueue" | "baselines.adoptOntology" | "baselines.renewAfterMerge" | "evolutions.requestReview"
        ) {
            let id = args[0].as_js().and_then(|id| id.to_str()).expect("a user's id").to_owned();
            let user: Option<Entry<User>> = stored(&Ctx::background(), &*self.store, &id).await?;
            args[0] = reference(&id, user.map_or(0.0, |user| user.value.revision));
        }
        Ok(args)
    }
}

#[async_trait]
impl Answers for RecordedFeatures {
    async fn answer(&self, _: &Ctx, call: &str, args: Vec<Value>) -> Result<Value> {
        let args = sorted_json(&self.naming_users(call, args).await?.into());
        let answered = {
            let mut progress = self.progress();
            progress.calls.push(format!("{call} {args}"));
            let mut recorded = progress.recorded.iter_mut();
            let next = recorded.find(|next| !next.is_given && next.call.name() == call && next.args == args);
            let answered = next.map(|next| {
                next.is_given = true;
                next.call.clone()
            });
            progress.is_plain = answered.as_ref().is_some_and(|answered| answered.writes.is_empty());
            if answered.is_none() {
                progress.differences.push(format!("{call} was not recorded: {args}"));
            }
            answered
        };
        let answered = answered.ok_or_else(|| Error::msg("a call that was not recorded"))?;
        self.apply(&answered.writes).await;
        {
            // Answers to calls made side by side come in any order, so the time never goes back.
            let _one_at_a_time = self.progress();
            self.time.set(answered.now.max(self.time.now()));
        }
        match answered.failure.as_deref() {
            None => Ok(answered.answer),
            Some("thrown") => Err(Error::msg("the feature failed")),
            Some(code) => Err(Code::parse(code).expect("a recorded failure's code").error()),
        }
    }

    fn automation(&self) -> Option<&Automation> {
        self.progress().is_plain.then_some(&self.checks.automation)
    }

    /// A read that failed because it asked the provider says nothing.
    fn compare(&self, call: &str, answer: &Value, again: Result<Value>) {
        let asked = self.checks.source.differences().len();
        let has_asked = asked > self.checks.asked.swap(asked, SeqCst);
        match again {
            Err(_) if has_asked => {}
            Ok(again) if again == *answer => {}
            again => self.note(format!("review automation's {call} answers {again:?}, recorded {answer:?}")),
        }
    }
}

/// Changes each record of the kind, whose id stays.
pub fn edit(records: &mut Records, kind: Kind, mut change: impl FnMut(&mut Object)) {
    for mut record in records.objects(kind) {
        change(&mut record);
        records.insert(kind, record.text("id"), record.to_json());
    }
}
