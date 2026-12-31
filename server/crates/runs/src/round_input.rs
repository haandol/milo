//! What the runner receives of a round's work.

use base::Result;
use cstore::{Decision, Ontology, OntologyStatus, RunKind, RunPhase, TicketReview, WorkRequest};
use ctx::Ctx;
use domain::{Code, repair_evidence};
use jsjson::{Object, Value, obj, to_value};
use profile::{VerificationPlan, factory_verification_plan};
use records::{required, stored};
use requests::{latest_adoption, redrafts};
use rules::budget::run_budget;
use rules::source_providers::commit_files;
use runs_results::{run_stall_limit, used_allowance};
use tickets::{needs_ticket_review, passed_ticket_review};

use crate::Runs;
use crate::rounds::Round;
use crate::runner_run::runner_run;
use crate::support::{items, named, or_null};

/// The members of a decision its work receives.
const DECISION_MEMBERS: [&str; 8] = [
    "title",
    "body",
    "verification",
    "scope",
    "originalRequest",
    "requiredScenarios",
    "owningContracts",
    "adoptionPrerequisites",
];

/// The members of a business model its work receives.
const MODEL_MEMBERS: [&str; 4] = ["concepts", "relations", "turtle", "businessModel"];

impl Runs {
    /// The round's work input: the run (see [`runner_run`]) with what its phase works from, the remaining allowance, the
    /// project without its connection, the snapshot, the request with its analysis, a review's evidence and guidance, the
    /// decisions, the adopted model, the previous round's failure and repair evidence, and what only a kind of work receives.
    pub(crate) async fn round_input(&self, ctx: &Ctx, round: &Round<'_>, harness: &str) -> Result<Object> {
        let (context, store) = (&*self.context, &*self.context.store);
        let (run, record) = (&round.run.value, round.run.object());
        let used = used_allowance(ctx, context, run).await?;
        // A baseline verifies its commit's factory definition, or the draft it fixed when the commit has none.
        let verification = factory_verification_plan(ctx, store, run, round.snapshot).await?;

        let mut input = obj! { "run" => runner_run(record, harness) };
        if let Some(phase) = round.phase {
            set_phase(&mut input, record, phase);
        }
        let mut project = round.project.object().clone();
        project.delete("connection");
        input
            .set("remainingMs", run_budget(run).limits.active_ms - used.active_ms)
            .set("project", project)
            .set("snapshot", to_value(round.snapshot)?)
            .set("request", request_text(round));
        if let Some(request) = round.request.as_ref().filter(|_| run.kind == RunKind::Analysis)
            && needs_ticket_review(context, &request.value)
        {
            let fixed = self.fixed_ticket_review(ctx, &request.value).await?;
            input.set("ticketReview", obj! { "fixed" => Value::or_null(fixed) });
        }
        input.set("analysis", analysis(round));
        if run.kind == RunKind::Review && record.truthy("reviewSnapshot") {
            input.set("review", record.member("reviewSnapshot"));
        }
        if record.truthy("reviewGuidanceSnapshot") {
            input.set("reviewGuidance", record.member("reviewGuidanceSnapshot"));
        }
        input
            .set("decisions", self.decisions(ctx, round).await?)
            .set("ontology", Value::or_null(self.adopted_model(ctx, round).await?));
        if let Some(redraft) = &run.redraft {
            input.set("returnedDecision", self.returned_decision(ctx, round, &redraft.decision_id).await?);
        }
        if run.kind == RunKind::Ontology {
            let previous = latest_adoption(ctx, store, &round.project.value.id).await?;
            let previous = previous.map(|model| {
                let mut previous = members(model.object(), &["id", "sourceSha"]);
                previous.extend(members(model.object(), &MODEL_MEMBERS));
                previous
            });
            input.set("previousOntology", Value::or_null(previous));
        }
        let last = items(record.member("attempts")).last();
        input
            .set("previousFailure", last.map_or(Value::Null, |last| or_null(last.member("summary"))))
            .set("repairEvidence", Value::or_null(last.map(|last| repair_evidence(last, run_stall_limit(run)))));
        let previous_baseline = match run.kind {
            RunKind::Baseline => self.previous_baseline(ctx, run).await?,
            _ => None,
        };
        input.set("previousBaseline", Value::or_null(previous_baseline));
        if let Some(VerificationPlan::Verify(planned)) = verification {
            input.set("factoryVerification", planned.input_object());
        }
        // The analysis splits a change past the connected provider's commit limits into subtasks; null for a provider without a
        // limit.
        if run.kind == RunKind::Analysis {
            let limits = commit_files(round.project.value.connection.provider);
            let limits = limits.map(|files| obj! { "commitFiles" => files as f64 });
            input.set("providerLimits", Value::or_null(limits));
        }
        Ok(input)
    }

