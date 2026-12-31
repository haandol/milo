//! The reviews the evolution runs, and the candidates it generates from what they found.

use std::collections::HashSet;

use base::Result;
use cstore::{PatternEvidenceFinding, Review, Role, Run, TaskKind};
use ctx::Ctx;
use domain::{Code, ensure};
use jsjson::{Object, Value, arr, obj};
use loop_records::{ReviewWork, owned};
use platform::{ensure_active, hash};
use records::input::{positive_integer, strict_object};
use records::{Entry, listed, put, required, stored};

use crate::patterns::{PatternGroup, finding_objects, pattern_review_id};
use crate::{Evolutions, check_required_causes};

/// The longest allowance an administrator gives one pattern review or one improvement batch, in minutes.
pub const PATTERN_MINUTES_MAX: f64 = 480.0;

/// What the reviews that found a pattern's findings show the pattern review.
struct Shown {
    /// Their reviewed sessions as stored, each once.
    sessions: Vec<Value>,
    /// The findings, one to an observation.
    observations: Vec<Object>,
}

impl Evolutions {
    /// Starts the pattern review of every cause that is ready now, under the finite allowance an administrator gives it,
    /// and answers its run. The input is `{activeMinutes}`, 1 to [`PATTERN_MINUTES_MAX`].
    ///
    /// One review groups the findings of all those causes, each with its cause, so that their improvement points become one
    /// batch. It may propose profile changes only, one to a cause, and nothing it returns is adopted without the batch's
    /// comparison and an administrator. Its evidence names the grouped causes that need a check (see
    /// [`check_required_causes`]). Without a ready cause it is `not_ready`; the same findings make the same review, which is
    /// not stored again.
    pub async fn start_pattern(
        &self,
        ctx: &Ctx,
        actor_id: &str,
        project_id: &str,
        input: &Value,
    ) -> Result<Entry<Run>> {
        let input = strict_object(input, &["activeMinutes"])?;
        let minutes = positive_integer(input, "activeMinutes")?;
        ensure(minutes <= PATTERN_MINUTES_MAX, Code::InvalidInput)?;
        let context = &*self.context;
        let store = &*context.store;
        let project = context.project(ctx, actor_id, project_id, Role::Admin).await?;
        ensure_active(&project)?;
        let mut groups = self.patterns(ctx, actor_id, project_id).await?;
        groups.retain(PatternGroup::is_ready);
        ensure(!groups.is_empty(), Code::NotReady)?;
        let findings: Vec<&PatternEvidenceFinding> = groups.iter().flat_map(|group| &group.findings).collect();
        let Shown { sessions, observations } = self.shown(ctx, &findings).await?;
        let mut pattern = obj! {
            "causes" => groups.iter().map(|group| group.cause.as_str()).collect::<Value>(),
            "findings" => finding_objects(findings),
        };
        let escalated = check_required_causes(ctx, store, project_id).await?;
        let causes = groups.iter().map(|group| group.cause).filter(|cause| escalated.contains(cause));
        let check_required: Vec<&str> = causes.map(|cause| cause.as_str()).collect();
        if !check_required.is_empty() {
            pattern.set("checkRequiredCauses", check_required);
        }

        let id = &pattern_review_id(project_id, &groups);
        let evidence = &obj! {
            "reviewId" => id,
            "kind" => "pattern",
            "pattern" => pattern,
            "iterationId" => id,
            "requestId" => Value::Null,
            "ontologyEnabled" => project.ontology_enabled,
            "sessions" => sessions,
            "observations" => observations,
            "scenarios" => arr![],
            "missing" => arr![],
        };
        let recorded = context.write_once(ctx, actor_id, project_id, "review.pattern", id, |ctx| async move {
            let ctx = &ctx;
            if let Some(review) = stored::<Review>(ctx, store, id).await? {
                return Ok((review, false));
            }
            let limits = obj! { "activeMs" => minutes * 60_000.0, "rounds" => 1 };
            let record = context
                .entity(project_id, id)
                .object()
                .with("kind", "pattern")
                .with("budget", obj! { "id" => id, "limits" => limits })
                .with("iterationId", id)
                .with("requestId", Value::Null)
                .with("generation", 1)
                .with("evidence", evidence)
                .with("evidenceDigest", self.ports.review.evidence_digest(evidence))
                .with("status", "pending")
                .with("reason", Value::Null)
                .with("runId", Value::Null)
                .with("requestedFromRevision", Value::Null)
                .with("assessment", Value::Null)
                .with("previousRevision", Value::Null);
            Ok((put::<Review>(ctx, store, record, 0.0).await?, true))
        });
        let review = recorded.await?.0.value;
        self.request_review(ctx, actor_id, project_id, &review.id, review.revision).await
    }

