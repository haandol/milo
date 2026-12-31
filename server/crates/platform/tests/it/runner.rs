use std::collections::HashSet;
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use base::Result;
use cruntime::{RuntimeCheckResult, RuntimeDiscard, RuntimeReviewResult};
use ctx::Ctx;
use domain::{Code, fail};
use jsjson::{Object, Value, obj};
use platform::Dependencies;
use ports::{
    CheckedReadiness, CollectedRounds, Lifecycle, Observation, Recovery, Runner, ToolReadiness, Unsupported,
    WorkResult, WorkspaceOwner, contract_check, contract_discard_hook, contract_review, contract_work,
};

use crate::support::{Memory, code, context};

/// Records what it is sent, and does nothing.
#[derive(Default)]
struct Recording {
    sent: Mutex<Vec<Value>>,
    /// Which of the optional operations it was asked for.
    asked: Mutex<Vec<&'static str>>,
}

impl Recording {
    fn record<T>(&self, input: Object) -> Result<T> {
        self.sent.lock().unwrap().push(input.into());
        fail(Code::NotReady)
    }

    fn answer<T>(&self, operation: &'static str) -> Result<T> {
        self.asked.lock().unwrap().push(operation);
        fail(Code::NotReady)
    }
}

#[async_trait]
impl Runner for Recording {
    async fn readiness(&self, _: &Ctx) -> Result<ToolReadiness> {
        self.answer("readiness")
    }

    async fn perform(&self, _: &Ctx, input: Object, _: &Lifecycle) -> Result<WorkResult> {
        self.record(input)
    }

    async fn assess(&self, _: &Ctx, input: Object, _: &Lifecycle) -> Result<RuntimeReviewResult> {
        self.record(input)
    }

    async fn check(&self, _: &Ctx, input: Object, _: &Lifecycle) -> Result<RuntimeCheckResult> {
        self.record(input)
    }

    async fn recover(&self, _: &Ctx, _: &HashSet<String>, _: CollectedRounds) -> Result<Recovery> {
        self.answer("recover")
    }

    async fn sweep(&self, _: &Ctx, _: &HashSet<String>, _: i64, _: CollectedRounds) -> Result<()> {
        self.answer("sweep")
    }

    async fn observe(&self, _: &Ctx, _: &str, _: CollectedRounds) -> Result<Observation> {
        self.answer("observe")
    }

    async fn cancel(&self, _: &Ctx, _: &str, _: CollectedRounds) -> Result<bool> {
        self.answer("cancel")
    }

    async fn recorded_readiness(&self, _: &Ctx) -> Result<Option<CheckedReadiness>> {
        self.answer("recorded_readiness")
    }

    async fn discard_workspace(&self, _: &Ctx, _: &WorkspaceOwner, hook: Option<Object>) -> Result<RuntimeDiscard> {
        match hook {
            Some(hook) => self.record(hook),
            None => self.answer("discard_workspace"),
        }
    }
}

/// A runner that does only what every runner must.
struct Least;

#[async_trait]
impl Runner for Least {
    async fn readiness(&self, _: &Ctx) -> Result<ToolReadiness> {
        unimplemented!()
    }

    async fn perform(&self, _: &Ctx, _: Object, _: &Lifecycle) -> Result<WorkResult> {
        unimplemented!()
    }

    async fn assess(&self, _: &Ctx, _: Object, _: &Lifecycle) -> Result<RuntimeReviewResult> {
        unimplemented!()
    }

    async fn check(&self, _: &Ctx, _: Object, _: &Lifecycle) -> Result<RuntimeCheckResult> {
        unimplemented!()
    }

    async fn recover(&self, _: &Ctx, _: &HashSet<String>, _: CollectedRounds) -> Result<Recovery> {
        unimplemented!()
    }
}

fn owner() -> WorkspaceOwner {
    WorkspaceOwner { project_id: "p-1".to_owned(), request_id: "r-1".to_owned() }
}

fn rounds() -> CollectedRounds {
    Arc::new(|_, _| {})
}

fn runner(runner: Arc<dyn Runner>) -> Arc<dyn Runner> {
    let store = Arc::new(Memory::default());
    context(Dependencies { runner: Some(runner), ..Dependencies::new(store) }).runner.unwrap()
}

#[tokio::test]
async fn a_runner_is_sent_only_what_the_contract_defines() {
    let recording = Arc::new(Recording::default());
    let runner = runner(recording.clone());
    let (ctx, lifecycle) = (Ctx::background(), Lifecycle::default());
    let work = obj! { "decisions" => Vec::<Value>::new(), "remainingMs" => 1000, "internal" => "not sent" };
    let review = obj! {
        "pull" => obj! { "remoteId" => "7" }, "remainingMs" => 5, "scope" => "kept last", "internal" => "not sent",
    };
    let check = obj! { "remainingMs" => 5, "internal" => "not sent" };
    let hook = obj! { "hook" => "before_remove", "internal" => "not sent" };
    let owner = owner();

    assert!(runner.perform(&ctx, work.clone(), &lifecycle).await.is_err());
    assert!(runner.assess(&ctx, review.clone(), &lifecycle).await.is_err());
    assert!(runner.check(&ctx, check.clone(), &lifecycle).await.is_err());
    assert!(runner.discard_workspace(&ctx, &owner, Some(hook.clone())).await.is_err());

    let expected: Value =
        [contract_work(work), contract_review(review), contract_check(check), contract_discard_hook(hook)]
            .into_iter()
            .collect();
    let sent = Value::from(recording.sent.lock().unwrap().clone()).to_json();
    assert_eq!(sent, expected.to_json());
    assert!(!sent.contains("internal") && sent.contains("remainingMs"), "{sent}");
}

#[tokio::test]
async fn a_runners_other_operations_are_its_own() {
    let recording = Arc::new(Recording::default());
    let full = runner(recording.clone());
    let (ctx, followed) = (Ctx::background(), HashSet::new());
    let owner = owner();
    assert_eq!(code(&full.readiness(&ctx).await), Some(Code::NotReady));
    assert_eq!(code(&full.recover(&ctx, &followed, rounds()).await), Some(Code::NotReady));
    assert_eq!(code(&full.sweep(&ctx, &followed, 1, rounds()).await), Some(Code::NotReady));
    assert_eq!(code(&full.observe(&ctx, "run-1", rounds()).await), Some(Code::NotReady));
    assert_eq!(code(&full.cancel(&ctx, "work-1", rounds()).await), Some(Code::NotReady));
    assert_eq!(code(&full.recorded_readiness(&ctx).await), Some(Code::NotReady));
    assert_eq!(code(&full.discard_workspace(&ctx, &owner, None).await), Some(Code::NotReady));
    let asked = ["readiness", "recover", "sweep", "observe", "cancel", "recorded_readiness", "discard_workspace"];
    assert_eq!(*recording.asked.lock().unwrap(), asked);

    // What a runner cannot do stays apart from a failure.
    let least = runner(Arc::new(Least));
    let swept = least.sweep(&ctx, &followed, 1, rounds()).await;
    assert!(swept.is_err_and(|error| error.has::<Unsupported>()));
    let observed = least.observe(&ctx, "run-1", rounds()).await;
    assert!(observed.is_err_and(|error| error.has::<Unsupported>()));
}
