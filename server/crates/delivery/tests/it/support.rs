//! The recorded calls of the delivery service in `testdata/typescript-delivery-services.json.gz`, and the service they
//! are made on again.

use std::collections::HashMap;
use std::sync::{Arc, LazyLock};

use async_trait::async_trait;
use base::Result;
use cstore::{FileChange, Operation, Pull, Run, User, WorkRequest, WriteSettlementOutcome};
use ctx::Ctx;
use delivery::{Delivery, DeliveryObserver, IntegrateInput, RepairInput, SettleWriteInput, TicketWaits};
use jsjson::{Object, Value, format_number, obj};
use platform::Dependencies;
use ports::STOPPED_ADMISSION_MS;
use projects::DecisionApprovals;
use records::Entry;
use replaytest::ports::{Answer, Case, Fixture, Hooks, Recording, Rules, World};
use store::Kind;

pub static FIXTURE: LazyLock<Fixture> = LazyLock::new(|| {
    let rules = Rules {
        kinds: &[
            Kind::Users,
            Kind::Memberships,
            Kind::Projects,
            Kind::Profiles,
            Kind::Baselines,
            Kind::Ontologies,
            Kind::Requests,
            Kind::Decisions,
            Kind::Runs,
            Kind::Pulls,
            Kind::Operations,
            Kind::Evolutions,
            Kind::TicketStatuses,
            Kind::TicketReviews,
        ],
        created: &[Kind::Pulls, Kind::Operations],
        own_actions: Some(&[
            "external.admitted",
            "publication.recorded",
            "external.settled_not_applied",
            "external.settled_rewritten",
            "external.settled_unidentified",
            "baseline.publication_recorded",
            "pull.integrated",
            "pull.ci_repaired",
        ]),
        configure: |dependencies| Dependencies {
            decision_basis: Some(Arc::new(requests::relevant_decision_basis)),
            ..dependencies
        },
        asked: without_enforcement,
    };
    Fixture::read(include_bytes!("../../testdata/typescript-delivery-services.json.gz"), rules)
});

/// The publication of an improvement request as its body was recorded. The body states since then how each point is
/// enforced and how many only a guidance sentence enforces; `improvement_bodies_state_how_each_point_is_enforced` holds
/// those lines, and here they only have to be there.
fn without_enforcement(operation: &str, input: String) -> String {
    if operation != "publish" || !input.contains("Milo 팩토리 마일로 루프의 개선 요청입니다.") {
        return input;
    }
    let counted = r"\n지침 문장만으로 고친 개선점: ";
    let (before, after) = input.split_once(counted).expect("the count of points only guidance enforces");
    let (count, after) = after.split_once(r"개\n").expect("the count's unit");
    assert!(count.parse::<u32>().is_ok(), "{count:?} is no count");
    ["등록 검사", "하네스 검사", "지침 문장"].iter().fold(format!(r"{before}\n{after}"), |input, enforcement| {
        input.replace(&format!(r" · 강제 방식: {enforcement}\n"), r"\n")
    })
}

/// The delivery service over a world, with ticket waits as recorded and with hooks that note their calls in the world.
pub struct Services<'a> {
    world: &'a World,
    pub delivery: Arc<Delivery>,
    _observer: Arc<Observer>,
}

impl Services<'_> {
    pub fn of<'a>(world: &'a World, case: &Case) -> Services<'a> {
        let delivery = delivery_over(world, case);
        let observer = Arc::new(Observer(world.hooks.clone()));
        delivery.observe(Arc::downgrade(&observer) as _);
        Services { world, delivery, _observer: observer }
    }

    /// Makes the recorded call again.
    pub async fn call(&self, case: &Case) -> Result<Answer> {
        call(case, self.world, &self.delivery).await
    }
}

fn delivery_over(world: &World, case: &Case) -> Arc<Delivery> {
    let answers = case.waits.iter().map(|wait| {
        (at_revision(&wait.text("request"), wait.number("revision").unwrap_or_default()), wait.truthy("waits"))
    });
    let waits = RecordedWaits { answers: answers.collect(), recording: world.recording.clone() };
    let approvals = DecisionApprovals::new(world.context.clone());
    Arc::new(Delivery::new(world.context.clone(), Arc::new(approvals), Arc::new(waits)))
}

/// Whether a request waits for its ticket, as recorded for each revision of it.
struct RecordedWaits {
    answers: HashMap<String, bool>,
    recording: Arc<Recording>,
}

fn at_revision(request: &str, revision: f64) -> String {
    format!("{request}@{}", format_number(revision))
}

#[async_trait]
impl TicketWaits for RecordedWaits {
    async fn waits_for_ticket(&self, _: &Ctx, request: &WorkRequest) -> Result<bool> {
        let asked = at_revision(&request.id, request.revision);
        let waits = self.answers.get(&asked).copied();
        if waits.is_none() {
            self.recording.note(format!("whether {asked} waits for its ticket was not asked"));
        }
        Ok(waits.unwrap_or_default())
    }
}

