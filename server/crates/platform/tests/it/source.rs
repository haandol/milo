use std::sync::Arc;

use base::Result;
use connectors::source::{Authority, Credential, Port, PublishInput, ReviewRequest, Target};
use cruntime::RuntimeSnapshot;
use cstore::{RemotePull, RemotePullState, SourceConnection};
use ctx::Ctx;
use domain::{Code, Failure};
use jsjson::Value;
use platform::Dependencies;
use reviewtier::Tier;
use store::Kind;

use crate::fakes::Provider;
use crate::support::{Memory, cases, code, context, recorded};

/// The recorded project of `p-1`, its profile requiring `test` and `lint`.
fn project() -> Arc<Memory> {
    let recording = recorded("typescript-context.json");
    let store = Arc::new(Memory::default());
    store.add_all(recording.member("records"));
    store.add(Kind::Projects, cases(&recording, "currentSource")[0].member("project"));
    store
}

/// The port a context gives the features, before the provider.
fn port(store: &Arc<Memory>, provider: &Arc<Provider>) -> Arc<dyn Port> {
    let source: Arc<dyn Port> = provider.clone();
    context(Dependencies { source: Some(source), ..Dependencies::new(store.clone()) }).source.unwrap()
}

fn connection() -> SourceConnection {
    SourceConnection { credential_id: "cred-1".to_owned(), ..SourceConnection::new(cstore::Provider::Github) }
}

fn snapshot(value: &Value) -> RuntimeSnapshot {
    jsjson::from_value(value.clone()).unwrap()
}

fn pull_of(value: &Value) -> RemotePull {
    jsjson::from_value(value.clone()).unwrap()
}

/// The code a recorded case was refused with.
fn refused(case: &jsjson::Object) -> Option<Code> {
    case.string("code").and_then(|code| Code::parse(&code.lossy()))
}

#[tokio::test]
async fn a_snapshot_keeps_no_credential() {
    for case in cases(&recorded("typescript-context.json"), "snapshots") {
        let name = case.text("name");
        let provider = Provider { snapshot: Some(snapshot(case.member("snapshot"))), ..Provider::default() };
        let port = port(&project(), &Arc::new(provider));
        let read = port.snapshot(&Ctx::background(), &connection(), &Credential::default(), "abc").await;
        assert_eq!(code(&read), refused(&case), "{name}");
        if let Ok(read) = read {
            assert_eq!(read, snapshot(case.member("result")), "{name}");
        }
    }
}

#[tokio::test]
async fn a_pull_request_keeps_no_credential_and_has_a_safe_url() {
    for case in cases(&recorded("typescript-context.json"), "remotes") {
        let name = case.text("name");
        let provider = Arc::new(Provider::default());
        *provider.pull.lock().unwrap() = Some(pull_of(case.member("remote")));
        let port = port(&project(), &provider);
        let (ctx, connection, credential) = (Ctx::background(), connection(), Credential::default());
        let target = Target { connection: &connection, required_ci: &[] };
        let input = PublishInput::default();
        let authority: &dyn Authority = &Allowed;
        let answers = [
            port.pull(&ctx, target, &credential, "7").await,
            port.find_pull(&ctx, target, &credential, "milo/fix").await.map(|found| found.expect("a pull request")),
            port.publish(&ctx, &connection, &credential, &input, authority).await,
        ];
        for answer in answers {
            match case.string("code").map(|code| code.lossy().into_owned()).as_deref() {
                None => assert_eq!(answer.unwrap(), pull_of(case.member("result")), "{name}"),
                // No public failure: the caller answers it as an internal error.
                Some("ERR_INVALID_URL") => assert!(!answer.unwrap_err().has::<Failure>(), "{name}"),
                Some(_) => assert_eq!(code(&answer), Some(refused(&case).expect("a public code")), "{name}"),
            }
        }
    }
}

/// The provider reads only the external CI the project requires now, never a list its caller chose.
#[tokio::test]
async fn a_pull_request_is_judged_by_the_ci_of_the_project() {
    let store = project();
    let provider = Arc::new(Provider::default());
    let port = port(&store, &provider);
    let (ctx, connection, credential) = (Ctx::background(), connection(), Credential::default());
    let chosen = ["chosen".to_owned()];
    let target = Target { connection: &connection, required_ci: &chosen };
    let found = port.find_pull(&ctx, target, &credential, "milo/none").await;
    assert_eq!(found.unwrap(), None, "no pull request of the branch");
    *provider.pull.lock().unwrap() = Some(pull());
    port.pull(&ctx, target, &credential, "7").await.unwrap();
    assert_eq!(provider.asked().required_ci, [["test", "lint"], ["test", "lint"]]);

    // A credential of no project reads no CI.
    store.own_credentials_by("p-other");
    port.pull(&ctx, target, &credential, "7").await.unwrap();
    assert_eq!(provider.asked().required_ci.last().unwrap(), &Vec::<String>::new());
}

