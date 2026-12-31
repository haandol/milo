use async_trait::async_trait;
use base::Result;
use cruntime::HookResult;
use cstore::HookResultStatus;
use ctx::Ctx;
use domain::{Code, Failure, fail};
use jsjson::{Object, Value};
use platform::StateStore;
use pull_tasks::{HOOK_OUTPUT_MAX, StoredHook, hook_records, round_hooks};
use store::{Boxed, Transactions};

/// A store that only redacts the recordings' secret, with the mark they were made with, unless it is down.
struct Redacting {
    is_down: bool,
}

#[async_trait]
impl StateStore for Redacting {
    fn inner(&self) -> &dyn StateStore {
        unimplemented!("only redaction is used")
    }

    async fn redact(&self, _: &Ctx, project: &str, text: &str) -> Result<String> {
        assert_eq!(project, "p-1");
        if self.is_down { fail(Code::ProviderUnavailable) } else { Ok(text.replace("sk-live-123", "[REDACTED]")) }
    }
}

impl Transactions for Redacting {
    fn atomic_dyn<'a>(
        &'a self,
        _: &'a Ctx,
        _: &'a (dyn Fn(Ctx) -> Boxed<'a, Result<()>> + Send + Sync),
    ) -> Boxed<'a, Result<()>> {
        unimplemented!("only redaction is used")
    }
}

const STORE: Redacting = Redacting { is_down: false };

fn cases(name: &str) -> Vec<Object> {
    let recording = jsjson::parse(include_str!("../../testdata/typescript-runs-handler.json")).unwrap();
    let cases = recording.member(name).as_array().unwrap().iter();
    cases.map(|case| case.as_object().unwrap().clone()).collect()
}

/// A reported hook; None for one outside the runtime contract, which no round can report.
fn reported(hook: &Value) -> Option<HookResult> {
    jsjson::from_value(hook.clone()).ok()
}

/// The output is redacted and then cut, which can split a surrogate pair and leaves its half.
#[tokio::test]
async fn a_reported_hook_is_kept_as_recorded() {
    let (mut kept, mut left_out) = (0, 0);
    for case in cases("hooks") {
        let stored = match reported(case.member("hook")) {
            Some(hook) => StoredHook::of(&Ctx::background(), &STORE, "p-1", &hook).await.unwrap(),
            None => None,
        };
        let record = Value::or_null(stored.as_ref().map(StoredHook::record));
        assert_eq!(record.to_json(), case.member("stored").to_json(), "{}", case.text("name"));
        *if stored.is_some() { &mut kept } else { &mut left_out } += 1;
    }
    assert!(kept > 0 && left_out > 0);
}

/// At most ten reported hooks are read, and the known ones are kept in their order.
#[tokio::test]
async fn a_round_keeps_the_hooks_it_reported() {
    for case in cases("rounds") {
        let hooks: Vec<HookResult> = case.member("hooks").as_array().unwrap().iter().filter_map(reported).collect();
        let stored = round_hooks(&Ctx::background(), &STORE, "p-1", &hooks).await.unwrap();
        let records = if stored.is_empty() { Value::Null } else { hook_records(&stored) };
        assert_eq!(records.to_json(), case.member("stored").to_json(), "{}", case.text("name"));
    }
}

/// A round whose time ended keeps the hooks it owed as not run.
#[tokio::test]
async fn a_hook_that_did_not_run_says_so() {
    let owed = r#"{"hook":"afterRun","status":"timed_out","durationMs":0,"output":"","notRun":true}"#;
    let hook = reported(&jsjson::parse(owed).unwrap()).unwrap();
    let stored = StoredHook::of(&Ctx::background(), &STORE, "p-1", &hook).await.unwrap().unwrap();
    assert_eq!(stored.record().to_json(), owed);
    let value = cstore::HookResult::from(stored);
    assert_eq!((value.status, value.not_run), (HookResultStatus::TimedOut, Some(true)));
}

/// The contract value holds text, so half a pair at the end of the cut output is the replacement character there.
#[tokio::test]
async fn a_cut_pair_is_kept_in_the_record_only() {
    let mut hook = reported(cases("hooks")[0].member("hook")).unwrap();
    hook.output = "x".repeat(HOOK_OUTPUT_MAX - 1) + "\u{1f600}";
    let stored = StoredHook::of(&Ctx::background(), &STORE, "p-1", &hook).await.unwrap().unwrap();
    assert_eq!(stored.output.length(), HOOK_OUTPUT_MAX);
    assert!(stored.output.has_lone_surrogate());
    assert!(stored.record().to_json().contains(r#"x\ud83d""#));
    assert!(cstore::HookResult::from(stored).output.ends_with("x\u{fffd}"));
}

/// An output that could not be redacted is not kept.
#[tokio::test]
async fn a_failed_redaction_fails_the_round() {
    let hook = reported(cases("hooks")[0].member("hook")).unwrap();
    let kept = round_hooks(&Ctx::background(), &Redacting { is_down: true }, "p-1", &[hook]).await;
    let failure = kept.unwrap_err();
    assert_eq!(failure.find::<Failure>().map(|failure| failure.code), Some(Code::ProviderUnavailable));
}
