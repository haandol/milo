//! The split of a request into subtasks.

use std::collections::{HashMap, HashSet};

use base::Result;
use cstore::{Analysis, AnalysisSubtask, RequestKind, RunKind, WorkRequest, WorkRequestOrigin, WorkRequestState};
use ctx::Ctx;
use domain::Code;
use indexmap::IndexMap;
use jsjson::{Value, format_number, obj};
use platform::{Context, StateStore, hash_text};
use records::{Entry, put, stored};
use rules::request_answers::body_with_answers;
use store::Redactor;

use crate::discoveries::{DISCOVERIES_MAX, Finder, discover};
use crate::new_requests::{child_id, child_record, direct_source};
use crate::order::dependency_order;
use crate::project_work::{ProjectRecords, ProjectWork};
use crate::revisions::{is_subtask, replaced_revisions, replaces, split_parent_id};
use crate::split_ends::{confirm_parent_revision, stop_open_runs, stop_unstarted};

/// The most subtasks a split has.
const SUBTASKS_MAX: usize = 8;

/// The subtasks in dependency order when they are a usable split: 2 to [`SUBTASKS_MAX`] of them with unique keys whose
/// dependencies name other subtasks, each once, and form no cycle. None for anything else, and the request is handled
/// whole.
pub(crate) fn valid_split(subtasks: &[AnalysisSubtask]) -> Option<Vec<&AnalysisSubtask>> {
    if !(2..=SUBTASKS_MAX).contains(&subtasks.len()) {
        return None;
    }
    let by_key: HashMap<&str, &AnalysisSubtask> =
        subtasks.iter().map(|subtask| (subtask.key.as_str(), subtask)).collect();
    let names_others_once = |subtask: &AnalysisSubtask| {
        let named: HashSet<&str> = subtask.depends_on.iter().map(String::as_str).collect();
        named.len() == subtask.depends_on.len()
            && named.iter().all(|key| *key != subtask.key && by_key.contains_key(key))
    };
    if by_key.len() != subtasks.len() || !subtasks.iter().all(names_others_once) {
        return None;
    }
    let dependencies = by_key.iter().map(|(key, subtask)| (*key, subtask.depends_on.as_slice())).collect();
    let keys = dependency_order(subtasks.iter().map(|subtask| subtask.key.as_str()), &dependencies)?;
    Some(keys.into_iter().filter_map(|key| by_key.get(key).copied()).collect())
}

/// Why the decomposition rules refuse work of the kind on the request now; None when they allow it. Every entry that
/// starts request work applies them: admission, resumption, and the checks before a run's claim and each of its rounds
/// (`in_progress` marks the checks made around a model call already running).
///
/// - A split request, and one whose subtasks all ended, does no analysis, decision drafting or code work of its own
///   (`not_ready`): its subtasks carry the work.
/// - A subtask whose code work has not started, judged across the revisions it continues, starts nothing once its parent
///   is cancelled (`cancelled`).
/// - A subtask whose parent revision was replaced starts no further work (`conflict`); only the model call already in
///   progress keeps its input.
/// - A subtask's code work starts, and each of its rounds continues, only while every subtask it depends on merged or
///   ended without a change (`not_ready`).
pub async fn decomposition_refusal(
    ctx: &Ctx,
    store: &dyn StateStore,
    request: &WorkRequest,
    kind: RunKind,
    in_progress: bool,
) -> Result<Option<Code>> {
    if matches!(kind, RunKind::Analysis | RunKind::Decision | RunKind::Change)
        && matches!(request.state, WorkRequestState::Split | WorkRequestState::Done)
    {
        return Ok(Some(Code::NotReady));
    }
    let Some(parent_id) = split_parent_id(request).filter(|_| kind != RunKind::Review) else { return Ok(None) };
    let parent = stored::<WorkRequest>(ctx, store, parent_id).await?;
    let records = ProjectRecords::read(ctx, store, &request.project_id).await?;
    let work = records.work();
    let is_parent_cancelled =
        parent.as_ref().is_some_and(|parent| parent.value.state == WorkRequestState::Cancelled);
    if is_parent_cancelled && !work.is_code_work_started(request) {
        return Ok(Some(Code::Cancelled));
    }
    if in_progress {
        return Ok(None);
    }
    if parent.is_some() && records.requests.iter().any(|other| replaces(&other.value, parent_id)) {
        return Ok(Some(Code::Conflict));
    }
    let waits = kind == RunKind::Change && !work.unfinished_dependencies(request).is_empty();
    Ok(waits.then_some(Code::NotReady))
}

