//! The recorded calls of the baseline service, each made again from the records it started from.

use std::collections::HashMap;
use std::sync::{Arc, LazyLock, Mutex};

use base::Result;
use cruntime::RuntimeSnapshot;
use cstore::RemotePull;
use ctx::Ctx;
use jsjson::{Object, Value};
use profile::{Baselines, OntologyAdoption, ReconfirmMeaning};
use replaytest::probe_result;
use serde::Deserialize;
use store::{Credential, Kind, Store, atomic};

use crate::provider::{Question, Repository};
use crate::support::{World, documents, save_secret};

struct Recording {
    /// The time of every call.
    at: i64,
    calls: Vec<Object>,
}

static RECORDING: LazyLock<Recording> = LazyLock::new(|| {
    let recording: Object =
        jsjson::decode(include_bytes!("../../testdata/typescript-baselines.json")).expect("the recording");
    let calls = recording.array("calls").expect("the calls").iter();
    Recording {
        at: recording.number("at").expect("a time") as i64,
        calls: calls.map(|call| call.as_object().expect("a call").clone()).collect(),
    }
});

pub fn recorded_at() -> i64 {
    RECORDING.at
}

pub fn recorded_calls() -> &'static [Object] {
    &RECORDING.calls
}

/// The first call of the scenario.
pub fn recorded_call(scenario: &str) -> &'static Object {
    recorded_calls().iter().find(|call| call.text("scenario") == scenario).expect("a recorded call")
}

/// The call with a file at another path, in the records it started from, the provider's answers and the recorded outcome
/// alike.
pub fn with_file_at(call: &Object, path: &str, other: &str) -> Object {
    let quoted = |path: &str| Value::from(path).to_json();
    jsjson::decode(call.to_json().replace(&quoted(path), &quoted(other)).as_bytes()).expect("a call")
}

/// The record of the kind that the call started from.
pub fn starting_record<'a>(call: &'a mut Object, kind: &str, id: &str) -> &'a mut Object {
    let records = call.object_mut("state").and_then(|state| state.get_mut(kind)?.as_array_mut());
    let mut records = records.expect("the kind's records").iter_mut().filter_map(Value::as_object_mut);
    records.find(|record| record.text("id") == id).expect("a recorded record")
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Call {
    method: Method,
    pub actor: String,
    pub project_id: String,
    pub id: String,
    /// The revision the actor reviewed; a renewal names none.
    revision: Option<f64>,
    mode: Option<String>,
    state: Object,
    credentials: Vec<SealedCredential>,
    probe: Value,
    pulls: HashMap<String, RemotePull>,
    parents: HashMap<String, Vec<String>>,
    snapshots: HashMap<String, RuntimeSnapshot>,
    /// What another process wrote while the call read the repository's history.
    interleaved: Option<Interleaved>,
    pub outcome: Outcome,
    /// The records it left, of the kinds the service writes.
    pub after: Object,
    pub audit: Vec<Audit>,
}

#[derive(Clone, Copy, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub enum Method {
    Adopt,
    RenewAfterMerge,
    AdoptOntology,
}

#[derive(Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
struct SealedCredential {
    project_id: String,
    id: String,
    token: String,
}

#[derive(Deserialize)]
struct Interleaved {
    records: Vec<Written>,
    credentials: Vec<SealedCredential>,
}

#[derive(Deserialize)]
struct Written {
    kind: String,
    record: Object,
}