    /// The items and scenarios of the passed review a ticket request's content already has, as its record keeps them; None when
    /// the analysis reviews the content.
    async fn fixed_ticket_review(&self, ctx: &Ctx, request: &WorkRequest) -> Result<Option<Object>> {
        let Some(review) = passed_ticket_review(ctx, &self.context, request).await? else { return Ok(None) };
        let review = required::<TicketReview>(ctx, &*self.context.store, &review.id).await?;
        Ok(Some(members(review.object(), &["items", "scenarios"])))
    }

    /// The decisions of the run: for a change, the revisions it froze.
    async fn decisions(&self, ctx: &Ctx, round: &Round<'_>) -> Result<Value> {
        let run = &round.run.value;
        let ids: Vec<&String> = match run.kind {
            RunKind::Change => run.decision_revisions.iter().map(|frozen| &frozen.id).collect(),
            _ => run.decision_ids.iter().collect(),
        };
        let mut decisions = Vec::with_capacity(ids.len());
        for id in ids {
            let decision = required::<Decision>(ctx, &*self.context.store, id).await?;
            decisions.push(members(decision.object(), &DECISION_MEMBERS));
        }
        Ok(decisions.into())
    }

    /// The business model the run rests on, while it is adopted.
    async fn adopted_model(&self, ctx: &Ctx, round: &Round<'_>) -> Result<Option<Object>> {
        let Some(id) = named(&round.run.value.ontology_id) else { return Ok(None) };
        let model = stored::<Ontology>(ctx, &*self.context.store, id).await?;
        let adopted = model.filter(|model| model.value.status == OntologyStatus::Adopted);
        Ok(adopted.map(|model| members(model.object(), &MODEL_MEMBERS)))
    }

    /// The returned decision the run redrafts: its owner and the opinion it was returned with. A decision approved, revised or
    /// returned again since the redraft was admitted needs no redraft of it (`conflict`).
    async fn returned_decision(&self, ctx: &Ctx, round: &Round<'_>, decision_id: &str) -> Result<Object> {
        let decision = required::<Decision>(ctx, &*self.context.store, decision_id).await?.value;
        let is_current = redrafts(&round.run.value, &decision);
        match (decision.scope, decision.opinion) {
            (Some(scope), Some(opinion)) if is_current => Ok(obj! {
                "ownerPath" => scope.owner.path,
                "action" => opinion.action.as_str(),
                "opinion" => opinion.body,
            }),
            _ => domain::fail(Code::Conflict),
        }
    }
}

/// The members of a record, in the order they are named.
fn members(record: &Object, keys: &[&str]) -> Object {
    keys.iter().map(|key| (*key, record.member(key))).collect()
}

/// What a change run's phase works from: the current plan, and the evaluator's feedback, which goes only to the phase it led
/// to — a re-plan's to the next plan, a re-build's to the next build. It is a claim, never failure evidence.
///
/// Only an evaluation receives the run's fixed probes and UI tests: a plan and a build never do.
pub(crate) fn set_phase(input: &mut Object, run: &Object, phase: RunPhase) {
    let (name, followed) = match phase {
        RunPhase::Planning => ("plan", Some("replan")),
        RunPhase::Building => ("build", Some("rebuild")),
        RunPhase::Evaluating => ("evaluate", None),
    };
    if phase == RunPhase::Evaluating {
        for key in ["evaluationProbes", "evaluationUiTests"] {
            if !items(run.member(key)).is_empty() {
                input.set(key, run.member(key));
            }
        }
    }
    let evaluation = run.member("evaluation");
    let led_here = followed.is_some_and(|followed| {
        evaluation.member("followed").as_js().is_some_and(|recorded| *recorded == *followed)
    });
    let feedback = evaluation.member("verdict").member("feedback");
    input
        .set("phase", name)
        .set("plan", items(run.member("plans")).last().map_or(Value::Null, or_null))
        .set("evaluationFeedback", if led_here { feedback.clone() } else { Value::Null });
    if phase == RunPhase::Planning {
        input.set("planRejection", or_null(run.member("planRejection")));
    }
}

/// The text of the request the round works from: the revision its run fixed, or else the request's; null for work of none.
fn request_text(round: &Round<'_>) -> Value {
    let text = |request: &Object| members(request, &["title", "body"]);
    let fixed = round.run.object().object("requestSnapshot").map(text);
    Value::or_null(fixed.or_else(|| round.request.as_ref().map(|request| text(request.object()))))
}

/// The analysis the round works from: the one its run fixed, or else the request's.
fn analysis(round: &Round<'_>) -> Value {
    let fixed = round.run.object().member("analysisSnapshot");
    match &round.request {
        Some(request) if fixed.is_nullish() => or_null(request.object().member("analysis")),
        _ => or_null(fixed),
    }
}
