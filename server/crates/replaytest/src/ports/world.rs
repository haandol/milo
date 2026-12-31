use std::sync::{Arc, Mutex, PoisonError};

use base::Result;
use cstore::User;
use ctx::Ctx;
use domain::Failure;
use jsjson::{Object, Value, obj};
use liquid::TemplateError;
use platform::{Context, Dependencies};
use ports::{InfrastructureFailure, WorkDetached};
use store::{Kind, PAGE_SIZE, Store};
use storetest::{Document, State, Table};

use super::trackers::Trackers;
use super::{Case, Fixture, Recording, Rules, sorted_json};
use crate::replay::on_threads;
use crate::world::{records, save_secrets};
use crate::{Records, RenamedIds, Time};

/// What one recorded call is made on: a store that holds the records and credentials it started from, and a context
/// over it with the time of the call and with a source provider, a runner and trackers that answer as recorded.
pub struct World {
    pub table: Arc<Table>,
    pub ctx: Ctx,
    /// The store itself; the services use the context's, which wraps it.
    pub store: Arc<Store>,
    pub context: Arc<Context>,
    /// What the ports answer.
    pub recording: Arc<Recording>,
    pub time: Time,
    pub hooks: Hooks,
    fixture: &'static Fixture,
}

/// Notes the functions of other features that a call uses, in order. Its clones share the notes.
#[derive(Clone, Default)]
pub struct Hooks(Arc<Mutex<Vec<Object>>>);

impl Hooks {
    pub fn note(&self, hook: &str, args: Object) {
        self.0.lock().unwrap_or_else(PoisonError::into_inner).push(obj! { "hook" => hook, "args" => args });
    }

    /// The calls as [`Case::hooks`] holds the recorded ones, without their answers.
    pub fn all(&self) -> Vec<Object> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner).clone()
    }
}

/// What a call answered.
pub enum Answer {
    /// A record of the kind, whose members come in the recorded order.
    Record(Kind, Object),
    /// Any other answer. The order of its members says nothing.
    Value(Value),
}

impl World {
    /// The world of a recorded call on a table of the test's own; None skips the test.
    pub async fn start(fixture: &'static Fixture, case: &Case) -> Option<World> {
        World::start_with(fixture, case, |dependencies| dependencies).await
    }

    /// The same, where `change` puts something of the test's own in the place of a dependency, such as a store around the
    /// canonical one.
    pub async fn start_with(
        fixture: &'static Fixture,
        case: &Case,
        change: impl FnOnce(Dependencies) -> Dependencies,
    ) -> Option<World> {
        let table = Arc::new(Table::create().await?);
        Some(World::on(table, fixture, case, change).await)
    }

    /// The world of a recorded call on this table, which then holds nothing of a call before it.
    async fn on(
        table: Arc<Table>,
        fixture: &'static Fixture,
        case: &Case,
        change: impl FnOnce(Dependencies) -> Dependencies,
    ) -> World {
        table.replace(&fixture.documents(case.before)).await;
        let store = apitest::store(&table);
        let ctx = Ctx::background();
        save_secrets(&ctx, &store, fixture.secrets(case)).await;

        let time = Time::new(case.now);
        let recording = Arc::new(Recording::new(fixture, case, table.clone(), store.clone(), time.clone()));
        let noting = recording.clone();
        let note = Arc::new(move |difference| noting.note(difference));
        let trackers = Trackers { capabilities: case.capabilities.clone(), note };
        let clock = time.clone();
        let dependencies = Dependencies {
            source: Some(recording.clone()),
            events: Some(Arc::new(trackers)),
            runner: Some(recording.clone()),
            clock: Arc::new(move || clock.now()),
            ..Dependencies::new(store.clone())
        };
        let dependencies = change((fixture.rules.configure)(dependencies));
        let context = Context::new(dependencies).expect("the context of a recorded call");
        World { table, ctx, store, context: Arc::new(context), recording, time, hooks: Hooks::default(), fixture }
    }

    /// Changes the records of the kinds a call reads or writes, each at the revision it has.
    pub async fn edit(&self, mut edit: impl FnMut(Kind, &mut Object)) {
        let mut changed = Vec::new();
        for (kind, mut record) in self.records().await.all() {
            let before = record.to_json();
            edit(kind, &mut record);
            let json = record.to_json();
            if json != before {
                let revision = record.number("revision").unwrap_or_default() as i64;
                let (id, project_id) = (record.text("id"), record.text("projectId"));
                changed.push(Document::new(kind, &id, &project_id, revision, &json));
            }
        }
        self.table.seed(&State { documents: changed, ..State::default() }).await;
    }

    /// The store's records of the kinds a call reads or writes.
    pub async fn records(&self) -> Records {
        records(&self.store, self.fixture.rules.kinds).await
    }

    /// The user as the store holds it, or one with nothing but the id.
    pub async fn user(&self, id: &str) -> User {
        let stored = self.store.get(&self.ctx, Kind::Users, id).await.expect("the store's user");
        let decoded = stored.map(|raw| cstore::decode(&raw).expect("a stored user"));
        decoded.unwrap_or_else(|| User { id: id.to_owned(), ..User::default() })
    }

