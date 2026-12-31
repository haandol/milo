use base::Result;
use cruntime::{RuntimeSnapshot, TicketReviewOutput};
use cstore::{
    Analysis, Baseline, BaselineStatus, BusinessScenario, Importance, Ontology, Project, RequestKind, Run,
    TicketReview, TicketReviewItems, TicketReviewRequiredItem, TicketTicketReviewStatus, WorkRequest,
    WorkRequestState,
};
use ctx::Ctx;
use domain::{Code, ModelOutputRejected, ensure};
use indexmap::IndexSet;
use js::strict_equal;
use jsjson::{JsString, Object, Value};
use platform::Context;
use records::{Entry, put, required, stored};
use requests::{Approvals, decompose};
use rules::improvement::scenarios_preserved;
use tickets::{needs_ticket_review, record_ticket_review, redacted_review, release_review_hold, ticket_review_of};
use work_domain::requests::request_statement;
use work_domain::runs::{FIXED_SCENARIOS_CHANGED, UNSTATED_QUESTION, other_repository_question};
use workscope::scope::{
    self, bug_discrepancy_problems, has_accepted_contract_evidence, preserved_change_problems, stated_element_ids,
    valid_evidence,
};
use workscope::ticket::{
    AFFECTED_PATH_UNVERIFIED, CONTRACT_UNEVIDENCED, EVIDENCE_UNVERIFIED, FIXED_INPUTS_CHANGED, IMPORTANCE_UNKNOWN,
    PayloadRecord, Shown, missing_question, report_readable, review_items, review_scenarios, scenarios_kept,
    split_causes, verdict,
};

use crate::results::Answer;
use crate::values::{items, object, read, text};

const REQUIRED_SCENARIOS_LOST: &str = "이전 반복의 필수 업무 시나리오·입력·기대 결과·검사를 보존해야 합니다.";

