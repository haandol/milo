use connectors::source::{Port, Target};
use cstore::{Capabilities, CapabilitiesMergeStrategy, Provider, SourceConnection};
use domain::Code;
use jsjson::{Object, Value, arr, obj};
use schemaset::Nullable;

use crate::fake::{credential, ctx, refusal};
use crate::wire::{KINDS, Wire, base, head};

pub const MERGE_REASON: &str = "현재 대상 브랜치의 보호 검사와 조건부 병합 보장을 확인해야 합니다.";
const TOKEN_REASON: &str =
    "현재 토큰의 PR 쓰기 범위가 없거나 조회로 확인되지 않아 자동 머지를 활성화하지 않습니다.";
const REVIEW_REASON: &str = "리뷰어 요청에 필요한 PR 쓰기 권한을 확인하지 못했습니다.";

impl Wire {
    async fn capabilities(&self) -> Capabilities {
        self.connector.probe(&ctx(), self.target(), &credential()).await.unwrap().capabilities
    }
}

#[tokio::test]
async fn every_request_to_github_states_the_api_version_and_the_token() {
    let wire = Wire::new(Provider::Github);
    wire.capabilities().await;
    assert!(!wire.sent().is_empty());
    for sent in wire.sent() {
        assert_eq!(sent.headers["x-github-api-version"], "2022-11-28", "{}", sent.path);
        assert_eq!(sent.headers["authorization"], "Bearer fixture-token", "{}", sent.path);
    }
}

#[tokio::test]
async fn capabilities_and_the_origin_of_checks_are_read_from_the_provider() {
    for provider in KINDS {
        let wire = Wire::new(provider);
        let probe = wire.connector.probe(&ctx(), wire.target(), &credential()).await.unwrap();
        assert_eq!(probe.repository_id, wire.connection.repository_id);
        assert_eq!((&*probe.repository, probe.branch_sha), ("team/repository", base()));
        assert_eq!(probe.clone_url, wire.connection.clone_url);
        let capabilities = probe.capabilities;
        assert_eq!((capabilities.read, capabilities.checks), (Some(true), Some(true)));
        assert_eq!((capabilities.publish, capabilities.merge), (Some(true), Some(true)));
        if provider == Provider::Github {
            assert_eq!(probe.enforced_checks, ["test"]);
            assert_eq!(capabilities.merge_strategy, Some(CapabilitiesMergeStrategy::ProtectedHead));
            assert_eq!(capabilities.review, Nullable::Value(true));
            assert!(capabilities.reasons.is_empty());
        } else {
            assert!(probe.enforced_checks.is_empty());
            assert_eq!(capabilities.merge_strategy, Some(CapabilitiesMergeStrategy::MergeTrain));
            assert_eq!(capabilities.review, Nullable::Value(false));
            assert_eq!(capabilities.reasons, [REVIEW_REASON]);
        }

        let check = &wire.pull().await.checks[0];
        assert_eq!((&*check.name, &check.head_sha), ("test", &head()));
        assert_eq!(check.base_sha, Some(base()));
        assert_eq!(check.status, cstore::CiCheckStatus::Passed);
        assert!(check.trusted && check.enforced);
        for sent in wire.sent() {
            assert!(!format!("{}?{}", sent.path, sent.query).contains("fixture-token"), "{}", sent.path);
        }
    }
}

#[tokio::test]
async fn a_missing_branch_is_not_ready_and_no_other_one_is_read() {
    let wire = Wire::new(Provider::Github);
    wire.state().branch_deleted = true;
    let release = SourceConnection { branch: "release".into(), ..wire.connection.clone() };
    let probe = wire.connector.probe(&ctx(), Target::from(&release), &credential()).await;
    assert_eq!(refusal(probe), Code::NotReady);
    assert_eq!(wire.lines(), ["GET /repos/team/repository", "GET /repos/team/repository/branches/release"]);
}