#[derive(Deserialize)]
pub struct Outcome {
    /// The code of the failure.
    pub error: Option<String>,
    #[serde(default)]
    pub result: Value,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Audit {
    pub project_id: String,
    pub actor_id: String,
    pub action: String,
    pub target_id: String,
    pub at: i64,
}

impl Call {
    /// Whether the call states the adopted meaning anew, which sends the requests that rest on it back.
    pub fn adopts_meaning(&self) -> bool {
        self.method == Method::AdoptOntology && self.outcome.error.is_none()
    }
}

/// The baseline service in the world a recorded call was made in.
pub struct Scene {
    pub call: Call,
    pub world: World,
    pub baselines: Baselines,
    /// The projects whose requests were sent back to confirm their meaning, each with the actor.
    pub reconfirmed: Arc<Mutex<Vec<String>>>,
}

impl Scene {
    /// None skips the test.
    pub async fn of(call: &Object) -> Option<Scene> {
        let mut call: Call = jsjson::from_value(call.into()).expect("a call");
        let repository = Repository {
            probe: probe_result(call.probe.clone()),
            snapshots: std::mem::take(&mut call.snapshots),
            pulls: std::mem::take(&mut call.pulls),
            parents: std::mem::take(&mut call.parents),
            ..Repository::default()
        };
        let world = World::holding(documents(&call.state), repository, recorded_at()).await?;
        for SealedCredential { project_id, id, token } in &call.credentials {
            save_secret(&world.ctx, &world.store, project_id, id, token).await;
        }
        if let Some(mut interleaved) = call.interleaved.take() {
            let is_new = |sealed: &SealedCredential| call.credentials.iter().all(|kept| kept.id != sealed.id);
            interleaved.credentials.retain(is_new);
            interleave(&world, interleaved);
        }
        let reconfirmed: Arc<Mutex<Vec<String>>> = Arc::default();
        let noted = reconfirmed.clone();
        let reconfirm_meaning: ReconfirmMeaning = Arc::new(move |_, project_id, actor_id| {
            noted.lock().unwrap().push(format!("{project_id} {actor_id}"));
            Box::pin(async { Ok(()) })
        });
        let baselines = Baselines::new(world.context.clone(), reconfirm_meaning);
        Some(Scene { call, world, baselines, reconfirmed })
    }

    /// Makes the call; None is the answer of a renewal that waits for an administrator.
    pub async fn perform(&self) -> Result<Option<Object>> {
        let Call { actor, project_id, id, revision, .. } = &self.call;
        let ctx = &self.world.ctx;
        let reviewed = revision.unwrap_or_default();
        let baseline = match self.call.method {
            Method::Adopt => Some(self.baselines.adopt(ctx, actor, project_id, id, reviewed).await?),
            Method::RenewAfterMerge => self.baselines.renew_after_merge(ctx, actor, project_id, id).await?,
            Method::AdoptOntology => {
                let adoption = match self.call.mode.as_deref() {
                    Some("relocation") => OntologyAdoption::Relocation,
                    _ => OntologyAdoption::Meaning,
                };
                let model = self.baselines.adopt_ontology(ctx, actor, project_id, id, reviewed, adoption).await?;
                return Ok(Some(model.object().clone()));
            }
        };
        Ok(baseline.map(|baseline| baseline.object().clone()))
    }
}

fn interleave(world: &World, interleaved: Interleaved) {
    let (store, ctx) = (world.store.clone(), world.ctx.clone());
    let write = async move {
        let (store, interleaved) = (&*store, &interleaved);
        let written = atomic(store, &ctx, |ctx| async move {
            for Written { kind, record } in &interleaved.records {
                put_at_its_revision(&ctx, store, Kind::parse(kind).expect("a kind"), record).await?;
            }
            for SealedCredential { project_id, id, token } in &interleaved.credentials {
                let credential = Credential { token: token.clone(), ..Credential::default() };
                store.save_secret(&ctx, project_id, id, &credential).await?;
            }
            Ok(())
        });
        written.await.expect("the other process's write");
    };
    world.provider.repository().before = Some((Question::History, Box::pin(write)));
}

/// Puts the record until the store has it at its own revision.
async fn put_at_its_revision(ctx: &Ctx, store: &Store, kind: Kind, record: &Object) -> Result<()> {
    let revision = |record: &Object| record.number("revision").expect("a revision") as i64;
    let stored = store.get(ctx, kind, &record.text("id")).await?;
    let stored = stored.map_or(0, |stored| revision(&stored.object().expect("a record")));
    for expected in stored..revision(record) {
        store.put(ctx, kind, record.to_json().into(), expected).await?;
    }
    Ok(())
}
