//! Whether an IAM identity is one person who can review pull requests of the repository.

use std::sync::LazyLock;

use aws_sdk_iam::Client;
use aws_sdk_iam::types::PolicyEvaluationDecisionType;
use base::Result;
use connectors::source::ReviewerCheck;
use ctx::Ctx;
use domain::{Code, code_of, fail};
use js::ascii_pattern;
use jsjson::JsStr;
use regex::Regex;

use crate::calls::{find, read};
use crate::session::Session;

static USER: LazyLock<Regex> =
    LazyLock::new(|| ascii_pattern(r"^arn:aws:iam::(\d{12}):user/(?:[\w+=,.@-]+/)*([\w+=,.@-]{1,64})$"));
static ROLE_SESSION: LazyLock<Regex> =
    LazyLock::new(|| ascii_pattern(r"^arn:aws:sts::(\d{12}):assumed-role/([\w+=,.@-]{1,64})/([\w+=,.@-]{2,64})$"));
static SHARED: LazyLock<Regex> = LazyLock::new(|| {
    ascii_pattern(r"^arn:aws:(?:iam::\d{12}:(?:root|role/.+|group/.+)|sts::\d{12}:federated-user/.+)$")
});
static REPOSITORY: LazyLock<Regex> = LazyLock::new(|| ascii_pattern(r"^arn:aws:codecommit:[a-z0-9-]+:(\d{12}):"));

/// The reserved path under which IAM Identity Center creates the roles of its permission sets. The path IAM reports for a
/// role is the deciding evidence.
const IDENTITY_CENTER_PATH: &str = "/aws-reserved/sso.amazonaws.com/";

/// What the name of every Identity Center role starts with. IAM names ignore the case of ASCII letters.
const IDENTITY_CENTER_PREFIX: &str = "AWSReservedSSO_";

/// What the access of a reviewer means: reading and approving the pull requests of this repository.
const REVIEW_ACTIONS: [&str; 2] = ["codecommit:GetPullRequest", "codecommit:UpdatePullRequestApprovalState"];

const NO_SUCH_PRINCIPAL: &[&str] = &["NoSuchEntity", "NoSuchEntityException"];

const SHARED_REASON: &str =
    "역할·그룹·루트·페더레이션 사용자처럼 한 사람을 식별하지 않는 IAM 주체는 리뷰어로 등록할 수 없습니다.";
const ORDINARY_SESSION_REASON: &str = "IAM Identity Center가 발급하지 않은 역할 세션은 역할을 맡는 사람이 세션 이름을 정할 수 있어 리뷰어로 등록할 수 없습니다.";

/// An identity that may be one person.
enum Principal<'a> {
    User { account: &'a str, name: &'a str },
    Session { account: &'a str, role: &'a str, name: &'a str },
}

impl<'a> Principal<'a> {
    fn parse(arn: &'a str) -> Option<Principal<'a>> {
        if let Some(user) = USER.captures(arn) {
            let (_, [account, name]) = user.extract();
            return Some(Principal::User { account, name });
        }
        let (_, [account, role, name]) = ROLE_SESSION.captures(arn)?.extract();
        Some(Principal::Session { account, role, name })
    }

    fn account(&self) -> &'a str {
        match self {
            Principal::User { account, .. } | Principal::Session { account, .. } => account,
        }
    }

    /// Whether this is one person as far as the ARN shows: whose session one is, IAM has to say first.
    fn person(&self) -> Option<bool> {
        matches!(self, Principal::User { .. }).then_some(true)
    }
}

/// Whether the name is of the form of an Identity Center role.
fn is_identity_center_role(name: &str) -> bool {
    let Some((prefix, rest)) = name.split_at_checked(IDENTITY_CENTER_PREFIX.len()) else { return false };
    prefix.eq_ignore_ascii_case(IDENTITY_CENTER_PREFIX)
        && !rest.is_empty()
        && rest.bytes().all(|byte| byte.is_ascii_alphanumeric() || b"_+=,.@-".contains(&byte))
}

fn answer(identity: &str, person: Option<bool>, access: Option<bool>, reason: &str) -> ReviewerCheck {
    ReviewerCheck {
        identity: identity.into(),
        display_name: identity.into(),
        person,
        access,
        reasons: vec![reason.into()],
    }
}

/// An identity as an administrator named it. Only a [`Candidate`] is worth asking AWS about.
pub enum Named {
    Refused(ReviewerCheck),
    Candidate(Candidate),
}

/// The ARN of an IAM user or of an Identity Center session.
pub struct Candidate(String);

/// Reads the identity. Whoever assumes an ordinary role chooses the name of the session, so such a session does not name
/// one person; roles, groups, federated users and the account's root are shared.
pub fn named(identity: &str) -> Result<Named> {
    let identity = JsStr::new(identity).trim().well_formed();
    if SHARED.is_match(&identity) {
        return Ok(Named::Refused(answer(&identity, Some(false), None, SHARED_REASON)));
    }
    match Principal::parse(&identity) {
        None => fail(Code::InvalidInput),
        Some(Principal::Session { role, .. }) if !is_identity_center_role(role) => {
            Ok(Named::Refused(answer(&identity, Some(false), None, ORDINARY_SESSION_REASON)))
        }
        Some(_) => Ok(Named::Candidate(Candidate(identity.into_owned()))),
    }
}

/// What IAM knows a principal by.
struct Known {
    /// The canonical ARN of the user or the session.
    identity: String,
    /// The user or the role whose policies decide.
    policy_source: String,
}

