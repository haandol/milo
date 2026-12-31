//! CI: the builds of the CodeBuild projects an administrator registered. No other build and no notification counts.

use std::cmp::Reverse;

use aws_sdk_codebuild::Client;
use aws_sdk_codebuild::primitives::DateTime;
use aws_sdk_codebuild::types::{Build, PhaseContext, StatusType};
use base::{Result, err};
use connectors::source::{Authority, CiFailure};
use cstore::{CiCheck, CiCheckStatus, Nullable, RemotePull};
use ctx::Ctx;
use domain::Code;
use jsjson::JsStr;
use tokio::sync::OnceCell;

use crate::calls::{read, timed};
use crate::pulls::unique;
use crate::session::Session;

/// How many pages of a project's builds are listed whatever the head's commit time.
const PAGES: u32 = 3;

/// How many pages are listed at most while the builds listed may still include one of the head.
const MAX_PAGES: u32 = 20;

/// How much earlier than the head's committer date a build of it may still have started, for the date comes from the
/// committer's clock.
const SKEW_MS: i64 = 60 * 60 * 1000;

/// When a commit was made as CodeCommit reads its committer date, in milliseconds since the epoch. It is read when it is
/// first asked for and only then; a read that failed is not repeated either.
pub struct CommitTime<'a> {
    session: &'a Session<'a>,
    sha: &'a str,
    at: OnceCell<Option<i64>>,
}

