//! The recorded calls of tier processing in `testdata/typescript-automation.json.gz`, and the services they are made on
//! again.

use std::sync::atomic::{AtomicBool, Ordering::SeqCst};
use std::sync::{Arc, LazyLock};

use async_trait::async_trait;
use base::Result;
use cruntime::ModelCall;
use cstore::{Pull, Run, User};
use ctx::Ctx;
use delivery::{Delivery, DeliveryObserver};
use jsjson::{Object, Value, obj, to_value};
use landing::Landing;
use platform::Dependencies;
use ports::ModelCallRound;
use projects::DecisionApprovals;
use records::Entry;
use replaytest::Time;
use replaytest::ports::{Case, Fixture, Hooks, Rules, World};
use runs::{ExecutionEnd, RunFollower, Runs};
use serde::Deserialize;
use serde::de::DeserializeOwned;
use store::{Kind, Store, atomic};

use crate::{Automation, Deliveries, PolicyRef, ValidationObserver};

pub const RULES: Rules = Rules {
    kinds: &[
        Kind::Users,
        Kind::Memberships,
        Kind::Reviewers,
        Kind::Projects,
        Kind::Profiles,
        Kind::Baselines,
        Kind::Ontologies,
        Kind::Requests,
        Kind::Decisions,
        Kind::Runs,
        Kind::Pulls,
        Kind::Examples,
        Kind::Policies,
        Kind::Operations,
        Kind::ControlJobs,
        Kind::Evolutions,
        Kind::TicketStatuses,
        Kind::TicketReviews,
        Kind::EventConnections,
    ],
    created: &[Kind::Pulls, Kind::Operations, Kind::Runs, Kind::Examples, Kind::Policies],
    own_actions: None,
    configure: |dependencies| Dependencies {
        decision_basis: Some(Arc::new(requests::relevant_decision_basis)),
        ..dependencies
    },
    asked: |_, input| input,
};

pub static FIXTURE: LazyLock<Fixture> = LazyLock::new(|| {
    let mut fixture = Fixture::read(include_bytes!("../../testdata/typescript-automation.json.gz"), RULES);
    fixture.cases.iter_mut().for_each(with_metadata_rounds);
    fixture
});

/// The recorded rounds held the text of the messages, which a round's record no longer carries.
fn with_metadata_rounds(case: &mut Case) {
    if let Some(round) = case.args.get_mut("round") {
        keep_metadata(round);
    }
    let told = case.runner.iter_mut().flat_map(|call| &mut call.lifecycle);
    told.filter_map(|event| event.get_mut("round")).for_each(keep_metadata);
    for hook in case.hooks.iter_mut().filter(|hook| hook.text("hook") == "onValidationRound") {
        let args = hook.object_mut("args").expect("what the hook got");
        args.get_mut("round").into_iter().for_each(keep_metadata);
        // The hook got the whole policy, of which it reads these.
        let policy = args.object("policy").expect("the round's policy");
        let read = ["id", "projectId", "revision"].map(|member| (member, policy.member(member).clone()));
        args.set("policy", read.into_iter().collect::<Object>());
    }
}

/// Puts the length of each part of a message in the place of its text.
fn keep_metadata(round: &mut Value) {
    fn items<'a>(object: &'a mut Object, member: &str) -> impl Iterator<Item = &'a mut Object> {
        let items = object.get_mut(member).and_then(Value::as_array_mut);
        items.into_iter().flatten().filter_map(Value::as_object_mut)
    }
    let Some(round) = round.as_object_mut() else { return };
    for call in items(round, "calls") {
        if let Some(is_omitted) = call.delete("contentOmitted") {
            call.set("messagesOmitted", is_omitted);
        }
        for side in ["input", "output"] {
            for part in items(call, side).flat_map(|message| items(message, "parts")) {
                for text in ["content", "arguments", "response"] {
                    if let Some(length) = part.string(text).map(|text| text.length()) {
                        part.delete(text);
                        part.set("length", length);
                    }
                }
            }
        }
    }
}

