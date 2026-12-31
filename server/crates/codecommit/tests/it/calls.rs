use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use aws_credential_types::provider::error::CredentialsError;
use aws_credential_types::provider::future;
use awsconf::{Credentials, ProvideCredentials};
use base::Result;
use bytes::Bytes;
use codecommit::Source;
use connectors::source::Port;
use domain::Code;
use http::Request;
use jsjson::obj;

use crate::harness::{Counted, Harness, ORIGIN, TASK, credential, ctx, refusal};

impl Harness {
    async fn branch(&self, source: &Source, name: &str) -> Result<Option<String>> {
        source.read_branch(&ctx(), &self.connection, &credential(), name).await
    }

    /// Answers every further call with this name with an error of this code.
    fn refuse(&self, name: &'static str, code: &'static str) {
        self.aws().hook = Some(Box::new(move |_, called, _| (called == name).then_some(Err(code))));
    }
}

#[tokio::test]
async fn a_branch_is_read_with_one_call_that_is_not_repeated() {
    let harness = Harness::new();
    assert_eq!(harness.branch(&harness.source, "main").await.unwrap(), Some(harness.base()));
    assert_eq!(harness.branch(&harness.source, "milo/gone").await.unwrap(), None);
    assert_eq!((harness.call_count(), harness.sent("GetBranch").len()), (2, 2));
    for (answered, code) in [
        ("ServiceUnavailableException", Code::ProviderUnavailable),
        ("InvalidBranchNameException", Code::ProviderUnavailable),
        ("", Code::ProviderUnavailable),
        ("AccessDeniedException", Code::ProviderDenied),
        ("ExpiredTokenException", Code::ProviderDenied),
        ("EncryptionKeyDisabledException", Code::ProviderDenied),
    ] {
        harness.refuse("GetBranch", answered);
        harness.forget();
        assert_eq!(refusal(harness.branch(&harness.source, "main").await), code, "{answered}");
        assert_eq!(harness.call_count(), 1);
    }
}

#[tokio::test(start_paused = true)]
async fn a_throttled_read_is_sent_four_times_at_most_and_a_write_once() {
    let harness = Harness::new();
    for code in ["ThrottlingException", "TooManyRequestsException", "RequestLimitExceeded"] {
        harness.refuse("GetBranch", code);
        harness.forget();
        assert_eq!(refusal(harness.branch(&harness.source, "main").await), Code::ProviderUnavailable);
        assert_eq!(harness.sent("GetBranch").len(), 4, "{code}");
    }
    harness.forget();
    harness.aws().hook = Some(Box::new(|_, name, input| {
        (name == "CreateCommit" && input.text("branchName") == TASK).then_some(Err("ThrottlingException"))
    }));
    let published = harness.publish(&harness.input(), &Counted::default()).await;
    assert_eq!(refusal(published), Code::OutcomeUnknown);
    assert_eq!(harness.task_writes(), ["CreateBranch", "CreateCommit"]);
}

/// Credentials that cannot be had the first time.
#[derive(Debug)]
struct LateCredentials(Arc<AtomicUsize>);

impl ProvideCredentials for LateCredentials {
    fn provide_credentials<'a>(&'a self) -> future::ProvideCredentials<'a>
    where
        Self: 'a,
    {
        let first = self.0.fetch_add(1, Ordering::SeqCst) == 0;
        let error = CredentialsError::provider_error("a secret detail");
        let keys = Credentials::new("AKIAMILO", "milo-secret", None, None, "test");
        future::ProvideCredentials::ready(if first { Err(error) } else { Ok(keys) })
    }
}