/// Records an analysis candidate on its fixed request revision and answers the request's id. The writes are the caller's
/// transaction's. The candidate's classification is a claim the control service checks against the fixed source, baseline,
/// business model and request text:
///
/// - A declared contract change is never a repair or "no change": `bug` and `no_change` with `contractChanges` become
///   `contract_change`, and so do those whose scope cites a rule, step, handoff or example that only the request states.
/// - `bug` additionally needs accepted contract evidence, and a discrepancy whose expected result is a scenario's outcome
///   and whose actual behavior is quoted from an affected file. `bug` and `no_change` need every affected path in the
///   fixed source.
/// - A scenario a discrepancy restores, or one on a rule or handoff that only the request states, is changed behavior:
///   marking it as preserved is an uncertainty.
/// - A request that also needs repositories outside the connected project becomes a question about how the work is divided,
///   for each of them.
/// - Changed fixed inputs, evidence that cannot be verified, unknown importance, problems of the scope and dropped required
///   scenarios become named uncertainties. Any uncertainty demotes the result to `clarification`, which always carries at
///   least one question.
///
/// The analysis of a ticket request is its ticket's review:
///
/// - For a content without a review record the control service decides the verdict and records it: an intent or goal the
///   ticket does not state becomes a question, and any question fails the review. A report that is missing or contradicts
///   itself is refused with [`ModelOutputRejected`] and nothing is recorded.
/// - Milo's own causes (see [`milo_cause`](workscope::ticket::milo_cause)) are no question. An analysis that leaves only
///   them open is refused with [`ModelOutputRejected`] naming them: nothing is recorded and it is tried again within the
///   request's limits. Beside a question the requester answers, they stay in the analysis but not in the verdict.
/// - A content that was reviewed already keeps its record, a pass fixing the scenarios this analysis must keep and a failure
///   its questions. A pass releases the hold that taking Milo's ticket review label off put on the ticket's earlier
///   revisions.
///
/// The request then becomes `ready` (`bug`), `no_change`, `needs_clarification` or `needs_decision`, and `ready` when its
/// decisions are already approved for this analysis; a valid split makes it the parent of its subtasks. A request that was
/// cancelled, or a run whose cancellation was requested, while the analysis ran is refused with `cancelled` and keeps its
/// state.
pub(crate) async fn accept_analysis(
    ctx: &Ctx,
    context: &Context,
    approvals: &dyn Approvals,
    answer: Answer<'_>,
) -> Result<String> {
    let Answer { run, candidate, snapshot, .. } = answer;
    let fixed = FixedInputs::read(ctx, context, &run.value).await?;
    let request = &fixed.request;
    let claimed = object(candidate.member("analysis"))?;
    let mut draft = Draft::of(claimed, run, &fixed)?;
    if !fixed.are_current(ctx, context, run, snapshot).await? {
        draft.leave_open(FIXED_INPUTS_CHANGED);
    }
    draft.judge(run, &fixed, snapshot);

    let review = ReviewStanding::of(ctx, context, &request.value, claimed.member("ticketReview")).await?;
    match &review {
        ReviewStanding::NoTicket => {}
        ReviewStanding::Unreviewed { missing, .. } => {
            missing.iter().for_each(|item| draft.leave_open(missing_question(*item)));
        }
        ReviewStanding::Reviewed(review) if review.status == TicketTicketReviewStatus::Passed => {
            if !keeps_reviewed_scenarios(ctx, context, review, draft.scenarios()).await? {
                draft.leave_open(FIXED_SCENARIOS_CHANGED);
            }
        }
        ReviewStanding::Reviewed(review) => {
            review.questions.iter().for_each(|question| draft.leave_open(question));
        }
    }
    draft.settle(&run.value);

    let asked = if matches!(review, ReviewStanding::NoTicket) { Vec::new() } else { draft.asked()? };
    if let ReviewStanding::Unreviewed { items, missing } = review {
        let (status, questions) = verdict(&missing, draft.value.kind, &asked);
        let record = PayloadRecord { items, missing, questions, scenarios: review_scenarios(draft.scenarios()) };
        record_ticket_review(ctx, context, &request.value, &run.value.id, &Shown { status, record }).await?;
        // A pass after a person took Milo's label off continues the same logical request from this revision: the earlier
        // revisions it replaced no longer wait for it. A failure keeps them waiting until an edit passes.
        if status == TicketTicketReviewStatus::Passed {
            release_review_hold(ctx, context, &request.value, &run.value.actor_id).await?;
        }
    }
    record_analysis(ctx, context, approvals, request, &draft).await?;
    Ok(request.value.id.clone())
}

/// Records the analysis on its request, with the state it puts the request in.
async fn record_analysis(
    ctx: &Ctx,
    context: &Context,
    approvals: &dyn Approvals,
    request: &Entry<WorkRequest>,
    draft: &Draft,
) -> Result<()> {
    let store = &*context.store;
    let analysed = request
        .object()
        .clone()
        .with("analysis", draft.recorded())
        .with("state", state_after(draft.value.kind).as_str())
        .with("updatedAt", context.now());
    let mut request = put::<WorkRequest>(ctx, store, analysed, request.value.revision).await?;
    if request.value.state == WorkRequestState::NeedsDecision
        && approvals.request_decisions_ready(ctx, &request).await?
    {
        let ready = request.object().clone().with("state", WorkRequestState::Ready.as_str());
        request = put::<WorkRequest>(ctx, store, ready, request.value.revision).await?;
    }
    // A valid split turns the request into the parent of its subtasks, which carry the work from here on.
    if Box::pin(decompose(ctx, context, &request, &draft.value)).await? {
        let split = request
            .object()
            .clone()
            .with("state", WorkRequestState::Split.as_str())
            .with("updatedAt", context.now());
        put::<WorkRequest>(ctx, store, split, request.value.revision).await?;
    }
    Ok(())
}