#[tokio::test]
async fn a_token_whose_scope_is_not_stated_has_an_unknown_right_to_write() {
    let wire = Wire::new(Provider::Github);
    wire.state().scopes = None;
    let capabilities = wire.capabilities().await;
    assert_eq!((capabilities.read, capabilities.publish), (Some(true), None));
    assert_eq!((capabilities.review, capabilities.merge), (Nullable::Null, Some(false)));
    assert_eq!(capabilities.reasons, [MERGE_REASON, TOKEN_REASON, REVIEW_REASON]);
}

#[tokio::test]
async fn a_token_scope_grants_only_what_it_names() {
    let wire = Wire::new(Provider::Github);
    for (scopes, publish) in [("", false), ("read:org", false), ("public_repo", false), ("read:org, repo", true)] {
        wire.state().scopes = Some(scopes);
        assert_eq!(wire.capabilities().await.publish, Some(publish), "{scopes}");
    }
}

#[tokio::test]
async fn an_account_that_cannot_push_neither_publishes_nor_asks_for_reviews() {
    let wire = Wire::new(Provider::Github);
    wire.state().can_push = false;
    let capabilities = wire.capabilities().await;
    assert_eq!((capabilities.read, capabilities.publish), (Some(true), Some(false)));
    assert_eq!((capabilities.review, capabilities.merge), (Nullable::Value(false), Some(false)));
    assert_eq!(capabilities.reasons, [MERGE_REASON, REVIEW_REASON]);
}

#[tokio::test]
async fn reading_the_repository_does_not_grant_reading_its_checks() {
    for provider in KINDS {
        let wire = Wire::new(provider);
        wire.state().deny_checks = true;
        let capabilities = wire.capabilities().await;
        assert_eq!((capabilities.read, capabilities.checks), (Some(true), Some(false)), "{provider}");
        assert_eq!(capabilities.merge, Some(false), "{provider}");
        assert!(wire.writes().is_empty());
    }
}

#[tokio::test]
async fn only_a_protection_nobody_gets_around_makes_a_merge_conditional() {
    let checks = |strict| obj! { "strict" => strict, "contexts" => ["test"] };
    let reviews = |member: &str, value: Value| {
        obj! { "required_approving_review_count" => 1, "dismiss_stale_reviews" => true, member => value }
    };
    let allowances = |users: Value| obj! { "users" => users, "teams" => arr![] }.into();
    let bypass = "bypass_pull_request_allowances";
    for (case, member, value, merges) in [
        ("not strict", "required_status_checks", checks(false), false),
        ("strict", "required_status_checks", checks(true), true),
        ("no checks", "required_status_checks", obj! { "strict" => true }, false),
        ("not for administrators", "enforce_admins", obj! { "enabled" => false }, false),
        (
            "approvals of an earlier head",
            "required_pull_request_reviews",
            reviews("dismiss_stale_reviews", false.into()),
            false,
        ),
        ("fresh approvals", "required_pull_request_reviews", reviews(bypass, allowances(arr![])), true),
        ("somebody bypasses", "required_pull_request_reviews", reviews(bypass, allowances(arr!["a"])), false),
        (
            "a bypass that is no list",
            "required_pull_request_reviews",
            reviews(bypass, allowances("a".into())),
            false,
        ),
    ] {
        let wire = Wire::new(Provider::Github);
        wire.state().protection = Object::new().with(member, value);
        let capabilities = wire.capabilities().await;
        assert_eq!(capabilities.merge, Some(merges), "{case}");
        assert_eq!(capabilities.merge_strategy.is_some(), merges, "{case}");
    }
}

#[tokio::test]
async fn a_repository_name_that_leaves_its_path_is_refused_unsent() {
    let wire = Wire::new(Provider::Github);
    for name in ["team/../other", "team/repository?x=1", "team/repository#x"] {
        let connection = SourceConnection { repository: name.into(), ..wire.connection.clone() };
        let probe = wire.connector.probe(&ctx(), Target::from(&connection), &credential()).await;
        assert_eq!(refusal(probe), Code::InvalidInput, "{name}");
    }
    let elsewhere = SourceConnection { origin: "https://github.example".into(), ..wire.connection.clone() };
    let probe = wire.connector.probe(&ctx(), Target::from(&elsewhere), &credential()).await;
    assert_eq!(refusal(probe), Code::InvalidInput);
    assert!(wire.sent().is_empty());
}
