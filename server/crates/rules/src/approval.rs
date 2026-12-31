//! Counts the qualified human approvals of a pull request's head and the approvals a merge needs. Everything it reads
//! of a pull request is untrusted provider data, used only to count qualified approvals; none of it is an approval by
//! itself.

use std::collections::{HashMap, HashSet};
use std::sync::LazyLock;

use cstore::{ApprovalCount, ProjectReviewer, ProjectReviewerStatus, RemotePull, SoloOperationCount};
use domain::{PullCommit, PullReview, PullReviewState, ReviewStatus};
use jsjson::format_number;
use regex::Regex;

/// What an approval count reads.
#[derive(Clone, Debug)]
pub struct CountInput<'a> {
    pub state: &'a PullReviewState,
    /// The approvals a merge needs (see [`required`]).
    pub required: f64,
    /// The project's registered reviewers, active or removed.
    pub reviewers: Vec<&'a ProjectReviewer>,
    /// The user ids of the project's current members.
    pub members: &'a HashSet<String>,
    /// The user who requested the change.
    pub requester_id: Option<&'a str>,
    /// The heads Milo itself published; commits outside them are human commits.
    pub milo_commits: &'a [String],
    /// Whether the project's solo operation is on. While it is on, the count says whether it applied and why.
    pub solo: bool,
    /// The user ids of the project's current members who hold the administrator role and are people, not the
    /// installation agent. Read only under solo operation.
    pub administrators: &'a HashSet<String>,
}

// Why solo operation did or did not apply to a count, as the count shows it while solo operation is on.
pub const SOLO_APPLIED: &str =
    "1인 운영: 요청자가 프로젝트의 유일한 관리자이자 리뷰어라 요청자의 현재 head 승인을 1건까지 셉니다.";
pub const SOLO_NO_REQUESTER: &str = "1인 운영이 켜져 있지만 이 변경에는 요청자가 없어 적용하지 않습니다.";
pub const SOLO_NOT_ADMIN: &str =
    "1인 운영이 켜져 있지만 요청자가 프로젝트 관리자가 아니어서 요청자 승인을 세지 않습니다.";
pub const SOLO_NOT_REVIEWER: &str =
    "1인 운영이 켜져 있지만 요청자가 활성 리뷰어로 등록되지 않아 요청자 승인을 세지 않습니다.";
pub const SOLO_OTHER_REVIEWER: &str =
    "1인 운영이 켜져 있지만 요청자 밖에 리뷰어가 있어 요청자 승인을 세지 않습니다.";
pub const SOLO_OTHER_ADMIN: &str = "1인 운영이 켜져 있지만 요청자 밖에 관리자가 있어 요청자 승인을 세지 않습니다.";
pub const SOLO_AUTHOR: &str = "1인 운영이 켜져 있지만 요청자가 이 head에 커밋을 더해 요청자 승인을 세지 않습니다.";

/// Why a pull request that needs more than one approval waits under solo operation.
pub const SOLO_ONE_APPROVAL: &str = "1인 운영은 요청자 승인 1건만 셀 수 있어, 필요 승인이 2명 이상인 PR은 \
     다른 리뷰어의 승인이나 사람의 직접 병합을 기다립니다.";

