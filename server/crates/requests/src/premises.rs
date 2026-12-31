//! The premises an analysis rests on, and what follows once one of them changed.

use base::Result;
use cstore::{Baseline, Decision, Project, RequestKind, Run, WorkRequest, WorkRequestState};
use ctx::Ctx;
use domain::Code;
use indexmap::IndexSet;
use jsjson::{JsString, Object, Value};
use platform::{Context, StateStore};
use records::{Entry, put, required, stored};

use crate::ports::TicketReviews;
use crate::revisions::successor_revision;

/// Why a change made under an earlier analysis is not merged automatically.
pub const EARLIER_ANALYSIS: &str = "요청을 다시 분석했거나 요청이 실행 준비 상태가 아니어서, 이전 분석으로 만든 이 변경을 자동으로 병합하지 않습니다.";

/// How much of a decision's title a question quotes, in UTF-16 code units.
const MAX_QUOTED_TITLE: usize = 200;

/// Why the analysis of a request no longer describes the work it would start.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ChangedPremise {
    /// The same logical request has a newer input revision.
    NewerRevision,
    /// The branch moved away from the analysed version.
    SourceMoved,
    /// The project adopted another baseline.
    BaselineRenewed,
    /// The ontology setting differs from the one analysed under.
    OntologySwitched,
    /// The project adopted another business model than the one analysed under.
    ModelReplaced,
    /// A decision's fixed basis no longer matches the current project understanding.
    DecisionBasis { title: String },
}

impl ChangedPremise {
    /// The question the request's owner reads among its analysis questions.
    pub fn question(&self) -> JsString {
        let question = match self {
            ChangedPremise::NewerRevision => {
                "같은 요청의 새 입력 개정이 있습니다. 이 개정의 분석으로는 실행하지 않으며 새 개정의 분석을 확인해야 합니다."
            }
            ChangedPremise::SourceMoved => {
                "분석한 뒤 대상 코드 버전이 바뀌었습니다. 현재 코드로 다시 분석해야 합니다."
            }
            ChangedPremise::BaselineRenewed => {
                "분석한 뒤 다른 기준선이 채택되었습니다. 현재 기준선으로 다시 분석해야 합니다."
            }
            ChangedPremise::OntologySwitched => {
                "분석한 뒤 온톨로지 사용 설정이 바뀌었습니다. 현재 설정으로 다시 분석해야 합니다."
            }
            ChangedPremise::ModelReplaced => {
                "분석한 뒤 다른 업무 모델이 채택되었습니다. 현재 업무 모델로 다시 분석해야 합니다."
            }
            ChangedPremise::DecisionBasis { title } => {
                return naming(
                    "분석·결정한 뒤 결정의 근거가 바뀌었습니다. 다시 분석하고 결정을 다시 만들어야 합니다: ",
                    title,
                );
            }
        };
        question.into()
    }
}

/// The question followed by the title of the decision it is about, cut to [`MAX_QUOTED_TITLE`].
pub(crate) fn naming(question: &str, title: &str) -> JsString {
    let mut text = JsString::from(question);
    text.push_str(js::prefix_utf16(title, MAX_QUOTED_TITLE));
    text
}

/// The changed premises of a request at the branch's current version; none for a request without an analysis. Changes of
/// adopted business meaning are [`require_meaning_reconfirmation`](crate::require_meaning_reconfirmation)'s.
pub async fn changed_premises(
    ctx: &Ctx,
    context: &Context,
    project: &Project,
    request: &Entry<WorkRequest>,
    branch_sha: &str,
) -> Result<Vec<ChangedPremise>> {
    premises_with(ctx, context, project, request, &request.value.decision_ids, branch_sha).await
}

/// The [`changed_premises`] when only the bases of these decisions are premises.
async fn premises_with(
    ctx: &Ctx,
    context: &Context,
    project: &Project,
    request: &Entry<WorkRequest>,
    decision_ids: &[String],
    branch_sha: &str,
) -> Result<Vec<ChangedPremise>> {
    let Some(analysis) = &request.value.analysis else { return Ok(Vec::new()) };
    let store = &*context.store;
    let mut changed = Vec::new();
    if successor_revision(ctx, store, &request.value).await?.is_some() {
        changed.push(ChangedPremise::NewerRevision);
    }
    if analysis.source_sha != branch_sha {
        changed.push(ChangedPremise::SourceMoved);
    }
    if project.baseline_id.as_ref() != Some(&analysis.baseline_id) {
        changed.push(ChangedPremise::BaselineRenewed);
    }
    if analysis.ontology_id.is_some() != project.ontology_enabled {
        changed.push(ChangedPremise::OntologySwitched);
    }
    let basis = context.basis(ctx, project, Some(request.object())).await?;
    for id in decision_ids {
        let decision = required::<Decision>(ctx, store, id).await?.value;
        if decision.basis != basis {
            changed.push(ChangedPremise::DecisionBasis { title: decision.title });
        }
    }
    Ok(changed)
}

