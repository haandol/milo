//! External writes under their receipts.

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use apitest::store as canonical;
use async_trait::async_trait;
use base::{Error, Result, err};
use connectors::source::{Authority, CommitLimitExceeded};
use cstore::{Operation, OperationKind, OperationState};
use ctx::Ctx;
use domain::{Code, Failure};
use futures::FutureExt;
use futures::future::BoxFuture;
use jsjson::{Object, Value, obj};
use platform::StateStore;
use projects::{
    ExternalWrite, Receipt, may_have_applied, perform, read_back, receipt_id, release_unsent_operations, sequenced,
};
use store::{Boxed, Transactions, atomic};
use tokio::sync::Notify;

use crate::support::{ADMIN, World, at, recording};

/// What a test does at a point of a write, given how often the write came there.
type Hook = Box<dyn Fn(usize) -> BoxFuture<'static, Result<()>> + Send + Sync>;

/// A publication with a key, and a fingerprint and target of its own: it passes its guard, is sent, answers
/// `{sha: "written-<key>"}`, and no read establishes its outcome. A test changes what differs.
struct Publication {
    key: String,
    kind: OperationKind,
    fingerprint: String,
    intent: Option<Object>,
    tier_write: Option<Object>,
    read_only: bool,
    guard: Hook,
    may_begin: Hook,
    before_transmission: Hook,
    /// How many requests sending it takes, before each of which it asks the authority.
    requests: usize,
    /// What sending it answers once it is transmitted.
    answer: Result<Value>,
    /// What a read answers, given how often the write was sent.
    read: Box<dyn Fn(usize) -> Result<Option<Value>> + Send + Sync>,
    guarded: AtomicUsize,
    /// How often it was asked whether it may begin.
    begun: AtomicUsize,
    sent: AtomicUsize,
}

fn nothing() -> Hook {
    Box::new(|_| async { Ok(()) }.boxed())
}

fn fails(error: impl Into<Error>) -> Hook {
    let error = error.into();
    Box::new(move |_| std::future::ready(Err(error.clone())).boxed())
}

fn reads(value: impl Into<Value>) -> Box<dyn Fn(usize) -> Result<Option<Value>> + Send + Sync> {
    let value = value.into();
    Box::new(move |_| Ok(Some(value.clone())))
}

impl Publication {
    fn new(key: &str) -> Publication {
        Publication {
            key: key.to_owned(),
            kind: OperationKind::Publish,
            fingerprint: format!("fingerprint-{key}"),
            intent: None,
            tier_write: None,
            read_only: false,
            guard: nothing(),
            may_begin: nothing(),
            before_transmission: nothing(),
            requests: 1,
            answer: Ok(obj! { "sha" => format!("written-{key}") }.into()),
            read: Box::new(|_| Ok(None)),
            guarded: AtomicUsize::new(0),
            begun: AtomicUsize::new(0),
            sent: AtomicUsize::new(0),
        }
    }

    fn times_sent(&self) -> usize {
        self.sent.load(Ordering::SeqCst)
    }
}

#[async_trait]
impl ExternalWrite for Publication {
    type Outcome = Value;

    async fn guard(&self, _: &Ctx) -> Result<()> {
        (self.guard)(self.guarded.fetch_add(1, Ordering::SeqCst) + 1).await
    }

    async fn may_begin(&self, _: &Ctx) -> Result<()> {
        (self.may_begin)(self.begun.fetch_add(1, Ordering::SeqCst) + 1).await
    }

    async fn send(&self, ctx: &Ctx, authority: &dyn Authority) -> Result<Value> {
        (self.before_transmission)(1).await?;
        for _ in 0..self.requests {
            authority.check(ctx).await?;
        }
        self.sent.fetch_add(1, Ordering::SeqCst);
        self.answer.clone()
    }

    async fn read_back(&self, _: &Ctx) -> Result<Option<Value>> {
        (self.read)(self.times_sent())
    }

