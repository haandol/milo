use std::sync::Arc;

use connectors::source::{Credential, Port, ProbeResult, Providers};
use cstore::{Capabilities, CapabilitiesMergeStrategy, Provider, SourceConnection};
use domain::Code;
use jsjson::{Object, obj};

use crate::aws::oid;
use crate::harness::{Harness, ORIGIN, ROLE, credential, ctx, refusal};
use crate::wire::DETAIL;

const NO_LABELS: &str = "CodeCommit은 PR 라벨을 지원하지 않아 리뷰 등급을 PR 코멘트로만 표시합니다.";

/// Read, publish, checks, review and merge.
fn permissions(result: &ProbeResult) -> [Option<bool>; 5] {
    let Capabilities { read, publish, checks, review, merge, .. } = &result.capabilities;
    [*read, *publish, *checks, review.get().copied(), *merge]
}

const ALL: [Option<bool>; 5] = [Some(true); 5];

#[track_caller]
fn assert_reason(result: &ProbeResult, reason: &str) {
    let reasons = &result.capabilities.reasons;
    assert!(reasons.iter().any(|stated| stated == reason), "{reasons:?}");
}

impl Harness {
    /// Answers every further call with this name so.
    fn answer_with(&self, name: &'static str, answer: Result<Object, &'static str>) {
        self.aws().hook =
            Some(Box::new(move |_, called, _| (called == name).then(|| answer.clone().map(Into::into))));
    }

    async fn probe_of(&self, connection: &SourceConnection) -> base::Result<ProbeResult> {
        self.source.probe(&ctx(), connection.into(), &credential()).await
    }
}

#[tokio::test]
async fn the_role_is_assumed_and_every_capability_confirmed() {
    let harness = Harness::new();
    let result = harness.probe().await;

    let aws = harness.aws();
    let assumed = &aws.assumed[0];
    assert_eq!(assumed.text("RoleArn"), ROLE);
    assert_eq!(assumed.text("ExternalId"), "milo-external-id");
    assert_eq!(assumed.text("DurationSeconds"), "900");
    assert_eq!(assumed.text("RoleSessionName"), "milo-source");
    assert_eq!(aws.calls[0].host, "codecommit.ap-northeast-1.amazonaws.com");
    assert!(aws.calls[0].authorization.contains("ASIASYNTHETIC/"));
    assert!(aws.calls[0].authorization.contains("/ap-northeast-1/codecommit/"));
    let builds = aws.calls.iter().find(|call| call.name == "ListBuildsForProject").unwrap();
    assert_eq!(builds.host, "codebuild.ap-northeast-1.amazonaws.com");
    assert!(builds.authorization.contains("/ap-northeast-1/codebuild/"));

    assert_eq!(result.repository_id, format!("codecommit:{ORIGIN}:repo-uuid"));
    assert_eq!(result.repository, "orders");
    assert_eq!(result.branch_sha, aws.base);
    assert_eq!(result.clone_url, "https://git-codecommit.ap-northeast-1.amazonaws.com/v1/repos/orders");
    assert!(result.enforced_checks.is_empty());
    assert_eq!(permissions(&result), ALL);
    assert_eq!(result.capabilities.merge_strategy, Some(CapabilitiesMergeStrategy::FastForward));
    assert_eq!(result.capabilities.reasons, [NO_LABELS]);
    // The probes are writes that cannot succeed.
    assert_eq!(aws.branches.len(), 1);
    assert_eq!(aws.branch("main"), Some(&*aws.base));
    assert!(aws.pulls.is_empty());
}

#[tokio::test]
async fn ci_and_merge_stay_unverified_without_a_registered_project_or_an_allowed_endpoint() {
    let harness = Harness::new();
    let none = harness.probe_of(&harness.connection).await.unwrap();
    assert_eq!(permissions(&none), [Some(true), Some(true), None, Some(true), None]);
    assert_eq!(none.capabilities.merge_strategy, None);
    assert_reason(&none, "필수 CodeBuild 프로젝트가 등록되지 않아 CI 조회를 확인할 수 없습니다.");
    assert_reason(
        &none,
        "병합 권한은 확인했지만 필수 CodeBuild 결과를 확인할 수 없어 조건부 병합을 사용하지 않습니다.",
    );

    let blocked = harness.adapter(&[ORIGIN]).probe(&ctx(), harness.target(), &credential()).await.unwrap();
    assert_eq!(permissions(&blocked), [Some(true), Some(true), None, Some(true), None]);
    assert_reason(&blocked, "CodeBuild 엔드포인트가 허용되지 않아 CI 조회를 확인할 수 없습니다.");
    assert!(harness.sent("ListBuildsForProject").is_empty());
}

