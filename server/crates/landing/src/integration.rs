//! Integrating a target that moved into the pull request.

use base::Result;
use cstore::{EChangeEncoding, FileChange, Pull, PullState, Run, RunKind, RunStatus, User};
use ctx::Ctx;
use delivery::{CONFLICT_END, CONFLICT_START, IntegrateInput, integrate_target};
use domain::recorded_checks_passed;
use jsjson::obj;
use platform::hash;
use pull_tasks::PullTask;
use records::{Entry, listed, required};

use crate::checks::is_published;
use crate::landing::{ISOLATION_LEFT, Landing, Pass, crossed_isolation, is_active};
use crate::marks::Undone;
use crate::repository::Repository;

const EXHAUSTED: &str = "요청 한도를 모두 써서 대상 브랜치 통합을 기다립니다.";
/// Why the integration is left to people after the work instructions of its round failed to render: the round never
/// started and used none of the request's rounds, and the same pinned template would fail again on the next pass.
const TEMPLATE_LEFT: &str =
    "작업 지침 템플릿 오류로 충돌 해결 라운드를 시작하지 않아 대상 브랜치 통합을 사람에게 남깁니다.";
const UNCLEAR_COMMIT: &str = "Milo 커밋의 결과를 확인하고 있어 대상 브랜치 통합을 기다립니다.";
const HUMAN_COMMITS: &str = "사람 커밋이 있어 대상 브랜치 통합을 사람에게 남깁니다.";
const UNREADABLE: &str = "읽을 수 없는 파일 변경이 있어 대상 브랜치 통합을 사람에게 남깁니다.";
const NOTHING_TO_CARRY: &str = "PR에 옮길 변경이 없어 대상 브랜치 통합을 사람에게 남깁니다.";
const BINARY_CONFLICT: &str = "바이너리 파일이 충돌해 대상 브랜치 통합을 사람에게 남깁니다.";
const MARKERS_LEFT: &str = "충돌 표시가 남아 통합하지 않았습니다.";
const CHECKS_FAILED: &str = "충돌 해결 결과가 등록 검사를 통과하지 못했습니다.";

impl Landing {
    /// Integrates the target tip into a pull request whose head is behind it: directly when both sides changed different
    /// files, and otherwise through a counted, isolated round on the tip. A head that nobody but a person can integrate
    /// records why.
    pub(crate) async fn integrate_target(&self, ctx: &Ctx, pass: &Pass<'_>, pull: &Entry<Pull>) -> Result<()> {
        let context = &*self.context;
        let store = &*context.store;
        let Pass { admin, project, .. } = pass;
        let value = &pull.value;
        let head = &value.remote.head_sha;
        let leave = |state, reason| self.mark(ctx, pull, Undone::Integration, state, reason);
        if !is_published(value) {
            // A head Milo does not record may be its own commit whose answer was lost: it waits for the read-back. A person's
            // commit after Milo's last publication is theirs: Milo never rewrites or merges over it.
            return if self.has_unclear_commit(ctx, value).await? {
                leave(PullState::OutcomeUnknown, UNCLEAR_COMMIT).await
            } else {
                leave(PullState::HumanCommits, HUMAN_COMMITS).await
            };
        }
        let runs = listed::<Run>(ctx, store, Some(&project.id)).await?;
        if runs.iter().any(|run| is_resolving(&run.value, &value.id)) {
            return Ok(());
        }
        if !self.has_allowance(ctx, value, &runs).await? {
            return leave(PullState::Exhausted, EXHAUSTED).await;
        }

        let delivered = required::<Run>(ctx, store, &value.run_id).await?.value;
        let tip = &context.current_source(ctx, &admin.id, &project.id).await?.branch_sha;
        let base = value.integrated_base.get().unwrap_or(&delivered.source_sha);
        let repository = Repository::open(ctx, context, project).await?;
        let [base, own, target] = repository.snapshots(ctx, [base, head, tip]).await?;
        let Some(merged) = integrate_target(&base, &own, &target) else {
            return leave(PullState::Unresolved, UNREADABLE).await;
        };
        // A head without changes of its own has nothing to carry onto the tip: people decide what becomes of it.
        if merged.changes.is_empty() {
            return leave(PullState::Unresolved, NOTHING_TO_CARRY).await;
        }
        if merged.binary {
            return leave(PullState::Unresolved, BINARY_CONFLICT).await;
        }
        // A head whose conflict round did not resolve waits for people instead of repeating the same round.
        if Undone::Integration.state_on_head(value) == Some(PullState::Unresolved) {
            return Ok(());
        }
        if merged.conflicts.is_empty() {
            return self.integrate(ctx, admin, value, tip, &merged.changes, None).await;
        }
        let task = PullTask {
            pull_id: value.id.clone(),
            kind: RunKind::PullLand,
            head_sha: head.clone(),
            base_sha: tip.clone(),
            fingerprint: hash(obj! { "land" => &value.id, "head" => head, "tip" => tip }),
            failures: None,
        };
        self.tasks.enqueue_pull_task(ctx, admin, &project.id, task).await.map(drop)
    }

