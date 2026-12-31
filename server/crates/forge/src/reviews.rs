//! Reviewers and reviews of GitHub pull requests. A GitHub account is its numeric id: GitHub releases a login that was
//! given up for anyone to claim.

use base::Result;
use connectors::source::{Authority, ReviewRequest, ReviewerCheck};
use connectors::values::{WrongShape, child, is_safe_integer, item_child, item_member, js_number, objects, text};
use cstore::{RemotePull, RemotePullState};
use domain::{Code, PullCommit, PullReview, PullReviewState, ReviewStatus, code_of, ensure};
use http::Method;
use indexmap::IndexMap;
use js::{to_lower_case, try_encode_uri_component};
use jsjson::{JsStr, Value, format_number, obj};

use crate::api::{Api, listed, word, written};

const NO_USER_REASON: &str = "GitHub 사용자를 찾을 수 없습니다.";
const NO_PERSON_REASON: &str = "봇·조직 계정은 한 사람을 식별하지 않아 리뷰어로 등록할 수 없습니다.";
const NO_PERMISSION_REASON: &str = "현재 토큰으로 저장소 협업자 권한을 조회할 수 없습니다.";
const NO_ACCESS_REASON: &str = "이 GitHub 사용자는 저장소 접근 권한이 없습니다.";

/// GitHub lists no more commits of a pull request than this.
const MAX_COMMITS: usize = 250;

impl Api<'_> {
    /// Whether the login is one user, not a bot or an organization, with any permission on the repository. Its numeric id is
    /// the identity; the login is only for display. Reading a collaborator's permission needs the right to push; without it
    /// the access stays unknown.
    pub async fn verify_reviewer(&self, login: &str) -> Result<ReviewerCheck> {
        self.require_github()?;
        let login = JsStr::new(login).trim().to_str().filter(|login| is_login(login)).ok_or(Code::InvalidInput)?;
        let Some(user) = self.find(&format!("/users/{login}")).await? else {
            return Ok(ReviewerCheck {
                identity: login.into(),
                display_name: login.into(),
                person: Some(false),
                access: Some(false),
                reasons: vec![NO_USER_REASON.into()],
            });
        };
        let id = user.number("id").filter(|id| is_safe_integer(*id) && *id > 0.0);
        let id = id.ok_or(Code::ProviderUnavailable)?;
        let name = user.member("login");
        let known =
            ReviewerCheck { identity: format_number(id), display_name: text(name)?, ..ReviewerCheck::default() };
        if word(user.member("type")) != "User" {
            return Ok(ReviewerCheck { person: Some(false), reasons: vec![NO_PERSON_REASON.into()], ..known });
        }

        // By the account's present login, not by the spelling that was entered.
        let name = try_encode_uri_component(name.as_js().ok_or(WrongShape)?)?;
        let path = format!("{}/collaborators/{name}/permission", self.repository());
        let permission = match self.find(&path).await {
            Err(error) if code_of(&error) == Code::ProviderDenied => {
                let reasons = vec![NO_PERMISSION_REASON.into()];
                return Ok(ReviewerCheck { person: Some(true), reasons, ..known });
            }
            found => found?.unwrap_or_default(),
        };
        let level = word(permission.member("permission"));
        let access = matches!(level, "admin" | "maintain" | "write" | "triage" | "read");
        let reasons = if access { Vec::new() } else { vec![NO_ACCESS_REASON.into()] };
        Ok(ReviewerCheck { person: Some(true), access: Some(access), reasons, ..known })
    }

    /// The latest review of each account, the commits with their GitHub authors and email addresses, and the requested
    /// reviewers. Bots are marked, so they never count. A pull request with more commits than GitHub lists is incomplete.
    pub async fn review_state(&self, pull: &RemotePull) -> Result<PullReviewState> {
        self.require_github()?;
        let path = format!("{}/pulls/{}", self.repository(), pull.remote_id);
        let (reviews, commits) = (format!("{path}/reviews"), format!("{path}/commits"));
        let requested = format!("{path}/requested_reviewers");
        let (pull, reviews, commits, requested) =
            tokio::join!(self.read(&path), self.pages(&reviews), self.pages(&commits), self.read(&requested));
        let (pull, reviews, commits, requested) = (pull?, reviews?, commits?, requested?);
        let (pull, requested) = (pull.ok_or(Code::NotFound)?, requested.ok_or(Code::NotFound)?);

        let is_whole = commits.len() as f64 == js_number(pull.member("commits")) && commits.len() < MAX_COMMITS;
        Ok(PullReviewState {
            head_sha: text(child(&pull, "head")?.member("sha"))?,
            reviews: latest_reviews(&reviews)?,
            commits: commits.iter().map(commit).collect::<Result<_, _>>()?,
            requested: listed(requested.member("users"))?
                .into_iter()
                .map(|user| written(user.member("id")))
                .collect(),
            rule: None,
            complete: is_whole,
        })
    }

    /// Asks the reviewers, by login, to review the checked head of an open pull request. GitHub has no approval rule of
    /// Milo's to clear, so a request that needs no approval asks nobody.
    pub async fn request_review(
        &self,
        pull: &RemotePull,
        request: &ReviewRequest,
        authority: &dyn Authority,
    ) -> Result<()> {
        self.require_github()?;
        ensure(request.reviewers.len() >= request.required as usize, Code::InvalidInput)?;
        if request.required == 0 {
            return Ok(());
        }
        self.require_open_head(pull).await?;
        authority.check(self.ctx).await?;
        let logins: Value = request.reviewers.iter().map(|reviewer| &reviewer.display_name).collect();
        let path = format!("{}/pulls/{}/requested_reviewers", self.repository(), pull.remote_id);
        self.write(Method::POST, &path, Some(obj! { "reviewers" => logins }), authority).await?;
        Ok(())
    }

    /// Withdraws the request from those of `identities` that are still asked. They are the ones Milo asked; a request a
    /// person made stays.
    pub async fn withdraw_review(
        &self,
        pull: &RemotePull,
        identities: &[String],
        authority: &dyn Authority,
    ) -> Result<()> {
        self.require_github()?;
        self.require_open_head(pull).await?;
        let path = format!("{}/pulls/{}/requested_reviewers", self.repository(), pull.remote_id);
        let requested = self.read(&path).await?.ok_or(Code::NotFound)?;
        let mut logins = Vec::new();
        for user in listed(requested.member("users"))? {
            if identities.contains(&written(user.member("id"))) {
                logins.push(text(user.member("login"))?);
            }
        }
        if logins.is_empty() {
            return Ok(());
        }
        authority.check(self.ctx).await?;
        self.write(Method::DELETE, &path, Some(obj! { "reviewers" => logins }), authority).await?;
        Ok(())
    }

    /// Refuses a pull request that is not open any more or whose head is not the checked one.
    async fn require_open_head(&self, pull: &RemotePull) -> Result<()> {
        let current = self.pull(&pull.remote_id).await?;
        ensure(current.head_sha == pull.head_sha && current.state == RemotePullState::Open, Code::Conflict)
    }
}

