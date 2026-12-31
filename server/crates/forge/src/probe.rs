//! What a connection can do, from the provider's own answers.

use base::Result;
use connectors::providerhttp::Options;
use connectors::source::{ProbeResult, is_sha};
use connectors::values::{WrongShape, child, js_number, object, provider_identifier, text, texts};
use cstore::{Capabilities, CapabilitiesMergeStrategy};
use domain::{Code, code_of, ensure};
use http::HeaderMap;
use indexmap::IndexSet;
use js::encode_uri_component;
use jsjson::{Object, Value};
use schemaset::Nullable;

use crate::api::{Api, count, listed_if_any, object_or_none};

const MERGE_REASON: &str = "현재 대상 브랜치의 보호 검사와 조건부 병합 보장을 확인해야 합니다.";
const TOKEN_REASON: &str =
    "현재 토큰의 PR 쓰기 범위가 없거나 조회로 확인되지 않아 자동 머지를 활성화하지 않습니다.";
const REVIEW_REASON: &str = "리뷰어 요청에 필요한 PR 쓰기 권한을 확인하지 못했습니다.";

/// GitLab's access levels.
const DEVELOPER: f64 = 30.0;
const MAINTAINER: f64 = 40.0;

impl Api<'_> {
    /// Establishes each capability of the connection:
    ///
    /// - reading, from the repository and the branch;
    /// - publishing, from the write permission on the repository together with the token's write scope. It is unknown when
    ///   the scope cannot be read, and never granted from the role alone;
    /// - reading checks, from listing the ones of the branch's head;
    /// - review requests and approvals, from the write permission;
    /// - a conditional merge, from the branch's protection.
    ///
    /// What the answers do not establish stays unknown or refused. A missing branch is `not_ready`.
    pub async fn probe(&self) -> Result<ProbeResult> {
        let connection = self.connection;
        let origin = self.http.validate_origin(&connection.origin)?;
        ensure(!["..", "?", "#"].iter().any(|part| connection.repository.contains(part)), Code::InvalidInput)?;

        let (project, stated_scopes) = self.project().await?;
        let branch_path = self.branch_path(&connection.branch)?;
        // A repository without the branch, such as one with no commit yet, is not ready; the provider is not at fault.
        let branch = self.find(&branch_path).await?.ok_or(Code::NotReady)?;
        let protection_path = if self.is_github() {
            format!("{branch_path}/protection")
        } else {
            format!("{}/protected_branches/{}", self.repository(), encode_uri_component(&connection.branch))
        };
        let protection = self.find_readable(&protection_path).await?;

        let permissions = child(&project, "permissions")?;
        let level =
            js::max(access_level(permissions, "project_access")?, access_level(permissions, "group_access")?);
        let scopes =
            if self.is_github() { stated_scopes } else { self.introspected_scopes().await.or(stated_scopes) };
        let role_writes =
            if self.is_github() { permissions.bool("push") == Some(true) } else { level >= DEVELOPER };
        let token_writes = scopes.map(|scopes| self.has_write_scope(&scopes, &project));
        let publish = if role_writes { token_writes } else { Some(false) };

        let branch_sha = self.tip(&branch)?;
        ensure(is_sha(&branch_sha), Code::ProviderUnavailable)?;
        let checks = self.are_checks_readable(&branch_sha).await;

        let (enforced_checks, conditional_merge) = match &protection {
            None => (Vec::new(), None),
            Some(protection) if self.is_github() => {
                let required = required_checks(protection)?;
                let protects = protects_the_head(protection, !required.is_empty())?;
                (required, protects.then_some(CapabilitiesMergeStrategy::ProtectedHead))
            }
            Some(protection) => {
                let trains = is_merged_by_train(&project, protection, level)?;
                (Vec::new(), trains.then_some(CapabilitiesMergeStrategy::MergeTrain))
            }
        };
        let merge = checks == Some(true) && publish == Some(true) && conditional_merge.is_some();
        // Asking for reviewers needs to write pull requests; reading approvals needs only to read the repository.
        let review = if self.is_github() { publish } else { Some(false) };
        let reasons = [
            (!merge, MERGE_REASON),
            (token_writes != Some(true), TOKEN_REASON),
            (review != Some(true), REVIEW_REASON),
        ];

        let id = provider_identifier(project.member("id"))?;
        let (name, clone_url) =
            if self.is_github() { ("full_name", "clone_url") } else { ("path_with_namespace", "http_url_to_repo") };
        Ok(ProbeResult {
            repository_id: format!("{}:{origin}:{id}", connection.provider),
            repository: text(project.member(name))?,
            branch_sha,
            clone_url: text(project.member(clone_url))?,
            capabilities: Capabilities {
                read: Some(true),
                publish,
                checks,
                review: Nullable::or_null(review),
                merge: Some(merge),
                merge_strategy: conditional_merge,
                reasons: reasons.into_iter().filter(|(holds, _)| *holds).map(|(_, reason)| reason.into()).collect(),
            },
            enforced_checks,
        })
    }

    /// The repository, with the scopes of the token when the answer states them.
    async fn project(&self) -> Result<(Object, Option<Vec<String>>)> {
        let (origin, path) = (&self.connection.origin, self.repository());
        let answer = self.http.answer(self.ctx, origin, &path, &self.headers(), Options::default()).await?;
        let project = object_or_none(answer.value)?.ok_or(Code::ProviderUnavailable)?;
        Ok((project, stated_scopes(&answer.headers)))
    }

    /// The scopes GitLab says the token has. None when it does not say; that never grants a merge.
    async fn introspected_scopes(&self) -> Option<Vec<String>> {
        let token = self.find("/api/v4/personal_access_tokens/self").await.ok()??;
        texts(token.member("scopes")).ok()
    }

    fn has_write_scope(&self, scopes: &[String], project: &Object) -> bool {
        let has = |scope: &str| scopes.iter().any(|held| held == scope);
        if self.is_github() {
            has("repo") || project.bool("private") == Some(false) && has("public_repo")
        } else {
            has("api")
        }
    }

    /// Asks for one check of the branch's head: Some(true) when the provider answers a list, Some(false) when it denies
    /// the request, None otherwise.
    async fn are_checks_readable(&self, head: &str) -> Option<bool> {
        let path = if self.is_github() {
            format!("{}/commits/{head}/check-runs?per_page=1", self.repository())
        } else {
            let branch = encode_uri_component(&self.connection.branch);
            format!("{}/pipelines?ref={branch}&per_page=1", self.repository())
        };
        match self.request(&path, Options::default()).await {
            Ok(answer) if self.is_github() => Some(answer.as_object()?.array("check_runs").is_some()),
            Ok(answer) => Some(answer.as_array().is_some()),
            Err(error) => (code_of(&error) == Code::ProviderDenied).then_some(false),
        }
    }
}