    /// What the findings' own reviews show of them. A finding is observed on the last session its review read.
    async fn shown(&self, ctx: &Ctx, findings: &[&PatternEvidenceFinding]) -> Result<Shown> {
        let mut run_ids = HashSet::new();
        let mut shown = Shown { sessions: Vec::new(), observations: Vec::new() };
        for finding in findings {
            let review = required::<Review>(ctx, &*self.context.store, &finding.review_id).await?;
            let records = review.object().member("evidence").member("sessions").as_array().unwrap_or_default();
            for (session, record) in review.value.evidence.sessions.iter().zip(records) {
                if run_ids.insert(session.run_id.clone()) {
                    shown.sessions.push(record.clone());
                }
            }
            let last = review.value.evidence.sessions.last().ok_or(Code::InternalError)?;
            let value = obj! {
                "cause" => finding.cause.as_str(),
                "requestId" => &finding.request_id,
                "summary" => &finding.summary,
            };
            let value = value.to_json();
            shown.observations.push(obj! {
                "id" => hash(arr!["pattern-finding", &finding.review_id, &finding.finding_id]),
                "runId" => &last.run_id,
                "kind" => "finding",
                "value" => &value,
                "digest" => hash(&value),
            });
        }
        Ok(shown)
    }

    /// Queues the review of the revision once it is admitted (see [`ReviewRules`](crate::ReviewRules)), and answers its
    /// run.
    pub async fn request_review(
        &self,
        ctx: &Ctx,
        actor_id: &str,
        project_id: &str,
        id: &str,
        revision: f64,
    ) -> Result<Entry<Run>> {
        let review = owned::<Review>(ctx, &*self.context.store, project_id, id).await?.value;
        self.ports.review.ensure_review_admission(ctx, actor_id, &review).await?;
        self.enqueue(ctx, actor_id, &review, TaskKind::Review, revision).await
    }

    /// Queues the job that makes a candidate of the kind from a reviewed revision, and answers its run. The input is
    /// `{revision, kind}`, the kind one of baseline, ontology, analysis and decision.
    ///
    /// The same reviewed revision answers the job it already has; reviewing again makes a new revision. A revision other
    /// than the review's current one, or a review without an assessment, is a `conflict`.
    pub async fn generate(
        &self,
        ctx: &Ctx,
        actor_id: &str,
        project_id: &str,
        id: &str,
        input: &Value,
    ) -> Result<Entry<Run>> {
        let input = strict_object(input, &["revision", "kind"])?;
        let revision = positive_integer(input, "revision")?;
        let kind = input.string("kind").and_then(|kind| kind.to_str()?.parse::<TaskKind>().ok());
        let kind =
            kind.filter(|kind| !matches!(kind, TaskKind::Change | TaskKind::Review)).ok_or(Code::InvalidInput)?;
        let store = &*self.context.store;
        let review = owned::<Review>(ctx, store, project_id, id).await?.value;
        self.ports.review.ensure_review_admission(ctx, actor_id, &review).await?;
        ensure(review.revision == revision && review.assessment.is_some(), Code::Conflict)?;
        let runs = listed::<Run>(ctx, store, Some(project_id)).await?;
        let is_same = |run: &Entry<Run>| {
            run.value.kind.as_str() == kind.as_str()
                && run.value.review_id.as_deref() == Some(id)
                && run.value.review_revision == Some(revision)
        };
        match runs.into_iter().find(is_same) {
            Some(run) => Ok(run),
            None => self.enqueue(ctx, actor_id, &review, kind, revision).await,
        }
    }

    async fn enqueue(
        &self,
        ctx: &Ctx,
        actor_id: &str,
        review: &Review,
        kind: TaskKind,
        revision: f64,
    ) -> Result<Entry<Run>> {
        let work = ReviewWork { review_id: review.id.clone(), review_revision: revision };
        let request_id = review.request_id.as_deref();
        self.ports.runs.enqueue(ctx, actor_id, &review.project_id, kind, request_id, work).await
    }
}