    fn kept(&self, outcome: &Value) -> Value {
        outcome.clone()
    }
}

impl World {
    async fn perform(&self, write: &Publication) -> Result<Value> {
        let receipt = Receipt {
            actor_id: ADMIN,
            project_id: &self.project,
            kind: write.kind,
            key: &write.key,
            target_id: &format!("target-{}", write.key),
            fingerprint: &write.fingerprint,
            intent: write.intent.as_ref(),
            tier_write: write.tier_write.as_ref(),
            read_only: write.read_only,
        };
        perform(&self.ctx, &self.context, &receipt, write).await
    }

    fn publication_receipt_id(&self, key: &str) -> String {
        receipt_id(&self.project, OperationKind::Publish, key)
    }

    async fn publication_receipt(&self, key: &str) -> records::Entry<Operation> {
        self.record(&self.publication_receipt_id(key)).await
    }

    async fn release(&self, admitted_before: f64) -> Vec<records::Entry<Operation>> {
        let released = release_unsent_operations(&self.ctx, &self.context, admitted_before).await;
        released.expect("the released receipts")
    }
}

/// The outcome of a write as the recording has it: its result, or the code of its public failure and whether it is a
/// refusal of the commit's size (`thrown` for any other failure).
fn outcome(answer: &Result<Value>) -> String {
    let outcome = match answer {
        Ok(result) if result.is_undefined() => obj! { "result" => Value::Null },
        Ok(result) => obj! { "result" => result },
        Err(error) => match error.find::<Failure>() {
            Some(failure) => {
                obj! { "code" => failure.code.as_str(), "limit" => error.has::<CommitLimitExceeded>() }
            }
            None => obj! { "code" => "thrown" },
        },
    };
    outcome.to_json()
}

/// The recorded scenarios, in the order they were recorded in one store.
fn scenarios(world: &World) -> Vec<(&'static str, Vec<Publication>)> {
    let read_back = || obj! { "sha" => "read-back" };
    let context = world.context.clone();
    vec![
        (
            "confirmed",
            vec![
                Publication::new("confirmed:1"),
                Publication { read: reads(read_back()), ..Publication::new("confirmed:1") },
                Publication { fingerprint: "other".to_owned(), ..Publication::new("confirmed:1") },
            ],
        ),
        (
            "failed before transmission",
            vec![
                Publication {
                    before_transmission: fails(Code::ProviderUnavailable),
                    ..Publication::new("unsent:1")
                },
                Publication::new("unsent:1"),
            ],
        ),
        (
            "unknown",
            vec![
                Publication { answer: Err(err!("connection reset")), ..Publication::new("unknown:1") },
                Publication::new("unknown:1"),
                Publication { read_only: true, read: reads(read_back()), ..Publication::new("unknown:1") },
            ],
        ),
        (
            "reconciled after an unclear send",
            vec![Publication {
                answer: Err(err!("timeout")),
                read: reads(read_back()),
                ..Publication::new("reconciled:1")
            }],
        ),
        (
            "reconcile fails after an unclear send",
            vec![Publication {
                answer: Err(err!("timeout")),
                read: Box::new(|_| Err(err!("read failed"))),
                ..Publication::new("unread:1")
            }],
        ),
        (
            "commit limit",
            vec![
                Publication { answer: Err(CommitLimitExceeded.into()), ..Publication::new("limit:1") },
                Publication::new("limit:1"),
            ],
        ),
        (
            "commit limit before transmission",
            vec![Publication {
                before_transmission: fails(CommitLimitExceeded),
                ..Publication::new("early-limit:1")
            }],
        ),
        (
            "tier write",
            vec![Publication {
                kind: OperationKind::TierLabel,
                tier_write: Some(obj! { "kind" => "tier_label", "tier" => "low" }),
                ..Publication::new("tier:1")
            }],
        ),
        (
            "intent",
            vec![Publication {
                intent: Some(obj! {
                    "logicalKey" => "logical",
                    "branch" => "milo/x",
                    "head" => Value::Null,
                    "base" => "b".repeat(40),
                    "changes" => Value::Array(Vec::new()),
                }),
                ..Publication::new("intent:1")
            }],
        ),
        ("read-only without a receipt", vec![Publication { read_only: true, ..Publication::new("read-only:1") }]),
        (
            "guard refuses admission",
            vec![Publication { guard: fails(Code::Forbidden), ..Publication::new("guarded:1") }],
        ),
        (
            "guard refuses transmission",
            vec![Publication {
                guard: Box::new(|time| async move { domain::ensure(time == 1, Code::Forbidden) }.boxed()),
                ..Publication::new("late-guard:1")
            }],
        ),
        (
            "released before transmission",
            vec![Publication {
                before_transmission: Box::new(move |_| {
                    let context = context.clone();
                    async move {
                        release_unsent_operations(&Ctx::background(), &context, f64::INFINITY).await?;
                        Ok(())
                    }
                    .boxed()
                }),
                ..Publication::new("released:1")
            }],
        ),
        ("undefined result", vec![Publication { answer: Ok(Value::Undefined), ..Publication::new("undefined:1") }]),
    ]
}