#[tokio::test]
async fn an_unknown_or_unreadable_project_is_no_ci_and_no_merge() {
    let harness = Harness::new();
    let absent = connectors::source::Target { connection: &harness.connection, required_ci: &["absent-ci".into()] };
    let missing = harness.source.probe(&ctx(), absent, &credential()).await.unwrap();
    assert_eq!(permissions(&missing), [Some(true), Some(true), Some(false), Some(true), Some(false)]);
    assert_reason(&missing, "등록한 CodeBuild 프로젝트 absent-ci을(를) 찾을 수 없습니다.");
    harness.aws().denied.insert("BatchGetBuilds");
    let unreadable = harness.probe().await;
    assert_eq!(permissions(&unreadable), [Some(true), Some(true), Some(false), Some(true), Some(false)]);
    assert_reason(&unreadable, "위임된 역할로 CodeBuild 프로젝트 orders-ci의 빌드를 조회할 수 없습니다.");
}

#[tokio::test]
async fn an_unclear_answer_about_builds_leaves_ci_and_merge_unverified() {
    for code in ["ServiceUnavailableException", "ThrottlingException", "InvalidInputException", "TimeoutError"] {
        let harness = Harness::new();
        harness.answer_with("BatchGetBuilds", Err(code));
        let result = harness.probe().await;
        assert_eq!(permissions(&result), [Some(true), Some(true), None, Some(true), None], "{code}");
        assert_eq!(result.capabilities.merge_strategy, None);
        assert_reason(&result, "필수 CodeBuild 빌드 조회 권한을 확인하지 못했습니다.");
        assert!(!format!("{result:?}").contains(DETAIL));
    }
}

#[tokio::test]
async fn an_unclear_answer_about_merging_leaves_it_unverified_and_not_refused() {
    let harness = Harness::new();
    harness.answer_with("MergePullRequestByFastForward", Err("ServiceUnavailableException"));
    let result = harness.probe().await;
    assert_eq!(permissions(&result), [Some(true), Some(true), Some(true), Some(true), None]);
    assert_eq!(result.capabilities.merge_strategy, None);
    assert_reason(&result, "PR fast-forward 병합 권한을 조회로 확인하지 못했습니다.");
}

#[tokio::test]
async fn builds_are_listed_without_an_order_which_a_long_list_refuses() {
    let harness = Harness::new();
    harness.aws().other_builds("older", 150, 0);
    let result = harness.probe().await;
    assert_eq!(permissions(&result), ALL);
    assert_eq!(harness.sent("ListBuildsForProject"), [obj! { "projectName" => "orders-ci" }]);
}

#[tokio::test]
async fn each_denied_permission_is_reported_by_itself() {
    let harness = Harness::new();
    harness.aws().denied.extend(["CreateCommit", "MergePullRequestByFastForward"]);
    let result = harness.probe().await;
    assert_eq!(permissions(&result), [Some(true), Some(false), Some(true), Some(true), Some(false)]);
    assert_reason(&result, "위임된 역할에 브랜치·커밋·PR 작성 권한이 없습니다.");
    assert_reason(&result, "위임된 역할에 PR fast-forward 병합 권한이 없습니다.");
    for denied in ["CreatePullRequestApprovalRule", "PostCommentForPullRequest"] {
        harness.aws().denied = [denied].into();
        let result = harness.probe().await;
        assert_eq!(permissions(&result), [Some(true), Some(true), Some(true), Some(false), Some(true)], "{denied}");
        assert_reason(&result, "위임된 역할에 승인 규칙 관리·승인 상태 조회·코멘트 권한이 없습니다.");
    }
    harness.aws().denied = ["GetFolder"].into();
    let result = harness.probe().await;
    assert_eq!(permissions(&result), [Some(false), Some(true), Some(true), Some(true), Some(true)]);
    assert_reason(&result, "위임된 역할에 코드 읽기 권한이 없습니다.");
}