/// Counts the qualified approvals of the current head. One approval is an approved review on exactly the current head
/// by an active project reviewer who is still a project member; approvals count per member. The requester (unless solo
/// operation applies), Milo, automation accounts, reviewers who authored a human commit of the head, and reviewers
/// with a later change request or dismissal never count.
///
/// A human commit whose author maps to no reviewer and no provider user stays unattributed and blocks Milo's merge
/// whatever the count. A merge needs at least the required approvers; while the lists were not read completely, no
/// approver counts. Whether solo operation applied never holds a merge by itself.
pub fn count(input: &CountInput<'_>) -> ApprovalCount {
    let state = input.state;
    let active: Vec<&ProjectReviewer> = input
        .reviewers
        .iter()
        .copied()
        .filter(|reviewer| {
            reviewer.status == ProjectReviewerStatus::Active && input.members.contains(&reviewer.user_id)
        })
        .collect();
    let directory = Directory::of(&active);
    let (authors, unattributed) = human_authors(input, &directory);
    let solo = solo_operation(input, &active, &authors);
    let solo_applies = solo.as_ref().is_some_and(|solo| solo.applies);
    // Under solo operation the requester is the only one who could review, so they are not excluded as the requester.
    let qualifies = |reviewer: &ProjectReviewer| {
        (solo_applies || input.requester_id != Some(reviewer.user_id.as_str()))
            && !authors.contains(reviewer.user_id.as_str())
    };

    let mut approvers: Vec<String> = Vec::new();
    if state.complete {
        let approvals = state.reviews.iter().filter(|review| approves(review, &state.head_sha));
        approvers = approvals
            .filter_map(|review| directory.person(&review.identity))
            .filter(|reviewer| qualifies(reviewer))
            .map(|reviewer| reviewer.user_id.clone())
            .collect();
        js::sort_utf16(&mut approvers);
        approvers.dedup();
    }
    let eligible: Vec<String> =
        active.iter().filter(|reviewer| qualifies(reviewer)).map(|reviewer| reviewer.identity.clone()).collect();
    ApprovalCount {
        approvers,
        head_sha: state.head_sha.clone(),
        reasons: reasons(input, &unattributed, eligible.len(), solo_applies),
        required: input.required,
        eligible,
        solo_operation: solo,
        unattributed,
    }
}

/// What keeps the count from being enough, as people read it.
fn reasons(input: &CountInput<'_>, unattributed: &[String], eligible: usize, solo_applies: bool) -> Vec<String> {
    let mut reasons = Vec::new();
    if !unattributed.is_empty() {
        let commits = unattributed.join(", ");
        reasons.push(format!("작성자를 확인하지 못한 사람 커밋이 있어 Milo가 병합하지 않습니다: {commits}"));
    }
    if !input.state.complete {
        reasons.push("리뷰·커밋 목록을 모두 읽지 못해 승인 수를 확정하지 못했습니다.".to_owned());
    }
    if (eligible as f64) < input.required {
        let required = format_number(input.required);
        reasons.push(format!("자격 리뷰어가 {eligible}명으로 필요 승인 {required}명보다 적습니다."));
        if solo_applies && input.required > 1.0 {
            reasons.push(SOLO_ONE_APPROVAL.to_owned());
        }
    }
    reasons
}

/// Whether the review is a person's approval of exactly this head.
fn approves(review: &PullReview, head_sha: &str) -> bool {
    !review.bot && review.state == ReviewStatus::Approved && review.sha.as_deref() == Some(head_sha)
}

/// The active reviewers by the person they name and by their commit emails. The later of two reviewers of one person
/// or email is the one found.
struct Directory<'a> {
    by_person: HashMap<String, &'a ProjectReviewer>,
    by_email: HashMap<String, &'a ProjectReviewer>,
}

impl<'a> Directory<'a> {
    fn of(active: &[&'a ProjectReviewer]) -> Directory<'a> {
        let emails = |reviewer: &&'a ProjectReviewer| {
            let reviewer = *reviewer;
            reviewer.commit_emails.iter().map(move |email| (js::to_lower_case(email), reviewer))
        };
        Directory {
            by_person: active.iter().map(|reviewer| (reviewer_person(&reviewer.identity), *reviewer)).collect(),
            by_email: active.iter().flat_map(emails).collect(),
        }
    }

    fn person(&self, identity: &str) -> Option<&'a ProjectReviewer> {
        self.by_person.get(&reviewer_person(identity)).copied()
    }

    /// The reviewer who authored a commit, by the author's provider account and else by their email.
    fn author(&self, commit: &PullCommit) -> Option<&'a ProjectReviewer> {
        let by_identity = named(&commit.author_identity).and_then(|identity| self.person(identity));
        by_identity.or_else(|| self.by_email.get(&js::to_lower_case(named(&commit.author_email)?)).copied())
    }
}