#[tokio::test]
async fn external_writes_leave_the_recorded_receipts() {
    let Some(world) = World::create().await else { return };
    let recording = recording();
    let recorded = recording.object("scenarios").unwrap();
    let scenarios = scenarios(&world);
    assert_eq!(scenarios.len(), recorded.len());
    for (name, writes) in &scenarios {
        let recorded = recorded.object(name).unwrap_or_else(|| panic!("no recorded scenario {name}"));
        let outcomes = recorded.array("outcomes").unwrap();
        assert_eq!(writes.len(), outcomes.len(), "{name}");
        for (step, (write, recorded)) in writes.iter().zip(outcomes).enumerate() {
            assert_eq!(outcome(&world.perform(write).await), recorded.to_json(), "{name}, step {step}");
        }
        let id = receipt_id(&world.project, writes[0].kind, &recorded.text("key"));
        let receipt = records::stored::<Operation>(&world.ctx, &*world.context.store, &id).await.unwrap();
        let receipt = receipt.map_or(Value::Null, |receipt| receipt.object().clone().into());
        assert_eq!(receipt.to_json(), recorded.member("receipt").to_json(), "{name}");
    }

    for base in ["confirmed", "unknown", "fresh"] {
        let key = sequenced(&world.ctx, &world.context, &world.project, OperationKind::Publish, base).await;
        assert_eq!(key.unwrap(), at(recording, &["sequenced", base]).as_js().unwrap().to_str().unwrap());
    }

    // An unclear receipt is confirmed by the first read that establishes its outcome, and stays as it is then.
    let unclear = Publication { answer: Err(err!("timeout")), ..Publication::new("read-back:1") };
    world.perform(&unclear).await.unwrap_err();
    let id = world.publication_receipt_id("read-back:1");
    for (step, read) in
        [("unread", None), ("read", Some(obj! { "sha" => "read" })), ("again", Some(obj! { "sha" => "other" }))]
    {
        let read = async { Ok(read.map(Value::from)) };
        let answer = read_back(&world.ctx, &world.context, &id, read, Value::clone).await.unwrap();
        assert_eq!(Value::or_null(answer).to_json(), at(recording, &["readBack", step]).to_json(), "{step}");
    }
    let receipt = world.publication_receipt("read-back:1").await;
    assert_eq!(receipt.object().to_json(), at(recording, &["readBack", "receipt"]).to_json());

    let receipts: Vec<String> =
        world.records::<Operation>().await.iter().map(|receipt| receipt.object().to_json()).collect();
    let recorded: Vec<String> = recording.array("operations").unwrap().iter().map(Value::to_json).collect();
    assert_eq!(receipts, recorded);
}