/// Creates child requests for a valid split and discovered requests for found work, inside the analysis acceptance
/// transaction, and answers whether the parent was split. `analysis` is the accepted analysis of the parent. Only a
/// top-level request Milo did not create does this. Creation only queues analysis: every child still passes the same
/// decision, tier, approval and allowance boundaries.
///
/// A logical subtask is every input revision sharing one logical key (its parent's logical key and its key in the
/// split); answers and fresh starts add revisions, each naming the one it replaces as predecessor. These rules, and the
/// ones fed by them, keep four invariants for it:
///
/// 1. At most one current request per logical key. A revision is current until a newer one names it as its predecessor;
///    a split reuses the current revision of each key it names, whether it is still in an earlier split of this parent
///    or was continued as its owner's own work, and never creates a second one.
/// 2. Whether code work started is judged across the revisions a subtask continues, so an answer or a fresh start never
///    turns started work into unstarted work that is silently stopped.
/// 3. A fresh revision carries the answers recorded on the revision it replaces, appended to its new text.
/// 4. A pull request merges automatically only for a ready request whose current analysis admitted the code work that
///    produced it (see [`delivered_under_current_analysis`](crate::delivered_under_current_analysis)), so a re-analysis,
///    a split or a confirmation never lets an earlier analysis's change through.
///
/// Together with them, a subtask's premise includes its parent's current revision and the goal that revision's split
/// gives it. The analysis of a newer parent revision therefore settles the current revision of every subtask its logical
/// parent has had:
///
/// - Kept by the new split: one that merged or ended without a change moves to the new revision as finished while its
///   goal stays the same, and starts afresh on a changed goal; one whose text stays the same moves; one whose code work
///   started and that holds an analysis moves, keeping its work, but waits for its owner to confirm the changed premise;
///   any other, unstarted, cancelled or not analysed yet, starts afresh: a new revision with the revised text and the
///   carried answers, waiting for analysis, while the replaced revision stays as history.
/// - No longer in the new split: one that ended stays as it ended, one whose code work started waits for its owner's
///   confirmation, and any other stops. A revision continued as its owner's own work stays so.
///
/// Discovered work is one request per title: its parent never creates it twice, and work the project already has open,
/// from whichever request, is not created again.
pub async fn decompose(
    ctx: &Ctx,
    context: &Context,
    parent: &Entry<WorkRequest>,
    analysis: &Analysis,
) -> Result<bool> {
    let parent = &parent.value;
    // A subtask or discovered request, even one continued as its owner's own work, never splits or discovers.
    if parent.parent_id.is_value() || parent.origin.is_value() {
        return Ok(false);
    }
    let records = ProjectRecords::read(ctx, &*context.store, &parent.project_id).await?;
    let is_worked = !matches!(analysis.kind, RequestKind::NoChange | RequestKind::Clarification);
    let split = analysis.subtasks.as_deref().filter(|_| is_worked).and_then(valid_split);
    let decomposition = Decomposition {
        ctx,
        context,
        parent,
        records: &records,
        work: records.work(),
        redactor: context.store.redactor(ctx, &parent.project_id).await?,
        current: current_subtasks(&records.requests),
    };
    let settled = decomposition.settle(split.as_deref().unwrap_or_default()).await?;
    decomposition.settle_dropped(&settled).await?;
    let discoveries = analysis.discoveries.as_deref().filter(|_| analysis.kind != RequestKind::Clarification);
    let discoveries = discoveries.unwrap_or_default();
    let discoveries = discoveries.get(..DISCOVERIES_MAX).unwrap_or(discoveries);
    discover(ctx, context, parent, discoveries, &records, Finder::Analysis).await?;
    Ok(split.is_some())
}