#[tokio::test]
async fn credentials_that_could_not_be_had_are_asked_for_again() {
    let harness = Harness::new();
    let asked = Arc::new(AtomicUsize::new(0));
    let credentials = LateCredentials(asked.clone());
    let source = Source::new(vec![ORIGIN.into()], credentials, awsconf::http_client(harness.http_client()));
    assert_eq!(refusal(harness.branch(&source, "main").await), Code::ProviderUnavailable);
    assert!(harness.aws().assumed.is_empty());
    assert_eq!(harness.branch(&source, "main").await.unwrap(), Some(harness.base()));
    assert_eq!(harness.branch(&source, "main").await.unwrap(), Some(harness.base()));
    // What was had is kept, and the role is assumed for each operation.
    assert_eq!((asked.load(Ordering::SeqCst), harness.aws().assumed.len()), (2, 2));
}

#[tokio::test(start_paused = true)]
async fn a_service_that_does_not_answer_is_unavailable_for_a_read_and_unknown_for_a_write() {
    let harness = Harness::new();
    let answering = Arc::new(harness.http_client());
    // The commits of the task arrive and are never answered.
    let silent = move |request: Request<Bytes>| {
        let answering = answering.clone();
        async move {
            let is_commit = request.headers().get("x-amz-target").is_some_and(|target| {
                let named = |text: &str| request.body().windows(text.len()).any(|part| part == text.as_bytes());
                target.as_bytes().ends_with(b".CreateCommit") && named(TASK) || named("\"never\"")
            });
            let answer = httpc::Client::send(&*answering, request).await;
            if is_commit {
                tokio::time::sleep(Duration::from_secs(3600)).await;
            }
            answer
        }
    };
    let credentials = Credentials::new("AKIAMILO", "milo-secret", None, None, "test");
    let source = Source::new(vec![ORIGIN.into()], credentials, awsconf::http_client(silent));
    let started = tokio::time::Instant::now();
    assert_eq!(refusal(harness.branch(&source, "never").await), Code::ProviderUnavailable);
    assert_eq!(started.elapsed().as_secs(), 15);
    let input = harness.input();
    let published = source.publish(&ctx(), &harness.connection, &credential(), &input, &Counted::default()).await;
    assert_eq!(refusal(published), Code::OutcomeUnknown);
    assert_eq!(harness.task_writes(), ["CreateBranch", "CreateCommit"]);
}

#[tokio::test]
async fn a_role_answered_without_keys_is_unclear() {
    let harness = Harness::new();
    let answering = Arc::new(harness.http_client());
    let keyless = move |request: Request<Bytes>| {
        let answering = answering.clone();
        async move {
            if !request.uri().host().unwrap().starts_with("sts.") {
                return httpc::Client::send(&*answering, request).await;
            }
            let body = "<AssumeRoleResponse><AssumeRoleResult/></AssumeRoleResponse>";
            Ok(http::Response::new(httpc::Body::from(body)))
        }
    };
    let credentials = Credentials::new("AKIAMILO", "milo-secret", None, None, "test");
    let source = Source::new(vec![ORIGIN.into()], credentials, awsconf::http_client(keyless));
    assert_eq!(refusal(harness.branch(&source, "main").await), Code::ProviderUnavailable);
    assert_eq!(harness.call_count(), 0);
}

#[tokio::test]
async fn files_and_pull_requests_an_answer_leaves_out_are_told_from_empty_ones() {
    let harness = Harness::new();
    let ready = harness.ready().await;
    let pull = async || harness.source.pull(&ctx(), harness.target(), &credential(), &ready.remote_id).await;
    harness.aws().hook = Some(Box::new(|_, name, _| (name == "GetPullRequest").then(|| Ok(obj! {}.into()))));
    assert_eq!(refusal(pull().await), Code::NotFound);
    let answers =
        [obj! { "blobId" => "0", "fileMode" => "NORMAL" }, obj! { "blobId" => "0", "fileContent" => "YQ==" }];
    for answer in answers {
        let harness = Harness::new();
        harness.aws().hook =
            Some(Box::new(move |_, name, _| (name == "GetFile").then(|| Ok(answer.clone().into()))));
        let published = harness.publish(&harness.input(), &Counted::default()).await;
        assert_eq!(refusal(published), Code::ProviderUnavailable);
        assert!(harness.task_writes().is_empty());
    }
}