/// The scopes the headers of an answer state for the token; None when they state none, not even an empty list.
fn stated_scopes(headers: &HeaderMap) -> Option<Vec<String>> {
    let lists: Vec<_> = headers.get_all("x-oauth-scopes").iter().collect();
    if lists.is_empty() {
        return None;
    }
    let lists = lists.into_iter().map(|list| String::from_utf8_lossy(list.as_bytes()));
    Some(lists.flat_map(|list| list.split(',').map(|scope| scope.trim().to_owned()).collect::<Vec<_>>()).collect())
}

fn access_level(permissions: &Object, source: &str) -> Result<f64, WrongShape> {
    Ok(count(child(permissions, source)?.member("access_level")))
}

/// The names of the status checks a GitHub protection requires, each once, its contexts first.
fn required_checks(protection: &Object) -> Result<Vec<String>, WrongShape> {
    let required = child(protection, "required_status_checks")?;
    let contexts = required.member("contexts");
    let mut names = IndexSet::new();
    if contexts.as_array().is_some() {
        names.extend(texts(contexts)?);
    }
    for check in listed_if_any(required.member("checks"))? {
        names.insert(text(check.member("context"))?);
    }
    Ok(names.into_iter().collect())
}

/// Whether a GitHub protection merges only a head that passed the required checks on the current target: it is strict,
/// binds administrators, lets nobody around it, and forgets approvals of an earlier head where it requires any.
fn protects_the_head(protection: &Object, has_checks: bool) -> Result<bool, WrongShape> {
    let is_true = |value: &Value| value.as_bool() == Some(true);
    let reviews = child(protection, "required_pull_request_reviews")?;
    let is_bypassed = has_bypass(reviews.member("bypass_pull_request_allowances"))?;
    let are_approvals_fresh = count(reviews.member("required_approving_review_count")) == 0.0
        || is_true(reviews.member("dismiss_stale_reviews"));
    let is_strict = is_true(child(protection, "required_status_checks")?.member("strict"));
    let binds_admins = is_true(child(protection, "enforce_admins")?.member("enabled"));
    Ok(is_strict && binds_admins && has_checks && are_approvals_fresh && !is_bypassed)
}

/// Whether anyone is on the lists of those who may merge without the required reviews. A list of another shape may name
/// someone.
fn has_bypass(allowances: &Value) -> Result<bool, WrongShape> {
    if !allowances.truthy() {
        return Ok(false);
    }
    Ok(object(allowances)?.values().any(|list| list.as_array().is_none_or(|list| !list.is_empty())))
}

/// Whether GitLab merges the project's merge requests only on a merge train whose pipeline must succeed, and the token's
/// role may put one on it.
fn is_merged_by_train(project: &Object, protection: &Object, level: f64) -> Result<bool, WrongShape> {
    let may_merge = listed_if_any(protection.member("merge_access_levels"))?.iter().any(|rule| {
        let required = js_number(rule.member("access_level"));
        required > 0.0 && level >= required && !rule.truthy("user_id") && !rule.truthy("group_id")
    });
    let is_on = |setting: &str| project.bool(setting) == Some(true);
    Ok(is_on("merge_trains_enabled")
        && is_on("merge_pipelines_enabled")
        && is_on("only_allow_merge_if_pipeline_succeeds")
        && !is_on("allow_merge_on_skipped_pipeline")
        && level >= MAINTAINER
        && may_merge)
}