/// After a restart only admissions older than the given instant are released, and transmitted ones stay.
#[tokio::test]
async fn a_restart_releases_only_old_and_untransmitted_admissions() {
    let Some(world) = World::create().await else { return };
    let (admitted, end) = (Arc::new(Notify::new()), Arc::new(Notify::new()));
    let pending = Publication {
        before_transmission: Box::new({
            let (admitted, end) = (admitted.clone(), end.clone());
            move |_| {
                let (admitted, end) = (admitted.clone(), end.clone());
                async move {
                    admitted.notify_one();
                    end.notified().await;
                    Err(err!("ended"))
                }
                .boxed()
            }
        }),
        ..Publication::new("pending:1")
    };
    let restart = async {
        admitted.notified().await;
        let unclear = Publication { answer: Err(err!("timeout")), ..Publication::new("sent:1") };
        world.perform(&unclear).await.unwrap_err();

        let now = world.context.now() as f64;
        assert!(world.release(now).await.is_empty(), "an admission of now is younger");
        let released = world.release(f64::INFINITY).await;
        let [released] = &released[..] else { panic!("{} released", released.len()) };
        assert_eq!((&*released.value.key, released.value.state), ("pending:1", OperationState::Failed));
        assert_eq!(world.publication_receipt("sent:1").await.value.state, OperationState::Unknown);
        end.notify_one();
        released.value.revision
    };
    let (ended, released_revision) = tokio::join!(world.perform(&pending), restart);
    ended.unwrap_err();
    // The failure of the released admission changes nothing more.
    assert_eq!(world.publication_receipt("pending:1").await.value.revision, released_revision);
}