/// The recorded `call` of the first test whose name contains `test` that `keep` accepts.
pub fn find(test: &str, call: &str, keep: impl Fn(&Case) -> bool) -> &'static Case {
    let mut cases = FIXTURE.cases.iter();
    cases
        .find(|case| case.call == call && case.test.contains(test) && keep(case))
        .unwrap_or_else(|| panic!("no recorded {call} call in {test:?}"))
}

/// The case without its recorded answers: the test plays the provider and the runner.
pub fn unanswered(case: &Case) -> Case {
    Case { source: Vec::new(), runner: Vec::new(), ..case.clone() }
}

/// What came after the case: a call on the records it left, whose answers the test plays.
pub fn after(case: &Case) -> Case {
    Case { before: case.after, ..unanswered(case) }
}

/// Tier processing over a world, wired as the server does, with observers that note what they are told in the world.
pub struct Services {
    pub automation: Arc<Automation>,
    pub delivery: Arc<Delivery>,
    observer: Arc<Observer>,
}

impl Services {
    /// The services of the recorded call. They fail the records it failed, and judge as it did.
    pub fn of(world: &World, case: &Case) -> Services {
        let services = Services::over(world, |delivery| delivery);
        services.automation.seams.fail_records(&case.faults);
        services.automation.seams.leave_strengths_out();
        services
    }

    /// The services as they are, with what `deliveries` makes of the delivery that tier processing asks.
    pub fn over(world: &World, deliveries: impl FnOnce(Arc<Delivery>) -> Arc<dyn Deliveries>) -> Services {
        let context = &world.context;
        let approvals = Arc::new(DecisionApprovals::new(context.clone()));
        let runs = Runs::new(context.clone(), approvals.clone());
        let delivery = Arc::new(Delivery::new(context.clone(), approvals, runs.clone()));
        let landing = Landing::new(context.clone(), delivery.clone(), runs.clone(), runs.clone());
        let deliveries = deliveries(delivery.clone());
        let automation =
            Automation::new(context.clone(), deliveries, runs.clone(), Arc::new(landing), runs.clone());
        let automation = Arc::new(automation);
        let hooks = world.hooks.clone();
        let observer =
            Arc::new(Observer { automation: automation.clone(), hooks, records_merges: AtomicBool::default() });
        delivery.observe(Arc::downgrade(&observer) as _);
        runs.follow(Arc::downgrade(&observer) as _);
        automation.observe_validations(Arc::downgrade(&observer) as _);
        Services { automation, delivery, observer }
    }

    /// Follows every observed merge from now on with who merged it, as the server does.
    pub fn record_merges(&self) {
        self.observer.records_merges.store(true, SeqCst);
    }
}

struct Observer {
    automation: Arc<Automation>,
    hooks: Hooks,
    records_merges: AtomicBool,
}

#[async_trait]
impl DeliveryObserver for Observer {
    async fn release_tier_label(&self, ctx: &Ctx, actor: &User, pull: &Entry<Pull>) -> Result<()> {
        self.automation.release_tier_label(ctx, actor, &pull.value).await
    }

    async fn merged(&self, ctx: &Ctx, pull: &Entry<Pull>, is_first: bool) -> Result<()> {
        self.hooks.note("onMerged", obj! { "pull" => &pull.value.id, "first" => is_first });
        if self.records_merges.load(SeqCst) {
            self.automation.record_merge(ctx, &pull.value.id).await?;
        }
        Ok(())
    }

    fn run_ended(&self, run: &Entry<Run>) {
        self.hooks.note("onEnded", obj! { "run" => &run.value.id });
    }
}

impl RunFollower for Observer {
    fn execution_ended(&self, run: &Run, _: ExecutionEnd) {
        self.hooks.note("runs.onEnded", obj! { "run" => &run.id });
    }
}

