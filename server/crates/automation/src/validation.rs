//! The validation of a draft rubric revision: each human-confirmed case judged as a live pull request would be.

use std::panic::AssertUnwindSafe;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use async_trait::async_trait;
use base::Result;
use connectors::source::Credential;
use cruntime::RuntimeSnapshot;
use cstore::{
    ActiveRubric, ControlAction, ControlJob, ControlJobState, Example, ExamplePurpose, Ontology, Policy,
    PolicyStatus, Profile, Project, PullReview, PullTierBasis, RemotePull, ReviewRevision, Role,
    TierFactsBehaviors, TierRubric, TierValidationRow, TierValidationRowOutcome, User,
};
use ctx::Ctx;
use delivery::reviewed_pull;
use domain::{Code, ensure};
use futures::FutureExt;
use jsjson::{Object, Value, arr, from_value, obj, to_value};
use platform::{Context, hash};
use ports::{Allowance, Lifecycle, ModelCallRound, StepCallbacks, WorkDetached};
use records::{Entry, listed, put, required, stored, unique};
use review_domain::{VALIDATION_DEADLINE_MS, revalidation};
use reviewtier::{judge_tier, validation_outcome};

use crate::automation::{Automation, PolicyRef};
use crate::facts::Judged;
use crate::under_tier::Validated;
use crate::written::{or_null, revision_object, row_object};

// Why the judgment of a case stops.
const CASE_UNREAD: &str = "검증 사례의 고정한 차이를 읽지 못했습니다.";
const CASE_UNFINISHED: &str = "검증 사례의 리뷰 작업을 마치지 못했습니다.";
const CASE_MODELS_DIFFER: &str = "검증 사례마다 다른 리뷰 모델이 쓰였습니다.";

/// What a validation recorded on its control job, so a later pass continues where it stopped.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ValidationProgress {
    /// The cases judged so far.
    pub rows: Vec<TierValidationRow>,
    /// The review revision they used.
    pub used: Option<ReviewRevision>,
    /// The execution of the case review under way, and when it started.
    pub work_id: Option<String>,
    pub since: Option<f64>,
    /// The executions whose outcomes are recorded.
    pub consumed: Vec<String>,
}

impl ValidationProgress {
    /// The progress as a control job keeps it.
    pub fn object(&self) -> Object {
        obj! {
            "rows" => self.rows.iter().map(row_object).collect::<Value>(),
            "used" => Value::or_null(self.used.as_ref().map(revision_object)),
            "workId" => Value::or_null(self.work_id.as_ref()),
            "since" => Value::or_null(self.since),
            "consumed" => &self.consumed[..],
        }
    }
}

/// Keeps the progress of a validation on the control job it runs in.
#[async_trait]
pub trait ProgressRecorder: Send + Sync {
    async fn record(&self, ctx: &Ctx, progress: &ValidationProgress) -> Result<()>;
}

/// The step of a control job a validation runs in.
#[derive(Clone)]
pub struct ValidationStep {
    /// What an earlier step recorded.
    pub progress: Option<ValidationProgress>,
    /// Ends with the step; None never ends.
    pub detach: Option<Ctx>,
    pub recorder: Arc<dyn ProgressRecorder>,
}

/// The review rounds collected of cases whose outcome is not recorded yet.
type Rounds = Arc<Mutex<Vec<ModelCallRound>>>;

/// A validation under way: how far it got.
struct Validation<'a> {
    validated: Validated<'a>,
    example_ids: &'a [String],
    step: Option<&'a ValidationStep>,
    /// The execution an earlier step started for the next case and left running, with when it started.
    followed: Option<(String, Option<f64>)>,
    rows: Vec<TierValidationRow>,
    used: Option<ReviewRevision>,
    consumed: Vec<String>,
    rounds: Rounds,
}

/// What every case of a validation is judged with.
struct Bench<'a> {
    /// Under whose authority.
    actor: &'a User,
    project: Project,
    profile: Profile,
    credential: Credential,
    policy: Entry<Policy>,
    rubric: TierRubric,
    cases: Vec<Example>,
    /// The digest of what the validation rests on (see [`Automation::validation_context`]).
    context: String,
}