    async fn integrate(
        &self,
        ctx: &Ctx,
        admin: &User,
        pull: &Pull,
        target_sha: &str,
        changes: &[FileChange],
        round: Option<&Run>,
    ) -> Result<()> {
        let input = IntegrateInput { target_sha, changes, is_repair: false, round };
        Box::pin(self.delivery.integrate(ctx, admin, &pull.project_id, &pull.id, input)).await.map(drop)
    }

    /// Follows an ended conflict-resolution round: integrates its result only when every registered check passed and no
    /// conflict marker is left, onto the exact tip and head the round was admitted for, and while the request still stands
    /// behind the pull request's change.
    ///
    /// A round that crossed its isolation leaves the head to people for manual review, and so does a task whose work
    /// instructions failed to render, which the same pinned template would fail again on every pass. A round that did not
    /// finish (cancelled, unknown, a missing tool) proves nothing about the conflict: the next pass considers the pull
    /// request again within the remaining allowance.
    pub async fn resolved(&self, ctx: &Ctx, admin: &User, run: &Run) -> Result<()> {
        let Some(task) = run.pull_task.as_ref().filter(|_| run.kind == RunKind::PullLand) else { return Ok(()) };
        let Some(pull) = &self.pull_on_head(ctx, task).await? else { return Ok(()) };
        let leave = |reason| self.mark(ctx, pull, Undone::Integration, PullState::Unresolved, reason);
        if crossed_isolation(run) {
            return leave(ISOLATION_LEFT).await;
        }
        if self.pause_while_stopped(ctx, pull).await? {
            return Ok(());
        }
        if run.stage == "template_error" {
            return leave(TEMPLATE_LEFT).await;
        }
        if run.status != RunStatus::Completed {
            return Ok(());
        }
        if run.changes.iter().any(has_conflict_marker) {
            return leave(MARKERS_LEFT).await;
        }
        if run.changes.is_empty() || !recorded_checks_passed(&run.profile.checks, &run.checks) {
            return leave(CHECKS_FAILED).await;
        }
        self.integrate(ctx, admin, &pull.value, &task.base_sha, &run.changes, Some(run)).await
    }
}

/// Whether the run is a conflict-resolution round of the pull request that is queued or under way.
fn is_resolving(run: &Run, pull_id: &str) -> bool {
    let is_of_pull = run.pull_task.as_ref().is_some_and(|task| task.pull_id == pull_id);
    run.kind == RunKind::PullLand && is_of_pull && is_active(run.status)
}

fn has_conflict_marker(change: &FileChange) -> bool {
    let is_marked = |content: &String| content.contains(CONFLICT_START) || content.contains(CONFLICT_END);
    change.encoding == EChangeEncoding::Utf8 && change.content.as_ref().is_some_and(is_marked)
}