/// Whether the text is a GitHub login: 1 to 39 letters, digits and single hyphens between them.
fn is_login(text: &str) -> bool {
    text.len() <= 39
        && text.split('-').all(|part| !part.is_empty() && part.bytes().all(|byte| byte.is_ascii_alphanumeric()))
}

/// Each account's latest approval, change request or dismissal, in the order the accounts first reviewed.
pub(crate) fn latest_reviews(reviews: &[Value]) -> Result<Vec<PullReview>, WrongShape> {
    let mut latest = IndexMap::new();
    for review in reviews {
        let state = match word(item_member(review, "state")?) {
            "APPROVED" => ReviewStatus::Approved,
            "CHANGES_REQUESTED" => ReviewStatus::ChangesRequested,
            "DISMISSED" => ReviewStatus::Dismissed,
            _ => continue,
        };
        let user = item_child(review, "user")?;
        let identity = written(user.member("id"));
        let sha = text(review.member("commit_id")).ok();
        let bot = word(user.member("type")) == "Bot";
        latest.insert(identity.clone(), PullReview { identity, state, sha, bot });
    }
    Ok(latest.into_values().collect())
}

fn commit(commit: &Value) -> Result<PullCommit, WrongShape> {
    // null when GitHub knows no account of the author's.
    let account = match item_member(commit, "author")? {
        Value::Object(account) => Some(account),
        Value::Array(_) => return Err(WrongShape),
        _ => None,
    };
    let author = child(item_child(commit, "commit")?, "author")?;
    let sha = text(commit.member("sha"))?;
    let identity = account.map(|account| account.member("id")).filter(|id| !id.is_undefined());
    let parents = commit.member("parents");
    let parents = match parents {
        Value::Array(_) => {
            let shas = objects(parents)?.into_iter().map(|parent| text(parent.member("sha")));
            Some(shas.collect::<Result<_, _>>()?)
        }
        _ => None,
    };
    Ok(PullCommit {
        sha,
        author_identity: identity.map(written),
        author_email: text(author.member("email")).ok().map(|email| to_lower_case(&email)),
        bot: account.is_some_and(|account| word(account.member("type")) == "Bot"),
        parents,
    })
}