struct Observer(Hooks);

#[async_trait]
impl DeliveryObserver for Observer {
    async fn release_tier_label(&self, _: &Ctx, actor: &User, pull: &Entry<Pull>) -> Result<()> {
        self.0.note("releaseTierLabel", obj! { "actor" => &actor.id, "pull" => &pull.value.id });
        Ok(())
    }

    async fn merged(&self, _: &Ctx, pull: &Entry<Pull>, is_first: bool) -> Result<()> {
        self.0.note("onMerged", obj! { "pull" => &pull.value.id, "first" => is_first });
        Ok(())
    }

    fn run_ended(&self, run: &Entry<Run>) {
        self.0.note("onEnded", obj! { "run" => &run.value.id });
    }
}

async fn call(case: &Case, world: &World, delivery: &Arc<Delivery>) -> Result<Answer> {
    let args = &case.args;
    let project = &args.text("projectId");
    let run = &args.text("runId");
    let actor = &world.user(&args.text("actor")).await;
    let ctx = &world.ctx;
    let no_input = Object::new();
    let input = args.object("input").unwrap_or(&no_input);
    let round: Option<Run> = input.object("round").map(|round| read(&round.clone().into()));
    let round = round.as_ref();
    let pull = match &*case.call {
        "publishRun" => Some(delivery.publish_run(ctx, actor, project, run).await?),
        "settleRun" => Some(delivery.settle_run(ctx, actor, project, run).await?),
        "publishImprovement" => delivery.publish_improvement(ctx, actor, project, run).await?,
        "settleImprovement" => delivery.settle_improvement(ctx, actor, project, run).await?,
        "publishBaseline" => {
            let revision = args.number("revision").unwrap_or_default();
            Some(delivery.publish_baseline(ctx, actor, project, &args.text("baselineId"), revision).await?)
        }
        "settleBaseline" => Some(delivery.settle_baseline(ctx, actor, project, &args.text("baselineId")).await?),
        "refresh" => Some(delivery.refresh(ctx, actor, project, &args.text("pullId")).await?),
        "settleCommit" => delivery.settle_commit(ctx, actor, project, &args.text("operationId")).await?,
        "integrate" => {
            let input = IntegrateInput {
                target_sha: &input.text("targetSha"),
                changes: &changes(input),
                is_repair: input.truthy("repair"),
                round,
            };
            Some(delivery.integrate(ctx, actor, project, &args.text("pullId"), input).await?)
        }
        "repair" => {
            let input = RepairInput { changes: &changes(input), round };
            Some(delivery.repair(ctx, actor, project, &args.text("pullId"), input).await?)
        }
        "settleWrite" => {
            let input = SettleWriteInput {
                revision: input.number("revision").unwrap_or_default(),
                reason: &input.text("reason"),
                outcome: WriteSettlementOutcome::parse(&input.text("outcome")),
            };
            let receipt = delivery.settle_write(ctx, actor, project, &args.text("operationId"), input).await?;
            return Ok(Answer::Record(Kind::Operations, receipt.object().clone()));
        }
        "endsWithBatch" => {
            let receipt: Operation = read(args.member("receipt"));
            return Ok(Answer::Value(delivery.ends_with_batch(ctx, &receipt).await?.into()));
        }
        call => panic!("an unknown call {call}"),
    };
    Ok(pull.map_or(Answer::Value(Value::Null), |pull| Answer::Record(Kind::Pulls, pull.object().clone())))
}

fn read<T: serde::de::DeserializeOwned>(value: &Value) -> T {
    jsjson::from_value(value.clone()).expect("a recorded argument")
}

fn changes(input: &Object) -> Vec<FileChange> {
    read(input.member("changes"))
}

/// Whether the call settled a write as not applied.
pub fn settled_as_not_applied(case: &Case) -> bool {
    let outcome = case.args.object("input").map(|input| input.text("outcome")).unwrap_or_default();
    case.call == "settleWrite" && case.failure.is_none() && matches!(&*outcome, "" | "not_applied")
}

/// Whether the record is the receipt that a settlement is about, of a write whose outcome is unknown.
pub fn is_unknown_receipt(case: &Case, kind: Kind, record: &Object) -> bool {
    kind == Kind::Operations
        && record.text("id") == case.args.text("operationId")
        && record.text("state") == "unknown"
}

/// Makes the unknown receipt that a call settled as not applied old enough to be settled. The recorded service settled
/// one at once, which the contract no longer allows.
pub async fn age_settled_receipt(case: &Case, world: &World) {
    if !settled_as_not_applied(case) {
        return;
    }
    let latest = (case.now - STOPPED_ADMISSION_MS) as f64;
    world
        .edit(|kind, record| {
            if is_unknown_receipt(case, kind, record) && record.number("updatedAt") > Some(latest) {
                record.set("updatedAt", latest);
            }
        })
        .await;
}