/// One call admits and sends the write, and every other one either reads the receipt back or is refused as retryable:
/// `conflict`, or `outcome_unknown` while reads cannot establish the outcome yet. The provider shows the write only once
/// it was sent.
#[tokio::test(flavor = "multi_thread")]
async fn concurrent_calls_send_a_write_once() {
    let Some(world) = World::create().await else { return };
    let (world, once) = (Arc::new(world), obj! { "sha" => "once" });
    let write = Arc::new(Publication {
        answer: Ok(once.clone().into()),
        read: Box::new({
            let once = once.clone();
            move |sent| Ok((sent > 0).then(|| once.clone().into()))
        }),
        ..Publication::new("once:1")
    });
    let calls = (0..4).map(|_| {
        let (world, write) = (world.clone(), write.clone());
        tokio::spawn(async move { outcome(&world.perform(&write).await) })
    });
    let outcomes = futures::future::try_join_all(calls).await.unwrap();
    assert_eq!(write.times_sent(), 1, "{outcomes:?}");
    let answer = r#"{"result":{"sha":"once"}}"#;
    let refusals = [r#"{"code":"conflict","limit":false}"#, r#"{"code":"outcome_unknown","limit":false}"#];
    assert!(outcomes.iter().any(|outcome| outcome == answer), "the sending call has no answer: {outcomes:?}");
    assert!(outcomes.iter().all(|outcome| outcome == answer || refusals.contains(&&**outcome)), "{outcomes:?}");
    let receipt = world.publication_receipt("once:1").await.value;
    assert_eq!((receipt.state, receipt.transmission_started), (OperationState::Confirmed, true));
    assert_eq!(receipt.result.as_deref(), Some(r#"{"sha":"once"}"#));

    // A later call reads the confirmed receipt back and sends nothing.
    assert_eq!(outcome(&world.perform(&write).await), answer);
    assert_eq!(write.times_sent(), 1);
}

/// A call that finds the write admitted reads its outcome back. When a read establishes it before the admitting call
/// transmits, that call no longer owns an admission it may send: it sends nothing, answers `conflict` and leaves the
/// receipt as the read confirmed it.
#[tokio::test]
async fn an_outcome_read_back_keeps_the_admission_from_sending() {
    let Some(world) = World::create().await else { return };
    let (admitted, read) = (Arc::new(Notify::new()), Arc::new(Notify::new()));
    let admitting = Publication {
        before_transmission: Box::new({
            let (admitted, read) = (admitted.clone(), read.clone());
            move |_| {
                let (admitted, read) = (admitted.clone(), read.clone());
                async move {
                    admitted.notify_one();
                    read.notified().await;
                    Ok(())
                }
                .boxed()
            }
        }),
        ..Publication::new("read:1")
    };
    let reading = async {
        admitted.notified().await;
        let reader = Publication { read: reads(obj! { "sha" => "read" }), ..Publication::new("read:1") };
        assert_eq!(outcome(&world.perform(&reader).await), r#"{"result":{"sha":"read"}}"#);
        assert_eq!(reader.times_sent(), 0, "a call that found the write admitted sent it");
        let confirmed = world.publication_receipt("read:1").await;
        read.notify_one();
        confirmed
    };
    let (answer, confirmed) = tokio::join!(world.perform(&admitting), reading);
    assert_eq!(outcome(&answer), r#"{"code":"conflict","limit":false}"#);
    assert_eq!(admitting.times_sent(), 0);
    assert_eq!(confirmed.value.state, OperationState::Confirmed);
    assert_eq!(confirmed.value.result.as_deref(), Some(r#"{"sha":"read"}"#));
    let receipt = world.publication_receipt("read:1").await;
    assert_eq!(receipt.object().to_json(), confirmed.object().to_json());
}

/// Another process may commit first in any attempt of the admitting and of the authorizing transaction: the write is
/// still sent once and confirmed.
#[tokio::test]
async fn an_attempt_lost_to_another_process_leaves_the_write_to_be_sent_once() {
    for (transaction, lost) in [("admitting", 1), ("authorizing", 2)] {
        let Some(world) = World::create().await else { return };
        let elsewhere = canonical(&world.table);
        let write = Publication {
            guard: Box::new(move |time| {
                let elsewhere = elsewhere.clone();
                async move {
                    if time != lost {
                        return Ok(());
                    }
                    let (ctx, elsewhere) = (Ctx::background(), &elsewhere);
                    let another = atomic(&**elsewhere, &ctx, |ctx| async move {
                        elsewhere.audit(&ctx, "installation", ADMIN, "test.committed", "elsewhere", 1)
                    });
                    another.await
                }
                .boxed()
            }),
            ..Publication::new("lost:1")
        };
        let answer = outcome(&world.perform(&write).await);
        assert_eq!(write.guarded.load(Ordering::SeqCst), 3, "no {transaction} attempt was lost");
        assert_eq!(answer, r#"{"result":{"sha":"written-lost:1"}}"#, "a lost {transaction} attempt");
        assert_eq!(write.times_sent(), 1, "a lost {transaction} attempt");
        let receipt = world.publication_receipt("lost:1").await.value;
        assert_eq!((receipt.state, receipt.transmission_started), (OperationState::Confirmed, true));
    }
}

/// A write of more than one request asks the authority before each: the transmission is recorded with the first, and a
/// refusal of a later one leaves a receipt that only reads settle.
#[tokio::test]
async fn a_write_of_several_requests_is_checked_before_each() {
    let Some(world) = World::create().await else { return };
    let write = Publication { requests: 3, ..Publication::new("several:1") };
    assert_eq!(outcome(&world.perform(&write).await), r#"{"result":{"sha":"written-several:1"}}"#);
    assert_eq!(write.guarded.load(Ordering::SeqCst), 4, "once to admit it, and once before each request");
    let receipt = world.publication_receipt("several:1").await.value;
    assert_eq!((receipt.state, receipt.revision), (OperationState::Confirmed, 3.0));

    let refused = Publication {
        requests: 2,
        guard: Box::new(|time| async move { domain::ensure(time < 3, Code::Forbidden) }.boxed()),
        ..Publication::new("refused:1")
    };
    assert_eq!(outcome(&world.perform(&refused).await), r#"{"code":"outcome_unknown","limit":false}"#);
    let receipt = world.publication_receipt("refused:1").await.value;
    assert_eq!((receipt.state, receipt.transmission_started), (OperationState::Unknown, true));
}

/// A write that may no longer begin is refused as long as nothing went out, and may be made later; one that began goes on to
/// its end.
#[tokio::test]
async fn a_write_that_began_is_not_kept_from_ending() {
    let Some(world) = World::create().await else { return };
    let until = |limit| -> Hook {
        Box::new(move |time| async move { domain::ensure(time < limit, Code::NotReady) }.boxed())
    };
    for limit in [1, 2] {
        let key = format!("beginning:{limit}");
        let held = Publication { requests: 2, may_begin: until(limit), ..Publication::new(&key) };
        assert_eq!(outcome(&world.perform(&held).await), r#"{"code":"not_ready","limit":false}"#);
        assert_eq!(held.times_sent(), 0);
        let later = Publication { requests: 2, ..Publication::new(&key) };
        assert_eq!(outcome(&world.perform(&later).await), format!(r#"{{"result":{{"sha":"written-{key}"}}}}"#));
    }
    let begun = Publication { requests: 2, may_begin: until(3), ..Publication::new("beginning:3") };
    assert_eq!(outcome(&world.perform(&begun).await), r#"{"result":{"sha":"written-beginning:3"}}"#);
    assert_eq!(begun.begun.load(Ordering::SeqCst), 2, "at its admission and before its first request");
}

/// What becomes of the store's second transaction, the one that authorizes the transmission.
#[derive(Clone, Copy)]
enum Authorization {
    Fails,
    IsCommittedUnheard,
}

struct UncertainStore {
    store: Arc<dyn StateStore>,
    authorization: Authorization,
    transactions: AtomicUsize,
}

impl StateStore for UncertainStore {
    fn inner(&self) -> &dyn StateStore {
        &*self.store
    }
}

impl Transactions for UncertainStore {
    fn atomic_dyn<'a>(
        &'a self,
        ctx: &'a Ctx,
        operation: &'a (dyn Fn(Ctx) -> Boxed<'a, Result<()>> + Send + Sync),
    ) -> Boxed<'a, Result<()>> {
        Box::pin(async move {
            let is_authorizing = self.transactions.fetch_add(1, Ordering::SeqCst) == 1;
            if is_authorizing && matches!(self.authorization, Authorization::Fails) {
                return Err(err!("the store is away"));
            }
            self.store.atomic_dyn(ctx, operation).await?;
            if is_authorizing { Err(err!("the commit's answer was lost")) } else { Ok(()) }
        })
    }
}

/// A transmission that is not known to be recorded does not happen. When it was not recorded, the write may be admitted
/// again; when it was, only reads settle the receipt.
#[tokio::test]
async fn an_uncertain_authorization_sends_nothing() {
    for (authorization, state, is_sendable) in [
        (Authorization::Fails, OperationState::Failed, true),
        (Authorization::IsCommittedUnheard, OperationState::Sent, false),
    ] {
        let layer = |store| -> Arc<dyn StateStore> {
            Arc::new(UncertainStore { store, authorization, transactions: AtomicUsize::new(0) })
        };
        let Some(world) = World::over(layer, |_, _| {}).await else { return };
        let write = Publication::new("uncertain:1");
        assert_eq!(outcome(&world.perform(&write).await), r#"{"code":"thrown"}"#);
        assert_eq!(write.times_sent(), 0);
        let receipt = world.publication_receipt("uncertain:1").await.value;
        assert_eq!((receipt.state, receipt.transmission_started), (state, !is_sendable));
        assert_eq!(may_have_applied(&receipt), !is_sendable);

        let answer = outcome(&world.perform(&write).await);
        let expected = if is_sendable {
            r#"{"result":{"sha":"written-uncertain:1"}}"#
        } else {
            r#"{"code":"outcome_unknown","limit":false}"#
        };
        assert_eq!(answer, expected);
        assert_eq!(write.times_sent(), usize::from(is_sendable));
    }
}