/// The text, None when the provider left it empty.
fn named(text: &Option<String>) -> Option<&str> {
    text.as_deref().filter(|text| !text.is_empty())
}

/// The user ids of the reviewers who authored a human commit of the pull request, and the human commits whose author
/// is neither a reviewer nor a provider user.
fn human_authors<'a>(input: &CountInput<'a>, directory: &Directory<'a>) -> (HashSet<&'a str>, Vec<String>) {
    let mut authors = HashSet::new();
    let mut unattributed = Vec::new();
    for commit in
        input.state.commits.iter().filter(|commit| !commit.bot && !input.milo_commits.contains(&commit.sha))
    {
        if let Some(reviewer) = directory.author(commit) {
            authors.insert(reviewer.user_id.as_str());
        } else if named(&commit.author_identity).is_none() {
            unattributed.push(commit.sha.clone());
        }
    }
    (authors, unattributed)
}

/// Whether solo operation applies to the count, and why; None while it is off. The requester's own commit on the head
/// is their code, so their approval is no review of it, solo or not.
fn solo_operation(
    input: &CountInput<'_>,
    active: &[&ProjectReviewer],
    authors: &HashSet<&str>,
) -> Option<SoloOperationCount> {
    if !input.solo {
        return None;
    }
    let hindrance = match input.requester_id.filter(|requester| !requester.is_empty()) {
        None => Some(SOLO_NO_REQUESTER),
        Some(requester) => {
            solo_hindrance(input, active, requester).or_else(|| authors.contains(requester).then_some(SOLO_AUTHOR))
        }
    };
    let reason = hindrance.unwrap_or(SOLO_APPLIED).to_owned();
    Some(SoloOperationCount { applies: hindrance.is_none(), reason })
}

/// Why the project is not the requester's alone: the requester must be a current administrator with an active reviewer
/// registration, and no other current member may hold an active registration or, being a person, the administrator role.
fn solo_hindrance(input: &CountInput<'_>, active: &[&ProjectReviewer], requester: &str) -> Option<&'static str> {
    if !input.members.contains(requester) || !input.administrators.contains(requester) {
        Some(SOLO_NOT_ADMIN)
    } else if active.iter().any(|reviewer| reviewer.user_id != requester) {
        Some(SOLO_OTHER_REVIEWER)
    } else if active.is_empty() {
        Some(SOLO_NOT_REVIEWER)
    } else if input.administrators.iter().any(|id| id != requester && input.members.contains(id)) {
        Some(SOLO_OTHER_ADMIN)
    } else {
        None
    }
}

/// The qualified approvals a judged pull request needs: its tier's count, or the larger count the repository's own
/// protection requires of every pull request. A protection count the provider could not read adds nothing here, and
/// Milo never merges while it stays unknown.
pub fn required(tier_approvals: f64, remote: &RemotePull) -> f64 {
    js::max(tier_approvals, remote.required_approvals.get().copied().unwrap_or(0.0))
}

/// An IAM Identity Center session ARN with its ASCII letters lowered.
static IDENTITY_CENTER_SESSION: LazyLock<Regex> = LazyLock::new(|| {
    js::ascii_pattern(r"^arn:aws:sts::(\d{12}):assumed-role/awsreservedsso_[\w+=,.@-]+/([\w+=,.@-]{2,64})$")
});

/// The person a reviewer identity names, for keeping one person to one project reviewer. IAM Identity Center signs a
/// person in under every permission set assigned to them with their user name as the session name, so its sessions in
/// one AWS account name the same person whatever the permission set. Every other identity, such as an IAM user ARN or
/// a GitHub user id, names itself. Case is ignored.
pub fn reviewer_person(identity: &str) -> String {
    match IDENTITY_CENTER_SESSION.captures(&identity.to_ascii_lowercase()) {
        Some(session) => format!("aws:{}:identity-center:{}", &session[1], &session[2]),
        None => js::to_lower_case(identity),
    }
}