#[tokio::test]
async fn the_comment_probe_names_two_commits_that_cannot_exist() {
    let harness = Harness::new();
    harness.probe().await;
    let [probe] = harness.sent("PostCommentForPullRequest").try_into().unwrap();
    let (before, after) = (probe.text("beforeCommitId"), probe.text("afterCommitId"));
    assert_eq!((probe.text("pullRequestId").as_str(), probe.text("repositoryName").as_str()), ("0", "orders"));
    for commit in [&before, &after] {
        assert!(commit.len() == 40 && commit.bytes().all(|byte| byte.is_ascii_hexdigit()));
        assert!(!harness.aws().commits.contains_key(commit));
    }
    assert_ne!(before, after);

    harness.answer_with("PostCommentForPullRequest", Err("BeforeCommitIdAndAfterCommitIdAreSameException"));
    let refused = harness.probe().await;
    assert_eq!(permissions(&refused), [Some(true), Some(true), Some(true), None, Some(true)]);
    assert_reason(&refused, "승인 규칙 관리·승인 상태 조회·코멘트 권한을 조회로 확인하지 못했습니다.");
    assert!(harness.aws().pulls.is_empty());
}

#[tokio::test(start_paused = true)]
async fn an_unclear_answer_leaves_only_the_capability_it_decides_unverified() {
    let [read, publish, checks, review, merge] = [0, 1, 2, 3, 4];
    let decided = [
        ("GetFolder", vec![read]),
        ("CreateBranch", vec![publish]),
        ("CreateCommit", vec![publish]),
        ("CreatePullRequest", vec![publish]),
        ("CreatePullRequestApprovalRule", vec![review]),
        ("UpdatePullRequestApprovalRuleContent", vec![review]),
        ("DeletePullRequestApprovalRule", vec![review]),
        ("GetPullRequestApprovalStates", vec![review]),
        ("PostCommentForPullRequest", vec![review]),
        ("MergePullRequestByFastForward", vec![merge]),
        ("ListBuildsForProject", vec![checks, merge]),
    ];
    let unclear = [
        "ServiceUnavailableException",
        "ThrottlingException",
        "InternalFailure",
        "TimeoutError",
        "InvalidPullRequestIdException",
        "InvalidRevisionIdException",
        "InvalidInputException",
        "BeforeCommitIdAndAfterCommitIdAreSameException",
        "",
    ];
    for (name, capabilities) in decided {
        let harness = Harness::new();
        let mut answers = unclear.map(Err).to_vec();
        // A probe that cannot succeed and does is no evidence either; a list of builds is.
        if name != "ListBuildsForProject" {
            answers.push(Ok(Object::new()));
        }
        for answer in answers {
            harness.answer_with(name, answer.clone());
            let result = harness.probe().await;
            let mut expected = ALL;
            for capability in &capabilities {
                expected[*capability] = None;
            }
            assert_eq!(permissions(&result), expected, "{name} {answer:?}");
            let strategy = expected[merge].map(|_| CapabilitiesMergeStrategy::FastForward);
            assert_eq!(result.capabilities.merge_strategy, strategy);
            assert!(!format!("{result:?}").contains(DETAIL));
        }
        assert_eq!(harness.aws().branches.len(), 1);
        assert!(harness.aws().pulls.is_empty());
    }
}

#[tokio::test]
async fn the_branch_and_the_file_of_the_write_probes_exist_nowhere() {
    let harness = Harness::new();
    harness.probe().await;
    harness.probe().await;
    let mut branches: Vec<_> = harness.sent("CreateBranch").iter().map(|input| input.text("branchName")).collect();
    branches.extend(harness.sent("CreateCommit").iter().map(|input| input.text("branchName")));
    branches.sort();
    branches.dedup();
    assert_eq!(branches.len(), 4);
    assert!(branches.iter().all(|branch| branch.starts_with("milo/probe-")));
}