/// The current revision of every logical subtask of the project, by its logical key.
fn current_subtasks(requests: &[Entry<WorkRequest>]) -> IndexMap<&str, &Entry<WorkRequest>> {
    let replaced = replaced_revisions(requests.iter().map(|request| &request.value));
    let current = requests
        .iter()
        .filter(|request| is_subtask(&request.value) && !replaced.contains(request.value.id.as_str()));
    current.map(|request| (request.value.logical_key.as_str(), request)).collect()
}

/// What becomes of the current revision of a subtask the new split keeps.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Carried {
    /// It moves to the new parent revision as it is.
    Kept,
    /// It moves there, and its owner confirms the changed premise.
    Confirmed,
    /// A new revision with the revised text replaces it.
    Afresh,
}

/// A subtask as the new split states it.
struct Stated<'a> {
    key: &'a str,
    logical_key: String,
    title: String,
    goal: String,
    /// The fixed request text.
    text: String,
    depends_on: Vec<String>,
}

/// The settling of a parent revision's split on the project as it was found.
struct Decomposition<'a> {
    ctx: &'a Ctx,
    context: &'a Context,
    parent: &'a WorkRequest,
    records: &'a ProjectRecords,
    work: ProjectWork<'a>,
    redactor: Redactor,
    /// The current revision of every logical subtask of the project, by its logical key.
    current: IndexMap<&'a str, &'a Entry<WorkRequest>>,
}

impl<'a> Decomposition<'a> {
    /// Moves or starts each subtask of the split, which is in dependency order, and answers their logical keys.
    async fn settle(&self, split: &[&AnalysisSubtask]) -> Result<HashSet<String>> {
        let mut settled = HashSet::new();
        let mut ids: HashMap<&str, String> = HashMap::new();
        for (index, subtask) in split.iter().enumerate() {
            let goal = self.redactor.redact(&subtask.goal);
            let stated = Stated {
                key: &subtask.key,
                logical_key: hash_text(format!("{}:subtask:{}", self.parent.logical_key, subtask.key)),
                title: self.redactor.redact(&subtask.title),
                text: subtask_text(index, split.len(), &goal, self.parent),
                goal,
                depends_on: subtask.depends_on.iter().filter_map(|key| ids.get(key.as_str()).cloned()).collect(),
            };
            let current = self.current.get(stated.logical_key.as_str()).copied();
            let id = match current.map(|current| (current, self.carried(&stated, &current.value))) {
                Some((current, carried @ (Carried::Kept | Carried::Confirmed))) => {
                    self.move_here(&stated, current, carried).await?
                }
                _ => self.start_afresh(&stated, current).await?,
            };
            ids.insert(&subtask.key, id);
            settled.insert(stated.logical_key);
        }
        Ok(settled)
    }

    fn carried(&self, stated: &Stated<'_>, current: &WorkRequest) -> Carried {
        if self.work.can_be_built_on(current) {
            let states_goal = states_goal(source_body(current), &stated.goal);
            return if states_goal { Carried::Kept } else { Carried::Afresh };
        }
        if current.state == WorkRequestState::Cancelled {
            return Carried::Afresh;
        }
        if current.title == stated.title && source_body(current) == stated.text {
            return Carried::Kept;
        }
        if current.analysis.is_some() && self.work.is_code_work_started(current) {
            return Carried::Confirmed;
        }
        Carried::Afresh
    }

    /// Moves the current revision of a subtask to the parent and answers its id.
    async fn move_here(
        &self,
        stated: &Stated<'_>,
        current: &Entry<WorkRequest>,
        carried: Carried,
    ) -> Result<String> {
        let Decomposition { ctx, context, parent, .. } = *self;
        let id = &current.value.id;
        let record = current
            .object()
            .clone()
            .with("parentId", &parent.id)
            .with("dependsOn", stated.depends_on.clone())
            .with("updatedAt", context.now());
        put::<WorkRequest>(ctx, &*context.store, record, current.value.revision).await?;
        if carried == Carried::Confirmed {
            confirm_parent_revision(ctx, context, id, &parent.initiator_id, &self.records.requests).await?;
        }
        Ok(id.clone())
    }