/// The state an analysed request takes; any kind of work that is neither a repair nor none needs a decision.
fn state_after(kind: RequestKind) -> WorkRequestState {
    match kind {
        RequestKind::Bug => WorkRequestState::Ready,
        RequestKind::NoChange => WorkRequestState::NoChange,
        RequestKind::Clarification => WorkRequestState::NeedsClarification,
        RequestKind::ContractChange | RequestKind::Feature => WorkRequestState::NeedsDecision,
    }
}

/// What an analysis was fixed on, as it is now.
struct FixedInputs {
    request: Entry<WorkRequest>,
    project: Entry<Project>,
    baseline: Entry<Baseline>,
    /// The run's business model, when the project uses one.
    ontology: Option<Entry<Ontology>>,
}

impl FixedInputs {
    async fn read(ctx: &Ctx, context: &Context, run: &Run) -> Result<FixedInputs> {
        fn named(id: &Option<String>) -> Option<&str> {
            id.as_deref().filter(|id| !id.is_empty())
        }
        let store = &*context.store;
        let (Some(request_id), Some(baseline_id)) = (named(&run.request_id), named(&run.baseline_id)) else {
            return Err(Code::NotReady.error());
        };
        let request = required::<WorkRequest>(ctx, store, request_id).await?;
        // A ticket closed while the analysis ran stays closed; the result is not recorded.
        let is_open = request.value.state != WorkRequestState::Cancelled && !run.cancel_requested;
        ensure(is_open, Code::Cancelled)?;
        let project = required::<Project>(ctx, store, &run.project_id).await?;
        let baseline = required::<Baseline>(ctx, store, baseline_id).await?;
        let ontology = match named(&run.ontology_id).filter(|_| project.value.ontology_enabled) {
            Some(id) => stored::<Ontology>(ctx, store, id).await?,
            None => None,
        };
        Ok(FixedInputs { request, project, baseline, ontology })
    }

    /// Whether what the analysis was fixed on is still current: the request and baseline of the run's project, the
    /// project's adopted baseline at the run's source version, a complete snapshot of that version, the run's basis, and
    /// the business model the project's setting gives the baseline.
    async fn are_current(
        &self,
        ctx: &Ctx,
        context: &Context,
        run: &Entry<Run>,
        snapshot: &RuntimeSnapshot,
    ) -> Result<bool> {
        let FixedInputs { request, project, baseline, ontology } = self;
        let (project_id, source_sha) = (&run.value.project_id, &run.value.source_sha);
        let is_adopted = request.value.project_id == *project_id
            && strict_equal(project.object().member("baselineId"), &Value::from(&baseline.value.id))
            && baseline.value.project_id == *project_id
            && baseline.value.status == BaselineStatus::Adopted
            && strict_equal(baseline.object().member("adoptedSha"), &Value::from(source_sha))
            && snapshot.sha == *source_sha
            && snapshot.complete;
        if !is_adopted || run.value.basis != context.basis(ctx, &project.value, Some(request.object())).await? {
            return Ok(false);
        }
        let of_run = run.object().member("ontologyId");
        let is_model_current = if project.value.ontology_enabled {
            strict_equal(baseline.object().member("ontologyId"), of_run)
        } else {
            of_run.is_null()
        };
        let is_of_project = |ontology: &Entry<Ontology>| ontology.value.project_id == *project_id;
        Ok(is_model_current && ontology.as_ref().is_none_or(is_of_project))
    }
}

/// An analysis on its way from a claim to what its request records.
struct Draft {
    /// The analysis as the request will keep it, its uncertainties aside.
    analysis: Object,
    /// The same analysis, which the rules read.
    value: Analysis,
    uncertainties: Vec<JsString>,
}