impl Session<'_> {
    /// Accepts an IAM user or an Identity Center session of the repository's own AWS account as a reviewer. CodeCommit has
    /// no resource policies, so no principal of another account reaches the repository.
    ///
    /// The identity is the canonical ARN IAM returns. Its access is IAM's own simulation of reading and approving pull
    /// requests of this repository; an organization's policies outside of it can still deny later, which only leaves
    /// approvals missing. It only reads.
    pub async fn verify_reviewer(&self, ctx: &Ctx, candidate: &Candidate) -> Result<ReviewerCheck> {
        let identity = candidate.0.as_str();
        let principal = Principal::parse(identity).ok_or(Code::InvalidInput)?;
        let call = self.codecommit.get_repository().repository_name(self.repository());
        let found = read(ctx, || call.clone().send()).await?;
        let repository = found.repository_metadata.and_then(|metadata| metadata.arn).unwrap_or_default();
        let owner = REPOSITORY.captures(&repository).ok_or(Code::ProviderUnavailable)?;
        let (_, [account]) = owner.extract();
        let check = |access, reason| answer(identity, principal.person(), access, reason);
        if principal.account() != account {
            let reason =
                "저장소와 다른 AWS 계정의 IAM 주체는 이 저장소에 접근할 수 없어 리뷰어로 등록할 수 없습니다.";
            return Ok(check(Some(false), reason));
        }
        let Some(iam) = &self.iam else {
            return Ok(check(None, "IAM 엔드포인트가 허용되지 않아 저장소 접근을 확인할 수 없습니다."));
        };
        Ok(simulated(ctx, iam, identity, &principal, &repository).await.unwrap_or_else(|error| {
            let reason = match code_of(&error) {
                Code::ProviderDenied => {
                    "위임된 역할에 IAM 사용자·역할 조회 또는 정책 시뮬레이션 권한이 없어 접근을 확인할 수 없습니다."
                }
                _ => "저장소 접근을 확인하지 못했습니다.",
            };
            check(None, reason)
        }))
    }
}

/// Looks the principal up in IAM and lets it simulate what a reviewer does.
async fn simulated(
    ctx: &Ctx,
    iam: &Client,
    identity: &str,
    principal: &Principal<'_>,
    repository: &str,
) -> Result<ReviewerCheck> {
    let known = match *principal {
        Principal::User { account, name } => known_user(ctx, iam, identity, account, name).await?,
        Principal::Session { account, role, name } => {
            known_session(ctx, iam, identity, account, role, name).await?
        }
    };
    let known = match known {
        Ok(known) => known,
        Err(refusal) => return Ok(refusal),
    };
    let call = iam
        .simulate_principal_policy()
        .policy_source_arn(&known.policy_source)
        .set_action_names(Some(REVIEW_ACTIONS.map(str::to_owned).to_vec()))
        .resource_arns(repository);
    let Some(simulation) = find(ctx, NO_SUCH_PRINCIPAL, || call.clone().send()).await? else {
        return Ok(answer(identity, None, Some(false), "IAM 주체를 찾을 수 없습니다."));
    };
    let results = simulation.evaluation_results();
    let access = (results.len() == REVIEW_ACTIONS.len())
        .then(|| results.iter().all(|result| result.eval_decision == PolicyEvaluationDecisionType::Allowed));
    let reason = match access {
        Some(true) => None,
        Some(false) => Some("이 IAM 주체는 저장소의 PR 조회·승인 권한이 없습니다."),
        None => Some("저장소 접근 시뮬레이션 결과를 확인하지 못했습니다."),
    };
    Ok(ReviewerCheck {
        display_name: known.identity.clone(),
        identity: known.identity,
        person: Some(true),
        access,
        reasons: reason.map(str::to_owned).into_iter().collect(),
    })
}

/// The user as IAM knows it, or why there is none.
async fn known_user(
    ctx: &Ctx,
    iam: &Client,
    identity: &str,
    account: &str,
    name: &str,
) -> Result<Result<Known, ReviewerCheck>> {
    let call = iam.get_user().user_name(name);
    let found = find(ctx, NO_SUCH_PRINCIPAL, || call.clone().send()).await?;
    let arn = found.and_then(|found| found.user).map(|user| user.arn).filter(|arn| !arn.is_empty());
    let Some(arn) = arn else {
        return Ok(Err(answer(identity, None, Some(false), "IAM 사용자를 찾을 수 없습니다.")));
    };
    match Principal::parse(&arn) {
        Some(Principal::User { account: of, .. }) if of == account => {}
        _ => return fail(Code::ProviderUnavailable),
    }
    Ok(Ok(Known { identity: arn.clone(), policy_source: arn }))
}

/// The Identity Center session as IAM knows its role, or why it is none.
async fn known_session(
    ctx: &Ctx,
    iam: &Client,
    identity: &str,
    account: &str,
    role: &str,
    name: &str,
) -> Result<Result<Known, ReviewerCheck>> {
    let call = iam.get_role().role_name(role);
    let found = find(ctx, NO_SUCH_PRINCIPAL, || call.clone().send()).await?;
    let Some(role) = found.and_then(|found| found.role).filter(|role| !role.arn.is_empty()) else {
        return Ok(Err(answer(identity, None, Some(false), "IAM 역할을 찾을 수 없습니다.")));
    };
    if !role.arn.starts_with(&format!("arn:aws:iam::{account}:role/")) {
        return fail(Code::ProviderUnavailable);
    }
    if !role.path.starts_with(IDENTITY_CENTER_PATH) || !is_identity_center_role(&role.role_name) {
        return Ok(Err(answer(identity, Some(false), None, ORDINARY_SESSION_REASON)));
    }
    let identity = format!("arn:aws:sts::{account}:assumed-role/{}/{name}", role.role_name);
    Ok(Ok(Known { identity, policy_source: role.arn }))
}