/// The review of one case: its assessment with the model that made it, or why there is none.
struct CaseReview {
    assessment: std::result::Result<(PullReview, String), &'static str>,
    /// The execution that made it, once one started.
    work_id: Option<String>,
}

impl Automation {
    /// Judges each human-confirmed validation case with the draft rubric through the same review task and tier synthesis as
    /// live pull requests, and records the outcome against the tier the person confirmed.
    ///
    /// A revision on which an under-tier was ever recorded, or whose content equals one that recorded it, is not validated;
    /// every validation includes each case that recorded an under-tier in the project, and one after a validation that left
    /// unknown outcomes includes all of that validation's cases. What a validation judged is kept however it ends: the first
    /// under-tier ends it and is recorded at once, and the unknown outcomes of a validation that fails afterwards still bind
    /// the revision's next validation. A later pass (`step`) continues where an earlier one recorded the validation.
    pub async fn validate(
        &self,
        ctx: &Ctx,
        actor: &User,
        policy: &PolicyRef,
        example_ids: &[String],
        step: Option<&ValidationStep>,
    ) -> Result<Entry<Policy>> {
        let mut validation = Validation::of(Validated { actor, policy }, example_ids, step);
        let mut outcome = Box::pin(self.validate_cases(ctx, &mut validation)).await;
        if let Err(error) = &outcome {
            // A pass that detached leaves its case's review to the pass that follows it, which reports that review again.
            if error.has::<WorkDetached>() {
                return outcome;
            }
            if let Err(kept) = self.keep_unknown(ctx, validation.validated, &validation.rows).await {
                outcome = Err(kept);
            }
        }
        // The validation's outcome is recorded however it ended, an under-tier or a failure included, so the review rounds
        // not traced yet go to its agent trace.
        self.trace_reviews(ctx, &validation).await;
        outcome
    }

    /// Traces a case review whose output a call collected without following it (its validation failed, or judged its case
    /// without it, before the review ended) in the trace of the validation that names it.
    ///
    /// A validation that still runs and follows that review traces it itself once its case is recorded, so the review is
    /// left to it. A review no validation job names, from a validation run outside the dispatcher, names no validation to
    /// trace it in and is left out. Observation only: it never fails.
    pub async fn trace_collected_review(&self, ctx: &Ctx, round: &ModelCallRound) {
        if self.validation_observer().is_none() {
            return;
        }
        let Ok(jobs) = listed::<ControlJob>(ctx, &*self.context.store, None).await else { return };
        for Entry { value: job, .. } in jobs {
            let (Some(revision), Some(progress)) = (job.expected_revision, job.progress.get()) else { continue };
            let is_judged = progress.consumed.contains(&round.work_id);
            let is_named = is_judged || progress.work_id.as_ref() == Some(&round.work_id);
            if job.action != ControlAction::PolicyValidate || !is_named {
                continue;
            }
            if is_judged || job.state != ControlJobState::Running {
                let policy = PolicyRef { id: job.target_id, project_id: job.project_id, revision };
                self.observe(ctx, &policy, &job.example_ids, round).await;
            }
            return;
        }
    }

    /// Hands the review rounds of a validation whose cases' outcomes are recorded to the validation's agent trace.
    async fn trace_reviews(&self, ctx: &Ctx, validation: &Validation<'_>) {
        let rounds = std::mem::take(&mut *validation.rounds.lock().unwrap_or_else(PoisonError::into_inner));
        for round in &rounds {
            self.observe(ctx, validation.validated.policy, validation.example_ids, round).await;
        }
    }

    /// Tells the observer of a round. Observation never changes the work it describes: neither its failure nor its panic
    /// reaches the caller.
    async fn observe(&self, ctx: &Ctx, policy: &PolicyRef, example_ids: &[String], round: &ModelCallRound) {
        if let Some(observer) = self.validation_observer() {
            let observing = observer.validation_round(ctx, policy, example_ids, round);
            let _ = AssertUnwindSafe(observing).catch_unwind().await;
        }
    }