    /// Creates a new revision of a subtask, the first one when it has none, and answers its id. An ended or analysed
    /// record is never reused: the control loop analyses the new revision.
    async fn start_afresh(&self, stated: &Stated<'_>, replaced: Option<&Entry<WorkRequest>>) -> Result<String> {
        let Decomposition { ctx, context, parent, .. } = *self;
        let mut identity = obj! { "subtask" => &parent.id, "key" => stated.key };
        if let Some(replaced) = replaced {
            identity.set("predecessor", &replaced.value.id);
            // The replaced revision's work stops; a finished one keeps the runs about its ended work, such as a review.
            if !self.work.can_be_built_on(&replaced.value) {
                stop_open_runs(ctx, context, &replaced.value).await?;
            }
        }
        let id = child_id(identity);
        // Answers recorded on the replaced revision stay part of the subtask's request.
        let answers = replaced.and_then(|replaced| replaced.object().array("answers")).unwrap_or_default();
        let mut record = child_record(context, parent, &id)
            .with("predecessorId", Value::or_null(replaced.map(|replaced| &replaced.value.id)))
            .with("title", &stated.title)
            .with("body", body_with_answers(&stated.text, answers)?);
        if !answers.is_empty() {
            record = record.with("sourceBody", &stated.text).with("answers", answers);
        }
        let object_id = format!("{}:{}", parent.id, stated.key);
        let record = record
            .with("logicalKey", &stated.logical_key)
            .with("source", direct_source(object_id, format_number(parent.revision)))
            .with("origin", WorkRequestOrigin::Subtask.as_str())
            .with("dependsOn", stated.depends_on.clone());
        put::<WorkRequest>(ctx, &*context.store, record, 0.0).await?;
        let WorkRequest { project_id, initiator_id, .. } = parent;
        context.store.audit(ctx, project_id, initiator_id, "request.split", &id, context.now())?;
        Ok(id)
    }

    /// Settles the subtasks still in an earlier split of this logical parent that the new one, with the settled logical
    /// keys, no longer has.
    async fn settle_dropped(&self, settled: &HashSet<String>) -> Result<()> {
        let Decomposition { ctx, context, parent, .. } = *self;
        let requests = self.records.requests.iter().map(|request| &request.value);
        let revisions: HashSet<&str> = requests
            .filter(|request| request.logical_key == parent.logical_key)
            .map(|request| request.id.as_str())
            .collect();
        for (logical_key, dropped) in &self.current {
            let dropped = &dropped.value;
            let is_ours = dropped.parent_id.as_deref().is_some_and(|id| revisions.contains(id));
            if settled.contains(*logical_key) || !is_ours || self.work.is_finished(dropped) {
                continue;
            }
            if self.work.is_code_work_started(dropped) {
                let requests = &self.records.requests;
                confirm_parent_revision(ctx, context, &dropped.id, &parent.initiator_id, requests).await?;
            } else {
                stop_unstarted(ctx, context, &dropped.id).await?;
            }
        }
        Ok(())
    }
}

/// Stands between a subtask's goal and the text of its parent's request.
const PARENT_HEADER: &str = "\n\n상위 요청:\n";

/// The fixed request text of the subtask at the index of the count: its goal, then the parent request it came from.
fn subtask_text(index: usize, count: usize, goal: &str, parent: &WorkRequest) -> String {
    format!("Milo 하위 작업 {}/{count}: {goal}{PARENT_HEADER}{}\n{}", index + 1, parent.title, parent.body)
}

/// Whether a subtask's fixed request text states the goal, whatever its position in the split and its parent's text.
pub(crate) fn states_goal(text: &str, goal: &str) -> bool {
    stated(text).and_then(|stated| stated.strip_prefix(goal)).is_some_and(|rest| rest.starts_with(PARENT_HEADER))
}

/// What follows the position of a subtask's fixed request text; None for any other text.
fn stated(text: &str) -> Option<&str> {
    let position = text.strip_prefix("Milo 하위 작업 ")?;
    after_number(after_number(position)?.strip_prefix('/')?)?.strip_prefix(": ")
}

fn after_number(text: &str) -> Option<&str> {
    let rest = text.trim_start_matches(|c: char| c.is_ascii_digit());
    (rest.len() < text.len()).then_some(rest)
}

/// A request's original source text, without the answers Milo appended.
pub(crate) fn source_body(request: &WorkRequest) -> &str {
    request.source_body.as_deref().unwrap_or(&request.body)
}