/// The changed premises of a ticket request whose content passed its review: those of [`changed_premises`], and another
/// adopted business model than the one it was analysed under. A decision's basis is a premise only while decisions gate
/// the analysed work, as for a feature or a contract change. None for a request without an analysis and for any other
/// request.
pub async fn passed_ticket_premises(
    ctx: &Ctx,
    context: &Context,
    tickets: &dyn TicketReviews,
    request: &Entry<WorkRequest>,
    branch_sha: &str,
) -> Result<Option<Vec<ChangedPremise>>> {
    let Some(analysis) = &request.value.analysis else { return Ok(None) };
    if !tickets.passed_ticket_review(ctx, &request.value).await? {
        return Ok(None);
    }
    let store = &*context.store;
    let project = required::<Project>(ctx, store, &request.value.project_id).await?.value;
    let is_gated = analysis.kind != RequestKind::Bug || analysis.contract_changes;
    let decision_ids: &[String] = if is_gated { &request.value.decision_ids } else { &[] };
    let mut changed = premises_with(ctx, context, &project, request, decision_ids, branch_sha).await?;
    let baseline = match &project.baseline_id {
        Some(id) => stored::<Baseline>(ctx, store, id).await?,
        None => None,
    };
    let adopted = baseline.and_then(|baseline| baseline.value.ontology_id);
    if project.ontology_enabled && analysis.ontology_id.is_some() && analysis.ontology_id != adopted {
        changed.push(ChangedPremise::ModelReplaced);
    }
    Ok(Some(changed))
}

/// The work a ticket request whose content passed its review does next because of changed premises. Its content is not
/// reviewed again.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PassedTicketWork {
    /// Analysing it again with the review's items and scenarios fixed, writing nothing new on the ticket: its source
    /// moved, another baseline or business model was adopted, or the ontology setting was switched.
    Analysis,
    /// Drafting the decisions whose basis changed again, once its analysis rests on the current premises. They wait for
    /// their review like any other decision.
    Decision,
}

/// The work the changed premises of a passed ticket request (see [`passed_ticket_premises`]) lead to; None when none
/// changed, and for a newer input revision of the same request, which goes to confirmation.
pub fn passed_ticket_work(changed: &[ChangedPremise]) -> Option<PassedTicketWork> {
    if changed.is_empty() || changed.contains(&ChangedPremise::NewerRevision) {
        return None;
    }
    let is_basis = |premise: &ChangedPremise| matches!(premise, ChangedPremise::DecisionBasis { .. });
    Some(if changed.iter().all(is_basis) { PassedTicketWork::Decision } else { PassedTicketWork::Analysis })
}

/// Whether the change the run delivered rests on its request as the request stands now: the request is ready and still
/// holds the analysis the run's code work was admitted under. Work without a request has no analysis to compare and
/// always does.
///
/// A request analysed again, into a split, a question, a decision or even the same kind, or sent to confirmation no
/// longer vouches for a change made under its earlier analysis, so Milo merges automatically only a change that its
/// current analysis admitted; new code work under that analysis delivers one. With `waiting`, a request that waits for
/// analysis or decision confirmation while it still holds that very analysis (after a round left the approved scope, for
/// example) vouches for it too, as a draft for manual review needs; a split parent never does.
pub async fn delivered_under_current_analysis(
    ctx: &Ctx,
    store: &dyn StateStore,
    run: &Run,
    waiting: bool,
) -> Result<bool> {
    let Some(request_id) = &run.request_id else { return Ok(true) };
    let request = required::<WorkRequest>(ctx, store, request_id).await?.value;
    let stands = if waiting {
        !matches!(request.state, WorkRequestState::Split | WorkRequestState::Done | WorkRequestState::Cancelled)
    } else {
        request.state == WorkRequestState::Ready
    };
    let (Some(admitted), Some(current)) = (run.analysis_snapshot.get(), &request.analysis) else {
        return Ok(false);
    };
    Ok(stands
        && admitted.request_revision == current.request_revision
        && admitted.request_source_revision == current.request_source_revision
        && admitted.source_sha == current.source_sha
        && admitted.baseline_id == current.baseline_id
        && admitted.kind == current.kind)
}