    /// How what came of the call differs from what was recorded: the failure alone when it is another one; otherwise the
    /// questions to the ports, the records, the audit entries, the hooks noted in [`World::hooks`] and the answer.
    ///
    /// What a provider answered is kept in the order its members came in, which says nothing: a pull request's remote and
    /// a receipt's result are compared without it.
    pub async fn differences(&self, case: &Case, result: &Result<Answer>) -> Vec<String> {
        let mut differences = self.recording.differences();
        let mut differ = |what: &str, got: &str, wanted: &str| {
            if got != wanted {
                differences.push(format!("{what}:\n got {got}\nwant {wanted}"));
            }
            got == wanted
        };
        let (outcome, kind) = outcome(result);
        if !differ("outcome", &outcome, case.failure.as_deref().unwrap_or("an answer")) {
            return differences;
        }
        if let Some(recorded) = &case.kind {
            differ("kind of failure", kind, recorded);
        }

        let Rules { kinds, .. } = self.fixture.rules;
        let recorded = self.fixture.records(case.after).map(without_provider_order);
        let after = self.records().await.map(without_provider_order);
        let ids = RenamedIds::between(kinds, &self.fixture.records(case.before), &after, &recorded);
        let named = |texts: Vec<String>| ids.applied(&texts.join("\n"));

        differ("hooks", &named(hook_lines(&self.hooks.all())), &hook_lines(&case.hooks).join("\n"));
        if let Some(audits) = &case.audits {
            differ(
                "audit entries",
                &named(self.audits(audits).await),
                &self.recorded_audits(case, audits).join("\n"),
            );
            match result {
                Ok(Answer::Record(kind, record)) => {
                    let json = ids.applied(&without_provider_order(*kind, &record.to_json()));
                    differ("answer", &json, &without_provider_order(*kind, &case.result.to_json()));
                }
                Ok(Answer::Value(value)) => {
                    let value = if value.is_undefined() { &Value::Null } else { value };
                    differ("answer", &ids.applied(&sorted_json(value)), &sorted_json(&case.result));
                }
                Err(_) => {}
            }
        }
        differences.extend(after.renamed(&ids).differences(&recorded, kinds));
        differences
    }

    /// The audit entries of every project in their order; the projects in the recorded order, and then the others.
    async fn audits(&self, recorded: &[Object]) -> Vec<String> {
        let mut projects: Vec<String> = Vec::new();
        let held = self.records().await;
        let held = held.of(Kind::Projects).map(|(id, _)| id.to_owned());
        for project in recorded.iter().map(|entry| entry.text("projectId")).chain(held) {
            if !projects.contains(&project) {
                projects.push(project);
            }
        }
        let mut lines = Vec::new();
        for project in projects {
            let entries = self.store.history(&self.ctx, &project, 0, PAGE_SIZE).await.expect("the audit entries");
            lines.extend(entries.into_iter().map(|entry| {
                format!("{project} {} {} {} {}", entry.actor_id, entry.action, entry.target_id, entry.at)
            }));
        }
        lines
    }

    fn recorded_audits(&self, case: &Case, audits: &[Object]) -> Vec<String> {
        let own = self.fixture.rules.own_actions.filter(|_| case.met_changes());
        let is_own = |entry: &&Object| own.is_none_or(|own| own.contains(&&*entry.text("action")));
        let line = |entry: &Object| {
            let [project, actor, action, target] =
                ["projectId", "actorId", "action", "targetId"].map(|member| entry.text(member));
            format!("{project} {actor} {action} {target} {}", entry.number("at").unwrap_or_default())
        };
        audits.iter().filter(is_own).map(line).collect()
    }
}

/// Makes every recorded call that `keep` selects again through `call`, and answers what came out differently, each text
/// beginning with the call's place in the fixture, its test and its name ([`World::differences`]).
///
/// It runs as [`replay`](crate::replay()) does, and like it finds nothing without a local DynamoDB.
pub async fn replay(
    fixture: &'static Fixture,
    keep: impl Fn(&Case) -> bool,
    call: impl AsyncFn(&Case, &World) -> Result<Answer> + Sync,
) -> Vec<String> {
    let cases = fixture.cases.iter().enumerate().filter(|(_, case)| keep(case)).collect();
    on_threads(cases, async |table, (at, case)| {
        let world = World::on(table, fixture, case, |dependencies| dependencies).await;
        let result = call(case, &world).await;
        let differences = world.differences(case, &result).await;
        differences.into_iter().map(|text| format!("#{at} {} / {}: {text}", case.test, case.call)).collect()
    })
    .await
}

/// The outcome in the words of the recording, and what kind of failure it is.
fn outcome(result: &Result<Answer>) -> (String, &'static str) {
    let Err(error) = result else { return ("an answer".to_owned(), "") };
    if let Some(failure) = error.find::<Failure>() {
        let is_infrastructure = error.find::<InfrastructureFailure>().is_some();
        return (failure.code.to_string(), if is_infrastructure { "infrastructure" } else { "domain" });
    }
    let kind = match error.find::<TemplateError>() {
        Some(TemplateError::Parse) => "template:parse",
        Some(TemplateError::Render) => "template:render",
        None if error.find::<WorkDetached>().is_some() => "detached",
        None => "thrown",
    };
    ("thrown".to_owned(), kind)
}

fn hook_lines(hooks: &[Object]) -> Vec<String> {
    let line = |hook: &Object| format!("{} {}", hook.text("hook"), sorted_json(hook.member("args")));
    hooks.iter().map(line).collect()
}

/// The record with the members of what a provider answered in the order of their names, for [`Records::map`].
pub fn without_provider_order(kind: Kind, json: &str) -> String {
    let Ok(Value::Object(mut record)) = jsjson::parse(json) else { return json.to_owned() };
    match kind {
        Kind::Pulls | Kind::Examples => {
            if let Some(remote) = record.get_mut("remote") {
                *remote = super::sorted(remote);
            }
        }
        Kind::Operations => {
            if let Some(Ok(result)) = record.string("result").map(jsjson::parse) {
                record.set("result", sorted_json(&result));
            }
        }
        _ => {}
    }
    record.to_json()
}