#[tokio::test]
async fn unknown_repositories_and_branches_and_refused_delegations_are_told_apart() {
    let harness = Harness::new();
    let connection = || harness.connection.clone();
    let other = SourceConnection { repository: "other".into(), ..connection() };
    assert_eq!(refusal(harness.probe_of(&other).await), Code::NotFound);
    let missing = SourceConnection { branch: "missing".into(), ..connection() };
    assert_eq!(refusal(harness.probe_of(&missing).await), Code::NotReady);

    let assumed = harness.aws().assumed.len();
    let elsewhere =
        SourceConnection { origin: "https://codecommit.us-east-1.amazonaws.com".into(), ..connection() };
    let foreign = SourceConnection { origin: "https://example.test".into(), ..connection() };
    let unnamed = SourceConnection { repository: "../orders".into(), ..connection() };
    let github = SourceConnection { provider: Provider::Github, ..connection() };
    for refused in [elsewhere, foreign, unnamed, github] {
        assert_eq!(refusal(harness.probe_of(&refused).await), Code::InvalidInput);
    }
    for token in [
        "ghp_not_a_role".to_owned(),
        "[]".to_owned(),
        r#"{"externalId":"milo-external-id"}"#.to_owned(),
        r#"{"roleArn":"arn:aws:iam::123456789012:user/alice"}"#.to_owned(),
        format!(r#"{{"roleArn":"{ROLE}{}"}}"#, "a".repeat(2048)),
        format!(r#"{{"roleArn":"{ROLE}","externalId":null}}"#),
        format!(r#"{{"roleArn":"{ROLE}","externalId":"a b"}}"#),
        format!(r#"{{"roleArn":"{ROLE}","secretAccessKey":"key"}}"#),
    ] {
        let credential = Credential { token: token.clone(), username: None };
        let probed = harness.source.probe(&ctx(), harness.target(), &credential).await;
        assert_eq!(refusal(probed), Code::NotReady, "{token}");
    }
    assert_eq!(harness.aws().assumed.len(), assumed);

    harness.aws().refuse_role = Some("AccessDenied");
    assert_eq!(refusal(harness.probe_of(&harness.connection).await), Code::ProviderDenied);
}

#[tokio::test]
async fn connections_are_sent_to_their_adapter_and_those_without_one_are_refused() {
    let harness = Harness::new();
    let adapter: Arc<dyn Port> = Arc::new(harness.adapter(&[ORIGIN]));
    let providers = Providers::new([(Provider::Codecommit, adapter)]);
    let result = providers.probe(&ctx(), harness.target(), &credential()).await.unwrap();
    assert_eq!(result.repository, "orders");
    let gitlab = SourceConnection {
        provider: Provider::Gitlab,
        origin: "https://gitlab.com".into(),
        ..harness.connection.clone()
    };
    let calls = harness.call_count();
    assert_eq!(refusal(providers.probe(&ctx(), (&gitlab).into(), &credential()).await), Code::NotReady);
    assert_eq!(harness.call_count(), calls);
}

#[tokio::test]
async fn a_repository_that_states_no_id_name_or_clone_address_is_unclear() {
    let whole = obj! {
        "repositoryId" => "repo-uuid",
        "repositoryName" => "orders",
        "cloneUrlHttp" => "https://git-codecommit.ap-northeast-1.amazonaws.com/v1/repos/orders",
    };
    for missing in ["repositoryId", "repositoryName", "cloneUrlHttp"] {
        let harness = Harness::new();
        let mut metadata = whole.clone();
        metadata.delete(missing);
        harness.answer_with("GetRepository", Ok(obj! { "repositoryMetadata" => metadata }));
        assert_eq!(refusal(harness.probe_of(&harness.connection).await), Code::ProviderUnavailable, "{missing}");
    }
    let harness = Harness::new();
    harness.answer_with("GetBranch", Ok(obj! { "branch" => obj! { "commitId" => oid("short")[..39].to_owned() } }));
    assert_eq!(refusal(harness.probe_of(&harness.connection).await), Code::ProviderUnavailable);
}