    /// Judges the validation's cases after those it has rows for already, and records the result.
    async fn validate_cases(&self, ctx: &Ctx, validation: &mut Validation<'_>) -> Result<Entry<Policy>> {
        let bench = &self.bench(ctx, validation).await?;
        let judged = validation.rows.len();
        for case in bench.cases.iter().skip(judged) {
            let row = self.judge_case(ctx, validation, bench, case).await?;
            let is_under = row.outcome == TierValidationRowOutcome::Under;
            validation.rows.push(row);
            // An under-tier bars the revision for good, so the validation ends with it and records it at once, whatever else
            // changed meanwhile: no later case, concurrent validation or lost access can drop it.
            if is_under {
                let used = validation.used.as_ref();
                return self.keep_under_tier(ctx, validation.validated, &validation.rows, used).await;
            }
            if let Some(step) = validation.step {
                step.recorder.record(ctx, &validation.progress()).await?;
            }
            // The case's outcome is recorded: its review rounds go to the validation's agent trace.
            self.trace_reviews(ctx, validation).await;
        }
        self.record_validation(ctx, validation, bench).await
    }

    /// Checks that the revision may be validated with the cases, and reads what they are judged with.
    async fn bench<'a>(&self, ctx: &Ctx, validation: &Validation<'a>) -> Result<Bench<'a>> {
        let store = &*self.context.store;
        let Validated { actor, policy: asked } = validation.validated;
        let example_ids = validation.example_ids;
        let project = self.context.project(ctx, &actor.id, &asked.project_id, Role::Contributor).await?;
        let policy = required::<Policy>(ctx, store, &asked.id).await?;
        ensure(policy.value.project_id == asked.project_id, Code::NotFound)?;
        let is_asked_draft = policy.value.revision == asked.revision && policy.value.status == PolicyStatus::Draft;
        ensure(is_asked_draft, Code::Conflict)?;
        let rubric = policy.value.rubric.clone().ok_or(Code::NotReady)?;
        let is_distinct = unique(example_ids.iter().cloned()).len() == example_ids.len();
        ensure(!example_ids.is_empty() && is_distinct, Code::InvalidInput)?;
        let record = self.under_tier_record(ctx, &asked.project_id).await?;
        revalidation(policy.object(), example_ids, &record)?;
        let training = self.examples(ctx, &policy.value.training_ids).await?;
        let cases = self.examples(ctx, example_ids).await?;
        let is_case = |case: &Example| {
            case.project_id == asked.project_id
                && case.purpose == ExamplePurpose::Validation
                && case.tier.is_some()
                && !training.iter().any(|example| example.remote.url == case.remote.url)
        };
        ensure(cases.iter().all(is_case), Code::InvalidInput)?;
        Ok(Bench {
            actor,
            context: self.validation_context(ctx, &asked.project_id, &policy, Some(example_ids)).await?,
            profile: required::<Profile>(ctx, store, &project.profile_id).await?.value,
            credential: self.credential(ctx, &project).await?,
            project,
            policy,
            rubric,
            cases,
        })
    }

    async fn examples(&self, ctx: &Ctx, ids: &[String]) -> Result<Vec<Example>> {
        let mut examples = Vec::new();
        for id in ids {
            examples.push(required::<Example>(ctx, &*self.context.store, id).await?.value);
        }
        Ok(examples)
    }

    /// Judges one case with the draft rubric.
    ///
    /// A case is the diff its marking fixed, on the head and target it fixed: whatever its pull request shows now, or
    /// whether it can still be read, does not change what the person confirmed.
    async fn judge_case(
        &self,
        ctx: &Ctx,
        validation: &mut Validation<'_>,
        bench: &Bench<'_>,
        case: &Example,
    ) -> Result<TierValidationRow> {
        let CaseReview { assessment, work_id } = self.review_case(ctx, validation, bench, &case.remote).await?;
        let (review, model, mut stopped) = match assessment {
            Ok((review, model)) => (Some(review), Some(model), None),
            Err(reason) => (None, None, Some(reason)),
        };
        let revision = model.map(|model| ReviewRevision {
            profile_id: bench.profile.id.clone(),
            profile_revision: bench.profile.revision,
            model,
        });
        if let Some(revision) = &revision {
            let used = validation.used.get_or_insert_with(|| revision.clone());
            if used.model != revision.model {
                stopped = Some(CASE_MODELS_DIFFER);
            }
        }
        // A case carries no request scenarios, so its changed behavior is taken as executed: the validation then judges the
        // fast lanes and the other perspectives exactly as a live judgment would. Like a live judgment, a fixed state that
        // cannot be read leaves its perspectives unknown instead of no outcome.
        let behaviors = TierFactsBehaviors { assumed: Some(true), ..TierFactsBehaviors::default() };
        let judged = Judged {
            remote: &case.remote,
            rubric: Some(&bench.rubric),
            delivered: None,
            assessment: review.as_ref(),
            behaviors: &behaviors,
            repaired: &[],
        };
        let facts = self.facts(ctx, &bench.project, &judged).await?;
        let policy = &bench.policy.value;
        let rubric = ActiveRubric {
            id: policy.id.clone(),
            revision: policy.revision,
            rubric: bench.rubric.clone(),
            validated_review: revision.clone(),
        };
        let stopped = stopped.map(ToOwned::to_owned);
        let basis = PullTierBasis { rubric: Some(rubric), review: revision, assessment: review, stopped, facts };
        let judgment = judge_tier(&basis, None);
        validation.consumed.extend(work_id);
        let expected = case.tier.ok_or(Code::InvalidInput)?;
        Ok(TierValidationRow {
            example_id: case.id.clone(),
            expected,
            judged: judgment.judged,
            outcome: validation_outcome(&judgment, expected),
            reasons: judgment.reasons,
        })
    }

    /// Has the case's fixed state reviewed, or follows the review an earlier step left running. A review that detached with
    /// the step fails with [`WorkDetached`]; any other failure stops the case's judgment.
    async fn review_case(
        &self,
        ctx: &Ctx,
        validation: &mut Validation<'_>,
        bench: &Bench<'_>,
        remote: &RemotePull,
    ) -> Result<CaseReview> {
        let now = self.context.now() as f64;
        // A followed review keeps the deadline that began when its case's review started.
        let (attach, since) = validation.followed.take().unzip();
        let since = since.flatten().unwrap_or(now);
        let remaining_ms = js::max(1.0, since + VALIDATION_DEADLINE_MS as f64 - now);
        let connection = &bench.project.connection;
        let head = self.source()?.snapshot(ctx, connection, &bench.credential, &remote.head_sha).await;
        let head = match head {
            Ok(head) => head,
            Err(error) if error.has::<WorkDetached>() => return Err(error),
            Err(_) => return Ok(CaseReview { assessment: Err(CASE_UNREAD), work_id: attach }),
        };
        let callbacks = Arc::new(CaseCallbacks {
            context: self.context.clone(),
            recorder: validation.step.map(|step| step.recorder.clone()),
            progress: validation.progress(),
            remaining_ms,
            work_id: Mutex::new(attach.clone()),
            rounds: validation.rounds.clone(),
        });
        let lifecycle = Lifecycle {
            callbacks: Some(callbacks.clone()),
            detach: validation.step.and_then(|step| step.detach.clone()),
            glance: false,
            attach,
        };
        let assessed = Box::pin(self.assess(ctx, bench, remote, &head, &lifecycle, remaining_ms)).await;
        let assessment = match assessed {
            Ok(assessment) => Ok(assessment),
            Err(error) if error.has::<WorkDetached>() => return Err(error),
            Err(_) => Err(CASE_UNFINISHED),
        };
        Ok(CaseReview { assessment, work_id: callbacks.work_id() })
    }

    /// Runs the isolated review of a case's fixed state within the time left for it.
    async fn assess(
        &self,
        ctx: &Ctx,
        bench: &Bench<'_>,
        remote: &RemotePull,
        head: &RuntimeSnapshot,
        lifecycle: &Lifecycle,
        remaining_ms: f64,
    ) -> Result<(PullReview, String)> {
        let state = self.inputs.ontology_state(ctx, &bench.project, remote).await?;
        let input = obj! {
            "snapshot" => to_value(head)?,
            "pull" => to_value(&reviewed_pull(remote))?,
            "rubric" => bench.policy.object().member("rubric"),
            "ontology" => Value::or_null(state.input),
            "request" => Value::Null,
            "behaviors" => arr![],
            "remainingMs" => remaining_ms,
            "scope" => obj! {
                "projectId" => &bench.project.id,
                "actorId" => &bench.actor.id,
                "runId" => Value::Null,
            },
        };
        let ctx = &ctx.with_timeout(Duration::from_secs_f64(remaining_ms / 1000.0));
        let runner = self.context.runner.as_ref().ok_or(Code::NotReady)?;
        let result = runner.assess(ctx, input, lifecycle).await?;
        Ok((from_value(to_value(&result.review)?)?, result.model))
    }

    /// Records the validation's result, while the revision is the one it judged and rests on what it did then.
    async fn record_validation(
        &self,
        ctx: &Ctx,
        validation: &Validation<'_>,
        bench: &Bench<'_>,
    ) -> Result<Entry<Policy>> {
        let context = &*self.context;
        let store = &*context.store;
        let Validation { rows, used, example_ids, .. } = validation;
        let Validated { actor, policy } = validation.validated;
        let project_id = &policy.project_id;
        context.project(ctx, &actor.id, project_id, Role::Contributor).await?;
        let action = "policy.validated";
        let recording = context.write(ctx, &actor.id, project_id, action, &policy.id, |ctx| async move {
            context.project(&ctx, &actor.id, project_id, Role::Contributor).await?;
            let current = required::<Policy>(&ctx, store, &policy.id).await?;
            ensure(current.value.revision == policy.revision, Code::Conflict)?;
            let record = self.under_tier_record(&ctx, project_id).await?;
            revalidation(current.object(), example_ids, &record)?;
            let rests_on = self.validation_context(&ctx, project_id, &current, Some(example_ids)).await?;
            ensure(rests_on == bench.context, Code::Conflict)?;
            let has_unknown = rows.iter().any(|row| row.outcome == TierValidationRowOutcome::Unknown);
            let next = current
                .object()
                .clone()
                .with("validation", rows.iter().map(row_object).collect::<Value>())
                .with("underTier", false)
                .with("underCases", arr![])
                .with("unknownCases", Value::or_null(has_unknown.then_some(*example_ids)))
                .with("validatedReview", Value::or_null(used.as_ref().map(revision_object)))
                .with("validatedRulesDigest", hash(or_null(current.object().member("rubric"))))
                .with("validatedContext", rests_on)
                .with("updatedAt", context.now());
            put::<Policy>(&ctx, store, next, policy.revision).await
        });
        recording.await
    }

    /// The digest of what a validation of the policy rests on: the project's basis, profile, baseline and ontology
    /// revisions, the rubric as the policy stores it, and the training and validation examples (None: those of the policy's
    /// recorded validation) at their revisions, heads, targets and tiers. Policies store it, so the digest of unchanged
    /// records never changes.
    pub(crate) async fn validation_context(
        &self,
        ctx: &Ctx,
        project_id: &str,
        policy: &Entry<Policy>,
        example_ids: Option<&[String]>,
    ) -> Result<String> {
        let store = &*self.context.store;
        let project = required::<Project>(ctx, store, project_id).await?.value;
        let baseline = self.baseline(ctx, &project).await?;
        let ontology_id = baseline.as_ref().and_then(|baseline| baseline.ontology_id.as_deref());
        let ontology = match ontology_id.filter(|id| !id.is_empty()) {
            Some(id) => stored::<Ontology>(ctx, store, id).await?.map(|ontology| ontology.value),
            None => None,
        };
        let profile = required::<Profile>(ctx, store, &project.profile_id).await?.value;
        let validated = match example_ids {
            Some(ids) => ids.to_vec(),
            None => policy.value.validation.iter().map(|row| row.example_id.clone()).collect(),
        };
        let mut ids = unique(policy.value.training_ids.iter().cloned().chain(validated));
        js::sort_utf16(&mut ids);
        let examples = self.examples(ctx, &ids).await?;
        let examples = ids.iter().zip(&examples).map(|(id, example)| {
            obj! {
                "id" => id,
                "revision" => example.revision,
                "head" => &example.remote.head_sha,
                "base" => &example.remote.base_sha,
                "tier" => Value::or_null(example.tier.map(|tier| tier.as_str())),
            }
        });
        let baseline =
            baseline.map(|baseline| obj! { "revision" => baseline.revision, "status" => baseline.status.as_str() });
        let ontology =
            ontology.map(|ontology| obj! { "revision" => ontology.revision, "status" => ontology.status.as_str() });
        Ok(hash(obj! {
            "basis" => self.context.basis(ctx, &project, None).await?,
            "profile" => obj! { "id" => profile.id, "revision" => profile.revision },
            "baseline" => Value::or_null(baseline),
            "ontology" => Value::or_null(ontology),
            "rubric" => or_null(policy.object().member("rubric")),
            "examples" => examples.collect::<Value>(),
        }))
    }
}