impl<'a> CommitTime<'a> {
    pub fn of(session: &'a Session<'a>, sha: &'a str) -> CommitTime<'a> {
        CommitTime { session, sha, at: OnceCell::new() }
    }

    /// None when the time is not known.
    async fn known(&self, ctx: &Ctx) -> Option<i64> {
        *self.at.get_or_init(|| self.read(ctx)).await
    }

    async fn read(&self, ctx: &Ctx) -> Option<i64> {
        let commit = self.session.commit(ctx, self.sha).await.ok()??;
        // The date reads "<seconds> <offset>".
        let seconds = commit.committer()?.date()?.split_whitespace().next()?.parse::<i64>().ok()?;
        seconds.checked_mul(1000).filter(|at| *at > 0)
    }
}

/// The newest build of a project whose source is exactly one commit.
enum Newest {
    Build(Box<Build>),
    /// The project has no build of the commit.
    None,
    /// Whether it has one could not be established.
    Unknown,
}

/// When a build started, in milliseconds since the epoch, rounded to the nearest.
fn millis(time: &DateTime) -> i64 {
    i64::try_from((time.as_nanos() + 500_000).div_euclid(1_000_000)).unwrap_or(i64::MAX)
}

/// Finds the newest build of a registered project that built exactly the head.
///
/// Builds are listed in the service's own order, newest first; an order is never asked for, because the service rejects
/// that for a project with more than 100 builds. A listed build the service cannot return leaves the answer unknown when it
/// may be the newest one of the head: when it is listed before the newest readable build of the head, or when there is no
/// readable one.
///
/// Past the first [`PAGES`] pages the list is followed only while it may still reach a build of the head. No build of a
/// commit starts before the commit was made, so a page with a build that started more than [`SKEW_MS`] before the head's
/// committer date ends the list, and the head has no build. A list that goes on past [`MAX_PAGES`], or past [`PAGES`] while
/// the commit time is not known, leaves the answer unknown.
async fn newest_build(
    ctx: &Ctx,
    client: &Client,
    project: &str,
    head: &str,
    committed: &CommitTime<'_>,
) -> Result<Newest> {
    let list = client.list_builds_for_project().project_name(project);
    let mut token = None;
    let mut unread = false;
    for page in 1.. {
        let listed = read(ctx, || list.clone().set_next_token(token.clone()).send()).await?;
        let ids = listed.ids.unwrap_or_default();
        // Builds on later pages started no later than the earliest one here.
        let mut earliest = None;
        if !ids.is_empty() {
            let batch = client.batch_get_builds().set_ids(Some(ids.clone()));
            let found = read(ctx, || batch.clone().send()).await?;
            earliest = found.builds().iter().filter_map(Build::start_time).map(millis).min();
            let of_head = |build: &&Build| {
                build.project_name() == Some(project) && build.resolved_source_version() == Some(head)
            };
            let newest = found
                .builds()
                .iter()
                .filter(of_head)
                .min_by_key(|build| Reverse(build.start_time().map_or(0, millis)));
            let place = newest.and_then(Build::id).and_then(|id| ids.iter().position(|listed| listed == id));
            let newer = &ids[..place.unwrap_or(ids.len())];
            unread |= newer.iter().any(|id| found.builds_not_found().contains(id));
            if let Some(build) = newest {
                return Ok(if unread { Newest::Unknown } else { Newest::Build(Box::new(build.clone())) });
            }
        }
        token = listed.next_token.filter(|token| !token.is_empty());
        let mut ended = token.is_none();
        if !ended && page >= PAGES {
            let Some(at) = committed.known(ctx).await.filter(|_| page < MAX_PAGES) else {
                return Ok(Newest::Unknown);
            };
            ended = earliest.is_some_and(|earliest| earliest < at - SKEW_MS);
        }
        if ended {
            break;
        }
    }
    Ok(if unread { Newest::Unknown } else { Newest::None })
}

/// The CI result of a registered project for exactly the head, from its newest build. `base` is the target's tip when the
/// head contains it: only then does the result count against the target, because the fast-forward merge lands exactly this
/// commit. Builds that are missing or cannot be read never pass, and a head without a build yet is pending.
pub async fn build_check(
    ctx: &Ctx,
    client: &Client,
    project: &str,
    head: &str,
    base: Option<&str>,
    committed: &CommitTime<'_>,
) -> CiCheck {
    let newest = newest_build(ctx, client, project, head, committed).await;
    let trusted = newest.is_ok();
    let (status, execution) = match newest {
        Ok(Newest::Build(build)) => (build_status(&build), build.id),
        Ok(Newest::None) => (CiCheckStatus::Pending, None),
        Ok(Newest::Unknown) | Err(_) => (CiCheckStatus::Unknown, None),
    };
    CiCheck {
        name: project.into(),
        head_sha: head.into(),
        base_sha: base.map(str::to_owned),
        trusted,
        enforced: trusted,
        // Building again is a new build with an id of its own.
        execution: Nullable::or_absent(execution.filter(|id| !id.is_empty())),
        ..CiCheck::new(status)
    }
}

fn build_status(build: &Build) -> CiCheckStatus {
    match build.build_status() {
        Some(StatusType::Succeeded) if build.build_complete => CiCheckStatus::Passed,
        Some(StatusType::InProgress) => CiCheckStatus::Pending,
        Some(status) if is_failure(status) => CiCheckStatus::Failed,
        _ => CiCheckStatus::Unknown,
    }
}

/// Whether a build with this status ended without success.
fn is_failure(status: &StatusType) -> bool {
    matches!(status, StatusType::Failed | StatusType::Fault | StatusType::TimedOut | StatusType::Stopped)
}

/// What CodeBuild keeps of a failed build: its status, and each phase that did not succeed with its status and messages.
/// None for a build that did not fail.
fn failure_text(project: &str, build: &Build) -> Option<String> {
    let status = build.build_status().filter(|status| is_failure(status))?;
    let mut lines = vec![format!("{project} {}", status.as_str())];
    for phase in build.phases() {
        let Some(status) = phase.phase_status().map(StatusType::as_str) else { continue };
        if matches!(status, "" | "SUCCEEDED") {
            continue;
        }
        let kind = phase.phase_type().map_or("", |kind| kind.as_str());
        lines.push(format!("{kind} {status}"));
        lines.extend(phase.contexts().iter().filter_map(context_text));
    }
    Some(lines.join("\n"))
}

fn context_text(context: &PhaseContext) -> Option<String> {
    let (code, message) = (context.status_code().unwrap_or_default(), context.message().unwrap_or_default());
    if code.is_empty() && message.is_empty() {
        return None;
    }
    Some(JsStr::new(&format!("{code} {message}")).trim().to_string())
}

/// The names that are required checks of the pull request, the only projects that are read or started for it.
fn required<'a>(pull: &'a RemotePull, names: &'a [String]) -> impl Iterator<Item = &'a String> {
    names.iter().filter(|name| pull.checks.iter().any(|check| check.name == **name))
}

impl Session<'_> {
    /// Whether the role can read the CI: every registered project must be there and its builds readable. Without a
    /// registered project or an allowed endpoint that stays unknown. Adds the reasons people read to `reasons`.
    pub async fn can_read_builds(&self, ctx: &Ctx, reasons: &mut Vec<String>) -> Option<bool> {
        let projects = unique(self.target.required_ci);
        if projects.is_empty() {
            reasons.push("필수 CodeBuild 프로젝트가 등록되지 않아 CI 조회를 확인할 수 없습니다.".into());
            return None;
        }
        let Some(client) = &self.codebuild else {
            reasons.push("CodeBuild 엔드포인트가 허용되지 않아 CI 조회를 확인할 수 없습니다.".into());
            return None;
        };
        let mut all = Some(true);
        for project in projects {
            match can_read_project(ctx, client, project, reasons).await {
                Some(true) => {}
                Some(false) => {
                    all = Some(false);
                    reasons
                        .push(format!("위임된 역할로 CodeBuild 프로젝트 {project}의 빌드를 조회할 수 없습니다."));
                }
                None => all = all.filter(|all| !all),
            }
        }
        if all.is_none() {
            reasons.push("필수 CodeBuild 빌드 조회 권한을 확인하지 못했습니다.".into());
        }
        all
    }

