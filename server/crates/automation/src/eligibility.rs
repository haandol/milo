//! Which pull requests get tier processing.

use base::Result;
use cstore::{
    Baseline, BaselineStatus, Project, ProjectStatus, Pull, RemotePullState, Run, RunKind, WorkRequest,
    WorkRequestState,
};
use ctx::Ctx;
use domain::bootstrap_change;
use records::{required, stored};
use requests::successor_revision;
use review_domain::BOOTSTRAP_UNTIERED;

use crate::automation::Automation;

const BASELINE_PULL: &str = "기준선 초기화 PR은 수동 검토 대상이며 등급을 매기지 않습니다.";
const NOT_DELIVERED: &str = "Milo가 요청 처리에서 전달한 PR만 등급을 매깁니다.";
const PROJECT_INACTIVE: &str = "프로젝트가 실행 가능 상태가 아닙니다.";
const NOT_OPEN: &str = "열린 PR이 아닙니다.";
const DRAFT: &str = "Draft PR은 등급 처리와 병합 대상이 아닙니다.";
const OTHER_TARGET: &str = "연결 브랜치를 대상으로 하지 않는 PR입니다.";
const RUN_STOPPED: &str = "실행이 중단되었습니다.";
const REQUEST_CANCELLED: &str = "원본 요청이 취소되었습니다.";
const SUPERSEDED: &str = "같은 요청의 새 입력 개정이 있어 이 PR의 등급을 매기지 않습니다.";
const NO_BASELINE: &str = "현재 대상 커밋에 채택한 기준선이 필요합니다.";

/// Why a pull request gets no tier processing now.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Ineligible {
    /// It gets no tier.
    Untiered(&'static str),
    /// Its run or request was cancelled, so its review cannot start or finish: it stays high with the reason instead of
    /// losing its judgment.
    Stopped(&'static str),
}

impl Automation {
    /// Why the pull request the run delivered gets no tier processing now; None when it does.
    pub(crate) async fn ineligible(
        &self,
        ctx: &Ctx,
        project: &Project,
        pull: &Pull,
        delivered: &Run,
    ) -> Result<Option<Ineligible>> {
        let store = &*self.context.store;
        let request_id = match untiered(project, pull, delivered) {
            Ok(request_id) => request_id,
            Err(reason) => return Ok(Some(Ineligible::Untiered(reason))),
        };
        if delivered.cancel_requested {
            return Ok(Some(Ineligible::Stopped(RUN_STOPPED)));
        }
        let request = required::<WorkRequest>(ctx, store, request_id).await?.value;
        if request.state == WorkRequestState::Cancelled {
            return Ok(Some(Ineligible::Stopped(REQUEST_CANCELLED)));
        }
        if successor_revision(ctx, store, &request).await?.is_some() {
            return Ok(Some(Ineligible::Untiered(SUPERSEDED)));
        }
        let baseline = self.baseline(ctx, project).await?;
        let is_adopted = baseline.is_some_and(|baseline| {
            baseline.status == BaselineStatus::Adopted
                && baseline.adopted_sha.as_ref() == Some(&pull.remote.base_sha)
        });
        Ok((!is_adopted).then_some(Ineligible::Untiered(NO_BASELINE)))
    }

    /// The project's baseline, whatever its status.
    pub(crate) async fn baseline(&self, ctx: &Ctx, project: &Project) -> Result<Option<Baseline>> {
        let Some(id) = project.baseline_id.as_deref().filter(|id| !id.is_empty()) else { return Ok(None) };
        Ok(stored::<Baseline>(ctx, &*self.context.store, id).await?.map(|baseline| baseline.value))
    }
}

/// The request whose change the pull request delivers, or why its kind or state alone leaves it without a tier.
fn untiered<'a>(project: &Project, pull: &Pull, delivered: &'a Run) -> std::result::Result<&'a str, &'static str> {
    let remote = &pull.remote;
    let request_id = delivered.request_id.as_deref().filter(|id| !id.is_empty());
    if delivered.kind == RunKind::Baseline {
        return Err(BASELINE_PULL);
    }
    let request_id = request_id.filter(|_| delivered.kind == RunKind::Change).ok_or(NOT_DELIVERED)?;
    if project.status != ProjectStatus::Active {
        return Err(PROJECT_INACTIVE);
    }
    if remote.state != RemotePullState::Open {
        return Err(NOT_OPEN);
    }
    // People review and merge a bootstrap change, also once a person took it out of draft.
    if bootstrap_change(delivered.kind, &delivered.profile.checks) {
        return Err(BOOTSTRAP_UNTIERED);
    }
    if remote.draft {
        return Err(DRAFT);
    }
    if remote.base_branch != project.connection.branch {
        return Err(OTHER_TARGET);
    }
    Ok(request_id)
}