impl<'a> Validation<'a> {
    /// The validation as an earlier step left it, or a new one.
    fn of(validated: Validated<'a>, example_ids: &'a [String], step: Option<&'a ValidationStep>) -> Validation<'a> {
        let earlier = step.and_then(|step| step.progress.clone()).unwrap_or_default();
        let ValidationProgress { rows, used, work_id, since, consumed } = earlier;
        let running = work_id.filter(|id| !id.is_empty() && !consumed.contains(id));
        let followed = running.map(|id| (id, since));
        Validation { validated, example_ids, step, followed, rows, used, consumed, rounds: Rounds::default() }
    }

    /// How far the validation got between two cases.
    fn progress(&self) -> ValidationProgress {
        ValidationProgress {
            rows: self.rows.clone(),
            used: self.used.clone(),
            work_id: None,
            since: None,
            consumed: self.consumed.clone(),
        }
    }
}

/// Follows the review of one case for its validation.
struct CaseCallbacks {
    context: Arc<Context>,
    recorder: Option<Arc<dyn ProgressRecorder>>,
    /// The validation before the case.
    progress: ValidationProgress,
    remaining_ms: f64,
    work_id: Mutex<Option<String>>,
    rounds: Rounds,
}

impl CaseCallbacks {
    /// The execution that reviews the case, once one started or was followed.
    fn work_id(&self) -> Option<String> {
        self.work_id.lock().unwrap_or_else(PoisonError::into_inner).clone()
    }
}

#[async_trait]
impl StepCallbacks for CaseCallbacks {
    /// Records the case's review execution before it is sent, so a later step follows it.
    async fn started(&self, ctx: &Ctx, work_id: &str) -> Result<Allowance> {
        let Some(recorder) = &self.recorder else {
            return Ok(Allowance { remaining_ms: self.remaining_ms, run: None });
        };
        let work_id = Some(work_id.to_owned()).filter(|id| !id.is_empty());
        self.work_id.lock().unwrap_or_else(PoisonError::into_inner).clone_from(&work_id);
        let since = Some(self.context.now() as f64);
        recorder.record(ctx, &ValidationProgress { work_id, since, ..self.progress.clone() }).await?;
        Ok(Allowance { remaining_ms: VALIDATION_DEADLINE_MS as f64, run: None })
    }

    fn model_calls(&self, round: ModelCallRound) {
        self.rounds.lock().unwrap_or_else(PoisonError::into_inner).push(round);
    }
}
