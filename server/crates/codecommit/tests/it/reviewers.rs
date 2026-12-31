use codecommit::Source;
use connectors::source::{Port, ReviewerCheck};
use domain::Code;
use jsjson::{arr, obj};

use crate::aws::{ALICE, REPOSITORY_ARN, Role, SSO_ROLE, SSO_ROLE_ARN};
use crate::harness::{CODEBUILD, Harness, ORIGIN, credential, ctx, refusal};

const ORDINARY: &str = "IAM Identity Center가 발급하지 않은 역할 세션은 역할을 맡는 사람이 세션 이름을 정할 수 있어 리뷰어로 등록할 수 없습니다.";

/// A person who can review.
fn accepted(identity: &str) -> ReviewerCheck {
    ReviewerCheck {
        identity: identity.into(),
        display_name: identity.into(),
        person: Some(true),
        access: Some(true),
        reasons: Vec::new(),
    }
}

impl Harness {
    async fn verify_with(&self, source: &Source, identity: &str) -> ReviewerCheck {
        source.verify_reviewer(&ctx(), &self.connection, &credential(), identity).await.unwrap()
    }

    async fn verify(&self, identity: &str) -> ReviewerCheck {
        self.verify_with(&self.source, identity).await
    }

    fn decide(&self, principal: &'static str, decision: &'static str) {
        self.aws().decisions.insert(principal, decision);
    }

    /// How often IAM was asked about anyone.
    fn iam_calls(&self) -> usize {
        ["GetUser", "GetRole", "SimulatePrincipalPolicy"].map(|name| self.sent(name).len()).iter().sum()
    }
}

#[tokio::test]
async fn a_user_of_the_account_is_accepted_with_the_arn_iam_returns() {
    let harness = Harness::new();
    harness.decide(ALICE, "allowed");
    assert_eq!(harness.verify(" arn:aws:iam::123456789012:user/alice\n").await, accepted(ALICE));
    assert_eq!(harness.sent("GetUser"), [obj! { "UserName" => "alice" }]);
    let simulation = obj! {
        "ActionNames" => arr!["codecommit:GetPullRequest", "codecommit:UpdatePullRequestApprovalState"],
        "PolicySourceArn" => ALICE,
        "ResourceArns" => arr![REPOSITORY_ARN],
    };
    assert_eq!(harness.sent("SimulatePrincipalPolicy"), [simulation]);
    {
        let aws = harness.aws();
        let call = aws.calls.last().unwrap();
        assert_eq!(call.host, "iam.amazonaws.com");
        assert!(call.authorization.contains("/us-east-1/iam/"));
    }
    // The same user under another path or case is the one IAM knows.
    assert_eq!(harness.verify("arn:aws:iam::123456789012:user/x/ALICE").await, accepted(ALICE));

    harness.decide(ALICE, "implicitDeny");
    let refused = ReviewerCheck {
        access: Some(false),
        reasons: vec!["이 IAM 주체는 저장소의 PR 조회·승인 권한이 없습니다.".into()],
        ..accepted(ALICE)
    };
    assert_eq!(harness.verify(ALICE).await, refused);
}

#[tokio::test]
async fn a_session_of_identity_center_is_accepted_with_the_role_iam_returns() {
    let harness = Harness::new();
    harness.decide(SSO_ROLE_ARN, "allowed");
    let session = |role: &str| format!("arn:aws:sts::123456789012:assumed-role/{role}/bob@example.com");
    let lowered = SSO_ROLE.to_lowercase();
    assert_eq!(harness.verify(&session(&lowered)).await, accepted(&session(SSO_ROLE)));
    assert_eq!(harness.sent("GetRole"), [obj! { "RoleName" => lowered }]);
    assert_eq!(harness.sent("SimulatePrincipalPolicy")[0].text("PolicySourceArn"), SSO_ROLE_ARN);
    let unknown = harness.verify(&session("AWSReservedSSO_Nobody_1")).await;
    assert_eq!((unknown.person, unknown.access), (None, Some(false)));
    assert_eq!(unknown.reasons, ["IAM 역할을 찾을 수 없습니다."]);
}

