//! What became of the work on a project's requests, as its runs and pull requests show it.

use std::collections::{HashMap, HashSet};

use base::Result;
use cstore::{Pull, RemotePullState, Run, RunKind, WorkRequest, WorkRequestState};
use ctx::Ctx;
use platform::StateStore;
use records::{Entry, listed};

use crate::revisions::replaces;

/// The stored requests, runs and pull requests of a project.
pub struct ProjectRecords {
    pub requests: Vec<Entry<WorkRequest>>,
    pub runs: Vec<Entry<Run>>,
    pub pulls: Vec<Entry<Pull>>,
}

impl ProjectRecords {
    pub async fn read(ctx: &Ctx, store: &dyn StateStore, project_id: &str) -> Result<ProjectRecords> {
        Ok(ProjectRecords {
            requests: listed(ctx, store, Some(project_id)).await?,
            runs: listed(ctx, store, Some(project_id)).await?,
            pulls: listed(ctx, store, Some(project_id)).await?,
        })
    }

    /// What became of the work, as these records show it.
    pub fn work(&self) -> ProjectWork<'_> {
        ProjectWork::new(
            self.requests.iter().map(|request| &request.value),
            self.runs.iter().map(|run| &run.value),
            self.pulls.iter().map(|pull| &pull.value),
        )
    }
}

/// The requests of a project with what its runs and pull requests say became of them.
pub struct ProjectWork<'a> {
    requests: Vec<&'a WorkRequest>,
    runs: Vec<&'a Run>,
    /// The requests a pull request delivered by one of their own runs merged.
    merged: HashSet<&'a str>,
}

impl<'a> ProjectWork<'a> {
    pub fn new(
        requests: impl IntoIterator<Item = &'a WorkRequest>,
        runs: impl IntoIterator<Item = &'a Run>,
        pulls: impl IntoIterator<Item = &'a Pull>,
    ) -> ProjectWork<'a> {
        let runs: Vec<&Run> = runs.into_iter().collect();
        let request_of: HashMap<&str, &str> =
            runs.iter().filter_map(|run| Some((run.id.as_str(), run.request_id.as_deref()?))).collect();
        let merged = pulls.into_iter().filter(|pull| pull.remote.state == RemotePullState::Merged);
        let merged = merged.filter_map(|pull| request_of.get(pull.run_id.as_str()).copied()).collect();
        ProjectWork { requests: requests.into_iter().collect(), runs, merged }
    }

    /// Whether the request has ended for its split parent: its change merged or it ended without one, cancellation
    /// included. The parent ends when every subtask ended this way.
    pub fn is_finished(&self, request: &WorkRequest) -> bool {
        is_ended(request.state) || self.is_merged(request)
    }

    /// Whether a subtask is one its dependents may build on: its change merged or it ended without a change. A cancelled
    /// subtask is neither, so a subtask that depends on it keeps waiting.
    pub(crate) fn can_be_built_on(&self, request: &WorkRequest) -> bool {
        request.state == WorkRequestState::NoChange || self.is_merged(request)
    }

    fn is_merged(&self, request: &WorkRequest) -> bool {
        self.merged.contains(request.id.as_str())
    }

    /// The sibling subtasks the request still waits for before its code work may start, each as its latest revision: a
    /// dependency that was answered or started afresh finishes when that revision merged or ended without a change.
    pub fn unfinished_dependencies(&self, request: &WorkRequest) -> Vec<&'a WorkRequest> {
        let dependencies = request.depends_on.iter().flatten().filter_map(|id| self.request(id));
        let latest = dependencies.map(|dependency| self.latest_revision(dependency));
        latest.filter(|dependency| !self.can_be_built_on(dependency)).collect()
    }

    fn request(&self, id: &str) -> Option<&'a WorkRequest> {
        self.requests.iter().copied().find(|request| request.id == id)
    }

    /// The latest input revision of the request: an answer or a fresh start replaces a subtask by a newer revision of
    /// the same logical subtask, which carries its work from then on. An edit not applied yet replaces nothing.
    fn latest_revision(&self, request: &'a WorkRequest) -> &'a WorkRequest {
        let mut latest = request;
        // Bounded, so revisions that name each other end.
        for _ in &self.requests {
            let Some(next) = self.requests.iter().find(|other| replaces(other, &latest.id)) else { break };
            latest = next;
        }
        latest
    }

    /// Whether the code work of the logical request started, judged across the revisions it continues: a change run of
    /// one of them was claimed for execution, which pins the run's execution settings. Code work only queued, or refused
    /// or cancelled before its claim, has not started. An answer therefore never turns started work into unstarted work
    /// that a parent's cancellation or revision would silently stop.
    pub(crate) fn is_code_work_started(&self, request: &WorkRequest) -> bool {
        let continued = self.continued_revisions(request);
        self.runs.iter().any(|run| {
            run.kind == RunKind::Change
                && run.request_id.as_deref().is_some_and(|id| continued.contains(id))
                && (run.execution.is_some() || !run.attempts.is_empty() || run.rounds > 0.0)
        })
    }

    /// The input revisions whose work the request continues: itself and, through its predecessors, the earlier revisions
    /// of the same logical request that an answer or a fresh start replaced. The walk stops before an earlier revision
    /// that ended: a fresh revision after it is new work, not the continuation of the ended one.
    fn continued_revisions<'r>(&self, request: &'r WorkRequest) -> HashSet<&'r str>
    where
        'a: 'r,
    {
        let mut continued = HashSet::from([request.id.as_str()]);
        let mut revision = request;
        while let Some(id) = revision.predecessor_id.as_deref().filter(|id| !continued.contains(id)) {
            let previous = self
                .request(id)
                .filter(|previous| previous.logical_key == request.logical_key && !self.is_finished(previous));
            let Some(previous) = previous else { break };
            continued.insert(&previous.id);
            revision = previous;
        }
        continued
    }
}

/// Whether a request of the state has ended whatever became of its change.
pub(crate) fn is_ended(state: WorkRequestState) -> bool {
    matches!(state, WorkRequestState::NoChange | WorkRequestState::Cancelled | WorkRequestState::Done)
}