impl Draft {
    /// What the analysis reports for a ticket's review goes to the review's record, never into the analysis, and what it
    /// was fixed on is the control service's to say.
    fn of(claimed: &Object, run: &Entry<Run>, fixed: &FixedInputs) -> Result<Draft> {
        let mut analysis = claimed.clone();
        analysis.delete("ticketReview");
        let analysis = analysis
            .with("uncertainties", Value::Array(vec![]))
            .with("baselineId", &fixed.baseline.value.id)
            .with("sourceSha", &run.value.source_sha)
            .with("ontologyId", run.object().member("ontologyId"))
            .with("requestRevision", fixed.request.value.revision)
            .with("baselineRevision", fixed.baseline.value.revision)
            .with("ontologyRevision", Value::or_null(fixed.ontology.as_ref().map(|model| model.value.revision)))
            .with("requestSourceRevision", fixed.request.object().member("source").member("revision"));
        let value = read::<Analysis>(&Value::from(&analysis)).ok_or(Code::InvalidInput)?;
        let stated = items(claimed.member("uncertainties")).iter().filter_map(Value::as_js);
        let mut draft = Draft { analysis, value, uncertainties: stated.map(JsString::from).collect() };
        if draft.value.contract_changes && draft.is_repair_or_none() {
            draft.classify(RequestKind::ContractChange);
        }
        Ok(draft)
    }

    fn is_repair_or_none(&self) -> bool {
        matches!(self.value.kind, RequestKind::Bug | RequestKind::NoChange)
    }

    fn classify(&mut self, kind: RequestKind) {
        self.value.kind = kind;
        self.analysis.set("kind", kind.as_str());
    }

    fn leave_open(&mut self, uncertainty: impl Into<JsString>) {
        self.uncertainties.push(uncertainty.into());
    }

    fn scenarios(&self) -> &[BusinessScenario] {
        self.value.work_scope.as_ref().map(|scope| scope.scenarios.as_slice()).unwrap_or_default()
    }

    /// Checks the claims against the fixed source, baseline, business model and request text.
    fn judge(&mut self, run: &Entry<Run>, fixed: &FixedInputs, snapshot: &RuntimeSnapshot) {
        if !valid_evidence(&self.value.evidence, snapshot) {
            self.leave_open(EVIDENCE_UNVERIFIED);
        }
        if self.value.importance == Importance::Unknown {
            self.leave_open(IMPORTANCE_UNKNOWN);
        }
        let stated = run.object().object("requestSnapshot").unwrap_or(fixed.request.object());
        let statement = request_statement(&text(stated.member("title")), &text(stated.member("body")));
        let problems = scope::problems(
            self.value.work_scope.as_ref(),
            &scope::Context {
                snapshot,
                baseline_id: &fixed.baseline.value.id,
                ontology_enabled: fixed.project.value.ontology_enabled,
                ontology: fixed.ontology.as_ref().map(|ontology| &ontology.value),
                affected_paths: &self.value.affected_paths,
                importance: self.value.importance,
                checks: &run.value.profile.checks,
                statement: Some(&statement),
                approved_scope: None,
            },
        );
        problems.into_iter().for_each(|problem| self.leave_open(problem));
        // A rule that only the request states has no implemented contract yet; it needs a confirmed decision.
        if self.is_repair_or_none() && !stated_element_ids(self.value.work_scope.as_ref()).is_empty() {
            self.classify(RequestKind::ContractChange);
            self.value.contract_changes = true;
            self.analysis.set("contractChanges", true);
        }
        if self.value.kind == RequestKind::Bug {
            if !has_accepted_contract_evidence(&self.value.evidence, snapshot) {
                self.leave_open(CONTRACT_UNEVIDENCED);
            }
            let problems = bug_discrepancy_problems(&self.value, snapshot);
            problems.into_iter().for_each(|problem| self.leave_open(problem));
        }
        // The behavior a bug fix restores or a contract change creates is changed behavior, whatever the model marked.
        let problems = preserved_change_problems(&self.value);
        problems.into_iter().for_each(|problem| self.leave_open(problem));
        if !matches!(self.value.kind, RequestKind::Feature | RequestKind::ContractChange) {
            let is_unverified = |path: &&String| !snapshot.files.iter().any(|file| file.path == **path);
            let unverified = self.value.affected_paths.iter().filter(is_unverified);
            let open: Vec<JsString> =
                unverified.map(|path| format!("{AFFECTED_PATH_UNVERIFIED}{path}").into()).collect();
            self.uncertainties.extend(open);
        }
        let repositories = items(self.analysis.member("otherRepositories")).iter().filter_map(Value::as_js);
        self.uncertainties.extend(repositories.map(other_repository_question));
    }