#[tokio::test]
async fn a_session_of_an_ordinary_role_is_refused_even_under_a_reserved_name() {
    let harness = Harness::new();
    let ordinary = harness.verify("arn:aws:sts::123456789012:assumed-role/reviewers/bob@example.com").await;
    assert_eq!((ordinary.person, ordinary.access), (Some(false), None));
    assert_eq!(ordinary.reasons, [ORDINARY]);
    // Whoever assumes the role chooses the name, so no answer of AWS could make it one person.
    assert_eq!((harness.call_count(), harness.aws().assumed.len()), (0, 0));

    const DISGUISED: Role = Role {
        arn: "arn:aws:iam::123456789012:role/team/AWSReservedSSO_Fake_1",
        path: "/team/",
        name: "AWSReservedSSO_Fake_1",
    };
    harness.aws().roles.insert(DISGUISED.name.to_lowercase(), DISGUISED);
    harness.decide(DISGUISED.arn, "allowed");
    let session = "arn:aws:sts::123456789012:assumed-role/AWSReservedSSO_Fake_1/mallory";
    let disguised = harness.verify(session).await;
    assert_eq!((disguised.person, disguised.access), (Some(false), None));
    assert_eq!(disguised.reasons, [ORDINARY]);
    assert!(harness.sent("SimulatePrincipalPolicy").is_empty());
}

#[tokio::test]
async fn a_principal_of_another_account_is_refused_without_asking_iam() {
    let harness = Harness::new();
    let session = format!("arn:aws:sts::999999999999:assumed-role/{SSO_ROLE}/mallory");
    for (foreign, person) in [(session.as_str(), None), ("arn:aws:iam::999999999999:user/mallory", Some(true))] {
        let check = harness.verify(foreign).await;
        assert_eq!((check.person, check.access), (person, Some(false)));
        assert_eq!(
            check.reasons,
            ["저장소와 다른 AWS 계정의 IAM 주체는 이 저장소에 접근할 수 없어 리뷰어로 등록할 수 없습니다."]
        );
    }
    assert_eq!(harness.iam_calls(), 0);
}

#[tokio::test]
async fn a_shared_principal_and_what_is_none_never_reach_aws() {
    let harness = Harness::new();
    for shared in [
        "arn:aws:iam::123456789012:role/reviewers",
        "arn:aws:iam::123456789012:root",
        "arn:aws:iam::123456789012:group/reviewers",
        "arn:aws:sts::123456789012:federated-user/bob",
    ] {
        let check = harness.verify(shared).await;
        assert_eq!((check.person, check.access), (Some(false), None), "{shared}");
        assert_eq!(check.reasons.len(), 1);
    }
    for none in ["alice", "", "arn:aws:iam::123456789012:user/", "arn:aws:iam::123456789012:user/a b"] {
        let check = harness.source.verify_reviewer(&ctx(), &harness.connection, &credential(), none).await;
        assert_eq!(refusal(check), Code::InvalidInput, "{none}");
    }
    assert_eq!((harness.call_count(), harness.aws().assumed.len()), (0, 0));
}

#[tokio::test]
async fn access_stays_unknown_when_iam_cannot_answer() {
    let harness = Harness::new();
    harness.decide(ALICE, "allowed");
    let unknown = |reason: &str| ReviewerCheck { access: None, reasons: vec![reason.into()], ..accepted(ALICE) };
    let blocked = harness.verify_with(&harness.adapter(&[ORIGIN, CODEBUILD]), ALICE).await;
    assert_eq!(blocked, unknown("IAM 엔드포인트가 허용되지 않아 저장소 접근을 확인할 수 없습니다."));
    assert_eq!(harness.iam_calls(), 0);

    let denied = "위임된 역할에 IAM 사용자·역할 조회 또는 정책 시뮬레이션 권한이 없어 접근을 확인할 수 없습니다.";
    for name in ["GetUser", "SimulatePrincipalPolicy"] {
        harness.aws().denied = [name].into();
        assert_eq!(harness.verify(ALICE).await, unknown(denied), "{name}");
    }
    harness.aws().denied.clear();
    harness.aws().failing.insert("SimulatePrincipalPolicy");
    assert_eq!(harness.verify(ALICE).await, unknown("저장소 접근을 확인하지 못했습니다."));
    harness.aws().failing.clear();
    harness.aws().hook = Some(Box::new(|_, name, _| {
        let one = arr![obj! { "EvalActionName" => "codecommit:GetPullRequest", "EvalDecision" => "allowed" }];
        (name == "SimulatePrincipalPolicy").then(|| Ok(obj! { "EvaluationResults" => one }.into()))
    }));
    assert_eq!(harness.verify(ALICE).await, unknown("저장소 접근 시뮬레이션 결과를 확인하지 못했습니다."));
}

#[tokio::test]
async fn nobody_is_accepted_whom_iam_does_not_know() {
    let harness = Harness::new();
    let nobody = harness.verify("arn:aws:iam::123456789012:user/nobody").await;
    assert_eq!((nobody.person, nobody.access), (None, Some(false)));
    assert_eq!(nobody.reasons, ["IAM 사용자를 찾을 수 없습니다."]);
    // The user is there and gone before its policies are simulated.
    let gone = harness.verify(ALICE).await;
    assert_eq!((gone.person, gone.access), (None, Some(false)));
    assert_eq!(gone.reasons, ["IAM 주체를 찾을 수 없습니다."]);
}