fn pull() -> RemotePull {
    RemotePull {
        remote_id: "7".to_owned(),
        url: "https://git.example/pull/7".to_owned(),
        ..RemotePull::new(RemotePullState::Open)
    }
}

/// An authority that lets every write through.
struct Allowed;

#[async_trait::async_trait]
impl Authority for Allowed {
    async fn check(&self, _: &Ctx) -> Result<()> {
        Ok(())
    }
}

/// An authority that lost its lease.
struct Lost;

#[async_trait::async_trait]
impl Authority for Lost {
    async fn check(&self, _: &Ctx) -> Result<()> {
        domain::fail(Code::NotReady)
    }
}

#[tokio::test]
async fn every_other_operation_reaches_the_provider_as_it_was_called() {
    let provider = Arc::new(Provider::default());
    let port = port(&project(), &provider);
    let (ctx, connection) = (Ctx::background(), connection());
    let credential = Credential { token: "token-1".to_owned(), ..Credential::default() };
    let (pull, names) = (pull(), ["test".to_owned(), "lint".to_owned()]);
    let review = ReviewRequest { required: 2, reviewers: Vec::new(), announce: true };
    let (c, k) = (&connection, &credential);

    assert_eq!(port.branch_pulls(&ctx, c, k, "b").await.unwrap().len(), 1);
    assert_eq!(port.read_branch(&ctx, c, k, "b").await.unwrap().as_deref(), Some("head"));
    assert_eq!(port.contains_commit(&ctx, c, k, "v", "sha").await.unwrap(), Some(true));
    assert_eq!(port.verify_reviewer(&ctx, c, k, "ann").await.unwrap().identity, "ann");
    assert_eq!(port.rerun_checks(&ctx, c, k, &pull, &names, &Allowed).await.unwrap(), names);
    assert_eq!(port.ci_failures(&ctx, c, k, &pull, &names).await.unwrap().len(), 1);
    port.set_tier_label(&ctx, c, k, &pull, Some(Tier::Low), &Allowed).await.unwrap();
    let comment = port.upsert_tier_comment(&ctx, c, k, &pull, Some("c-1"), "body", &Allowed).await;
    assert_eq!(comment.unwrap(), "comment-1");
    assert_eq!(code(&port.review_state(&ctx, c, k, &pull, &names).await), Some(Code::NotReady));
    port.request_review(&ctx, c, k, &pull, &review, &Allowed).await.unwrap();
    port.withdraw_review(&ctx, c, k, &pull, &names, &Allowed).await.unwrap();
    assert!(port.tier_comment(&ctx, c, k, &pull).await.unwrap().is_none());
    port.merge(&ctx, c, k, &pull, &names, &Allowed).await.unwrap();
    port.cancel_merge(&ctx, c, k, &pull, &Allowed).await.unwrap();
    assert!(port.close_pull(&ctx, c, k, &pull, &Allowed).await.unwrap());
    // The caller's authority goes along: the provider asks it right before each write.
    assert_eq!(code(&port.merge(&ctx, c, k, &pull, &names, &Lost).await), Some(Code::NotReady));

    let asked = provider.asked();
    let calls = [
        "branch_pulls b",
        "read_branch b",
        "contains_commit v sha",
        "verify_reviewer ann",
        "rerun_checks 7 test,lint",
        "ci_failures 7 test,lint",
        "set_tier_label 7 Some(Low)",
        "upsert_tier_comment 7 Some(\"c-1\") body",
        "review_state 7 test,lint",
        "request_review 7 2",
        "withdraw_review 7 test,lint",
        "tier_comment 7",
        "merge 7 test,lint",
        "cancel_merge 7",
        "close_pull 7",
        "merge 7 test,lint",
    ];
    assert_eq!(asked.calls, calls);
    assert!(asked.connections.iter().all(|asked| *asked == connection));
    assert!(asked.tokens.iter().all(|token| token == "token-1"));
}