/// Moves a ready request, or a needs_decision request whose decisions wait for review, to needs_clarification once its
/// analysis premises changed, instead of leaving it advertised while neither code work nor decision approval can be
/// admitted any more. Runs in the caller's transaction.
///
/// The changed premises join the analysis questions, so the requester or assignee sees what changed and can answer or
/// analyse again against the current source. The earlier analysis result stays in its run record.
///
/// It answers false, changing nothing, when the request is no longer the observed revision in one of those states or
/// every premise still holds, and for a ticket request whose content passed its review and which follows its changed
/// premises by itself (see [`passed_ticket_work`]): the control loop starts that work.
pub async fn require_premise_confirmation(
    ctx: &Ctx,
    context: &Context,
    tickets: &dyn TicketReviews,
    observed: &WorkRequest,
    actor_id: &str,
    branch_sha: &str,
) -> Result<bool> {
    let Some(request) = confirmable(ctx, &*context.store, observed).await? else { return Ok(false) };
    let changed = match passed_ticket_premises(ctx, context, tickets, &request, branch_sha).await? {
        Some(changed) if passed_ticket_work(&changed).is_some() => return Ok(false),
        Some(changed) => changed,
        None => {
            let project = required::<Project>(ctx, &*context.store, &request.value.project_id).await?.value;
            changed_premises(ctx, context, &project, &request, branch_sha).await?
        }
    };
    confirm(ctx, context, &request, actor_id, &changed).await
}

/// The [`require_premise_confirmation`] of changed premises this transaction already found for the observed revision.
pub async fn require_confirmation_of(
    ctx: &Ctx,
    context: &Context,
    observed: &WorkRequest,
    actor_id: &str,
    changed: &[ChangedPremise],
) -> Result<bool> {
    let Some(request) = confirmable(ctx, &*context.store, observed).await? else { return Ok(false) };
    confirm(ctx, context, &request, actor_id, changed).await
}

/// The request as stored while it is the observed revision, analysed, and ready or waiting for the review of its
/// decisions.
async fn confirmable(
    ctx: &Ctx,
    store: &dyn StateStore,
    observed: &WorkRequest,
) -> Result<Option<Entry<WorkRequest>>> {
    let request = required::<WorkRequest>(ctx, store, &observed.id).await?;
    let value = &request.value;
    let is_reviewing = value.state == WorkRequestState::NeedsDecision && !value.decision_ids.is_empty();
    let is_confirmable = value.revision == observed.revision
        && (value.state == WorkRequestState::Ready || is_reviewing)
        && value.analysis.is_some();
    Ok(is_confirmable.then_some(request))
}

async fn confirm(
    ctx: &Ctx,
    context: &Context,
    request: &Entry<WorkRequest>,
    actor_id: &str,
    changed: &[ChangedPremise],
) -> Result<bool> {
    if changed.is_empty() {
        return Ok(false);
    }
    let analysis = request.object().object("analysis").ok_or(Code::InternalError)?;
    let questions = changed.iter().map(ChangedPremise::question);
    confirm_changed_premises(ctx, context, request, analysis, actor_id, questions).await?;
    Ok(true)
}

/// Sends the request to its requester or assignee, who confirms the changed premise before any further decision drafting
/// or code round, and records it as the actor's `request.premise_changed`. The analysis is the one the request keeps.
/// Runs in the caller's transaction.
pub(crate) async fn confirm_changed_premises(
    ctx: &Ctx,
    context: &Context,
    request: &Entry<WorkRequest>,
    analysis: &Object,
    actor_id: &str,
    questions: impl IntoIterator<Item = JsString>,
) -> Result<()> {
    let WorkRequest { id, project_id, revision, .. } = &request.value;
    let record = asking(request, analysis, questions, context.now());
    put::<WorkRequest>(ctx, &*context.store, record, *revision).await?;
    context.store.audit(ctx, project_id, actor_id, "request.premise_changed", id, context.now())
}

/// The request's record in needs_clarification, holding the analysis with the questions after its own, each once in its
/// first place.
pub(crate) fn asking(
    request: &Entry<WorkRequest>,
    analysis: &Object,
    questions: impl IntoIterator<Item = JsString>,
    now: i64,
) -> Object {
    let earlier = analysis.array("uncertainties").unwrap_or_default();
    let earlier = earlier.iter().filter_map(Value::as_js).map(JsString::from);
    let questions: IndexSet<JsString> = earlier.chain(questions).collect();
    let analysis = analysis
        .clone()
        .with("kind", RequestKind::Clarification.as_str())
        .with("uncertainties", questions.into_iter().collect::<Value>());
    request
        .object()
        .clone()
        .with("state", WorkRequestState::NeedsClarification.as_str())
        .with("analysis", analysis)
        .with("updatedAt", now)
}