    /// Closes the analysis: with anything open it is a clarification, and a clarification always asks something.
    fn settle(&mut self, run: &Run) {
        let distinct: IndexSet<JsString> = self.uncertainties.drain(..).collect();
        self.uncertainties = distinct.into_iter().collect();
        if !scenarios_preserved(run.required_scenarios.as_deref().unwrap_or_default(), self.scenarios()) {
            self.leave_open(REQUIRED_SCENARIOS_LOST);
        }
        if !self.uncertainties.is_empty() {
            self.classify(RequestKind::Clarification);
        } else if self.value.kind == RequestKind::Clarification {
            self.leave_open(UNSTATED_QUESTION);
        }
    }

    /// The open points the requester of a ticket can answer. What only Milo can resolve is never the requester's verdict:
    /// an analysis that leaves nothing else open is refused, naming those causes.
    fn asked(&self) -> Result<Vec<String>> {
        let open: Vec<String> = self.uncertainties.iter().map(|open| open.well_formed().into_owned()).collect();
        let (asked, unverified) = split_causes(&open);
        if asked.is_empty() && !unverified.is_empty() {
            return Err(ModelOutputRejected { unverified }.into());
        }
        Ok(asked)
    }

    fn recorded(&self) -> Object {
        self.analysis.clone().with("uncertainties", self.uncertainties.iter().collect::<Value>())
    }
}

/// Where a request's content stands in the review of its ticket.
enum ReviewStanding {
    /// The request is no ticket's that Milo reviews.
    NoTicket,
    /// The content has no record yet: this analysis reviews it, and these are the items its report gives and misses.
    Unreviewed {
        items: TicketReviewItems,
        missing: Vec<TicketReviewRequiredItem>,
    },
    Reviewed(TicketReview),
}

impl ReviewStanding {
    /// `reported` is the report of the analysis. One that is missing or contradicts itself where a review needs it is a
    /// malformed answer, refused with nothing recorded.
    async fn of(ctx: &Ctx, context: &Context, request: &WorkRequest, reported: &Value) -> Result<ReviewStanding> {
        if !needs_ticket_review(context, request) {
            return Ok(ReviewStanding::NoTicket);
        }
        if let Some(review) = ticket_review_of(ctx, context, request).await? {
            return Ok(ReviewStanding::Reviewed(review));
        }
        let report = read::<TicketReviewOutput>(reported);
        if !report_readable(report.as_ref()) {
            return Err(ModelOutputRejected::default().into());
        }
        let (items, missing) = review_items(report.as_ref());
        Ok(ReviewStanding::Unreviewed { items, missing })
    }
}

/// Whether the scenarios, as a review records them, still hold every success condition the passed review fixed.
async fn keeps_reviewed_scenarios(
    ctx: &Ctx,
    context: &Context,
    review: &TicketReview,
    scenarios: &[BusinessScenario],
) -> Result<bool> {
    let redactor = context.store.redactor(ctx, &review.project_id).await?;
    let record = PayloadRecord {
        items: review.items.clone(),
        scenarios: review_scenarios(scenarios),
        ..PayloadRecord::default()
    };
    let shown = redacted_review(|text| redactor.redact(text), &record);
    Ok(scenarios_kept(&review.scenarios, &shown.scenarios))
}