#[async_trait]
impl ValidationObserver for Observer {
    async fn validation_round(
        &self,
        _: &Ctx,
        policy: &PolicyRef,
        example_ids: &[String],
        round: &ModelCallRound,
    ) -> Result<()> {
        let ModelCallRound { work_id, model, calls, interrupted } = round;
        let policy = obj! { "id" => &policy.id, "projectId" => &policy.project_id, "revision" => policy.revision };
        let round = obj! {
            "workId" => work_id,
            "model" => Value::or_null(model.as_ref()),
            "calls" => to_value(calls).expect("the calls' JSON"),
            "interrupted" => *interrupted,
        };
        let args = obj! { "policy" => policy, "exampleIds" => example_ids, "round" => round };
        self.hooks.note("onValidationRound", args);
        Ok(())
    }
}

/// The records of a world as another caller reads and writes them, also while one of the service's calls is on its way.
#[derive(Clone)]
pub struct Shared {
    ctx: Ctx,
    store: Arc<Store>,
    time: Time,
}

impl Shared {
    pub fn of(world: &World) -> Shared {
        Shared { ctx: Ctx::background(), store: world.store.clone(), time: world.time.clone() }
    }

    pub fn now(&self) -> i64 {
        self.time.now()
    }

    pub async fn object(&self, kind: Kind, id: &str) -> Object {
        let raw = self.store.require(&self.ctx, kind, id).await.expect("a stored record");
        raw.object().expect("a record is an object")
    }

    pub async fn objects(&self, kind: Kind, project_id: &str) -> Vec<Object> {
        let raws = self.store.list(&self.ctx, kind, Some(project_id)).await.expect("the records");
        raws.iter().map(|raw| raw.object().expect("a record is an object")).collect()
    }

    /// Writes the record as `edit` leaves it, as its next revision.
    pub async fn change(&self, kind: Kind, id: &str, edit: impl Fn(&mut Object) + Sync) {
        let edit = &edit;
        let written = atomic(&*self.store, &self.ctx, |ctx| async move {
            let mut record = self.store.require(&ctx, kind, id).await?.object().expect("a record is an object");
            let revision = record.number("revision").expect("a record's revision") as i64;
            edit(&mut record);
            self.store.put(&ctx, kind, record.to_json().into(), revision).await
        });
        written.await.expect("the record is written");
    }

    /// Writes a new record with these members.
    pub async fn add(&self, kind: Kind, id: &str, project_id: &str, members: Object) {
        let now = self.now();
        let mut record = obj! {
            "id" => id, "projectId" => project_id, "revision" => 0, "createdAt" => now, "updatedAt" => now
        };
        record.extend(members.iter());
        let record = &record.to_json();
        let written = atomic(&*self.store, &self.ctx, |ctx| async move {
            self.store.put(&ctx, kind, record.as_str().into(), 0).await
        });
        written.await.expect("the record is written");
    }

    /// Adds an enabled user with the name who contributes to the project.
    pub async fn add_contributor(&self, project_id: &str, name: &str) {
        let user = obj! { "name" => name, "operator" => false, "enabled" => true };
        self.add(Kind::Users, name, "installation", user).await;
        let membership = obj! { "userId" => name, "role" => "contributor" };
        let id = platform::membership_id(project_id, name);
        self.add(Kind::Memberships, &id, project_id, membership).await;
    }
}

/// The recorded record as the store kept it.
pub fn entry<T: cstore::Document>(value: &Value) -> Entry<T> {
    Entry::read(value.to_json().into()).expect("a recorded record")
}

pub fn read<T: DeserializeOwned>(value: &Value) -> T {
    jsjson::from_value(value.clone()).expect("a recorded argument")
}

pub fn round(value: &Value) -> ModelCallRound {
    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct Round {
        work_id: String,
        model: Option<String>,
        calls: Vec<ModelCall>,
        interrupted: bool,
    }
    let Round { work_id, model, calls, interrupted } = read(value);
    ModelCallRound { work_id, model, calls, interrupted }
}