    /// The failure text CodeBuild keeps for each named project whose newest build of the head failed. It is the provider's
    /// and the repository's output as it was read; the control service redacts and bounds it before anyone sees it. A
    /// project whose builds cannot be read gives none.
    pub async fn ci_failures(&self, ctx: &Ctx, pull: &RemotePull, names: &[String]) -> Vec<CiFailure> {
        let Some(client) = &self.codebuild else { return Vec::new() };
        let committed = CommitTime::of(self, &pull.head_sha);
        let mut failures = Vec::new();
        for project in required(pull, names) {
            let newest = newest_build(ctx, client, project, &pull.head_sha, &committed).await;
            let Ok(Newest::Build(build)) = newest else { continue };
            failures.extend(failure_text(project, &build).map(|text| CiFailure { name: project.clone(), text }));
        }
        failures
    }

    /// Starts the named required projects again; each builds exactly the head. Answers the names it started.
    pub async fn rerun_checks(
        &self,
        ctx: &Ctx,
        pull: &RemotePull,
        names: &[String],
        authority: &dyn Authority,
    ) -> Result<Vec<String>> {
        let client = self.codebuild.as_ref().ok_or(Code::NotReady)?;
        let mut started = Vec::new();
        for project in required(pull, names) {
            authority.check(ctx).await?;
            let call = client.start_build().project_name(project).source_version(&pull.head_sha);
            // It is sent once and without a time limit of its own. Its failure has no public category.
            let answer = ctx.run(call.send()).await;
            if !matches!(answer, Ok(Ok(_))) {
                return Err(err!("CodeBuild did not start the build"));
            }
            started.push(project.clone());
        }
        Ok(started)
    }
}

/// Whether the role can list the project's builds and read them.
async fn can_read_project(ctx: &Ctx, client: &Client, project: &str, reasons: &mut Vec<String>) -> Option<bool> {
    if let Err(failure) = timed(ctx, client.list_builds_for_project().project_name(project).send()).await {
        let missing = failure.is_one_of(&["ResourceNotFoundException"]);
        if missing {
            reasons.push(format!("등록한 CodeBuild 프로젝트 {project}을(를) 찾을 수 없습니다."));
        }
        return (missing || failure.is_denied()).then_some(false);
    }
    // Asking for a build that cannot exist shows whether the role may read any: an accepted request confirms it, a denial
    // refutes it, and every other answer leaves it unknown.
    let call = client.batch_get_builds().ids(format!("{project}:00000000-0000-0000-0000-000000000000"));
    match timed(ctx, call.send()).await {
        Ok(_) => Some(true),
        Err(failure) => failure.is_denied().then_some(false),
    }
}
