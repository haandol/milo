//! A source provider that closes pull requests, and nothing else.

use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering::SeqCst};

use async_trait::async_trait;
use base::Result;
use connectors::source::{
    Authority, BranchPull, CiFailure, Credential, Port, ProbeResult, PublishInput, ReviewRequest, ReviewerCheck,
    Target, TierComment,
};
use cruntime::RuntimeSnapshot;
use cstore::{RemotePull, SourceConnection};
use ctx::Ctx;
use domain::{Code, PullReviewState};
use reviewtier::Tier;

/// Closes each pull request it is authorized to, except one while it `refuses_next`.
#[derive(Default)]
pub struct ClosingSource {
    pub refuses_next: AtomicBool,
    asked: AtomicUsize,
    closed: Mutex<Vec<String>>,
}

impl ClosingSource {
    /// How many closes were asked of it.
    pub fn asked(&self) -> usize {
        self.asked.load(SeqCst)
    }

    /// The pull requests it closed, by their id at the provider.
    pub fn closed(&self) -> Vec<String> {
        self.closed.lock().unwrap().clone()
    }

    async fn close(
        &self,
        ctx: &Ctx,
        credential: &Credential,
        pull: &RemotePull,
        by: &dyn Authority,
    ) -> Result<bool> {
        self.asked.fetch_add(1, SeqCst);
        assert_eq!(credential.token, "fixture-source-secret");
        by.check(ctx).await?;
        if self.refuses_next.swap(false, SeqCst) {
            return Err(Code::ProviderUnavailable.into());
        }
        self.closed.lock().unwrap().push(pull.remote_id.clone());
        Ok(true)
    }
}

/// The port of [`ClosingSource`], whose other operations, which the canary must never call, fail the test.
macro_rules! closes_only {
    ($($name:ident($($argument:ty),*) -> $answer:ty;)*) => {
        #[async_trait]
        impl Port for ClosingSource {
            $(async fn $name(&self, _: &Ctx, $(_: $argument),*) -> Result<$answer> {
                unreachable!("the canary called {}", stringify!($name))
            })*

            async fn close_pull(
                &self,
                ctx: &Ctx,
                _: &SourceConnection,
                credential: &Credential,
                pull: &RemotePull,
                authority: &dyn Authority,
            ) -> Result<bool> {
                self.close(ctx, credential, pull, authority).await
            }
        }
    };
}

closes_only! {
    probe(Target<'_>, &Credential) -> ProbeResult;
    snapshot(&SourceConnection, &Credential, &str) -> RuntimeSnapshot;
    pull(Target<'_>, &Credential, &str) -> RemotePull;
    find_pull(Target<'_>, &Credential, &str) -> Option<RemotePull>;
    branch_pulls(&SourceConnection, &Credential, &str) -> Vec<BranchPull>;
    read_branch(&SourceConnection, &Credential, &str) -> Option<String>;
    contains_commit(&SourceConnection, &Credential, &str, &str) -> Option<bool>;
    verify_reviewer(&SourceConnection, &Credential, &str) -> ReviewerCheck;
    publish(&SourceConnection, &Credential, &PublishInput, &dyn Authority) -> RemotePull;
    rerun_checks(&SourceConnection, &Credential, &RemotePull, &[String], &dyn Authority) -> Vec<String>;
    ci_failures(&SourceConnection, &Credential, &RemotePull, &[String]) -> Vec<CiFailure>;
    set_tier_label(&SourceConnection, &Credential, &RemotePull, Option<Tier>, &dyn Authority) -> ();
    upsert_tier_comment(&SourceConnection, &Credential, &RemotePull, Option<&str>, &str, &dyn Authority) -> String;
    review_state(&SourceConnection, &Credential, &RemotePull, &[String]) -> PullReviewState;
    request_review(&SourceConnection, &Credential, &RemotePull, &ReviewRequest, &dyn Authority) -> ();
    withdraw_review(&SourceConnection, &Credential, &RemotePull, &[String], &dyn Authority) -> ();
    tier_comment(&SourceConnection, &Credential, &RemotePull) -> Option<TierComment>;
    merge(&SourceConnection, &Credential, &RemotePull, &[String], &dyn Authority) -> ();
    cancel_merge(&SourceConnection, &Credential, &RemotePull, &dyn Authority) -> ();
}
