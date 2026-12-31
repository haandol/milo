//! An administrator comparing an improvement request again.

use base::Result;
use cstore::{Project, Pull, RemotePullState, Role, Run};
use ctx::Ctx;
use domain::{Code, ensure};
use factory_loop_domain::{improvement_of, leavable_out};
use js::sort_utf16;
use jsjson::{Value, obj};
use loop_evolutions::PATTERN_MINUTES_MAX;
use loop_records::owned;
use platform::{ensure_active, hash};
use records::input::{optional_positive_integer, strict_object};
use records::{Entry, required, unique};

use crate::Improvements;
use crate::batch_run::{BatchRequest, Revision, batch_run_id};

/// The most points a request may name to leave out.
const LEFT_OUT_MAX: usize = 40;

/// What a comparison states.
struct Recomparison {
    /// The points to leave out, each once in UTF-16 order.
    without: Vec<String>,
    /// The allowance of the request that works the remaining points.
    active_minutes: Option<f64>,
}

impl Recomparison {
    fn read(input: &Value) -> Result<Recomparison> {
        let input = strict_object(input, &["without", "activeMinutes"])?;
        let without = match input.member("without") {
            Value::Undefined => Some(Vec::new()),
            Value::Array(ids) if ids.len() <= LEFT_OUT_MAX => ids.iter().map(point_id).collect(),
            _ => None,
        };
        let mut without = unique(without.ok_or(Code::InvalidInput)?);
        sort_utf16(&mut without);
        let active_minutes = optional_positive_integer(input, "activeMinutes")?;
        ensure(active_minutes.is_none_or(|minutes| minutes <= PATTERN_MINUTES_MAX), Code::InvalidInput)?;
        Ok(Recomparison { without, active_minutes })
    }
}

fn point_id(id: &Value) -> Option<String> {
    Some(id.as_js().filter(|id| !id.is_empty())?.well_formed().into_owned())
}

impl Improvements {
    /// An administrator compares an improvement request again; answers the run that compares it. The input is
    /// `{without?, activeMinutes?}`. A decided request is compared no more (`not_ready`).
    ///
    /// Without points to leave out, a merged request is compared on the definition its merge left on the default branch, and
    /// only when that `MILO.md` differs from the one it compared (`not_ready` otherwise, which changes nothing).
    ///
    /// With points to leave out, a request whose pull request is still open is revised without them. A new improvement
    /// request of the remaining points starts from the base commit under the administrator's new allowance, and its result
    /// updates the same pull request. At least one point must remain and every point named must be the request's
    /// (`invalid_input` otherwise, which changes nothing).
    ///
    /// Either way the earlier bundle ends, and the new comparison follows the same conditions on the cases the request fixed.
    pub async fn recompare(
        &self,
        ctx: &Ctx,
        actor_id: &str,
        project_id: &str,
        run_id: &str,
        input: &Value,
    ) -> Result<Entry<Run>> {
        let recomparison = Recomparison::read(input)?;
        let context = &*self.context;
        let project = context.project(ctx, actor_id, project_id, Role::Admin).await?;
        ensure_active(&project)?;
        let run = owned::<Run>(ctx, &*context.store, project_id, run_id).await?;
        ensure(improvement_of(&run.value).is_some(), Code::NotFound)?;
        let bundle = self.waiting_bundle(ctx, &run.value).await?.ok_or(Code::NotReady)?;
        let pull = self.pull_of(ctx, &run.value).await?;
        let in_state = |state| move |pull: &Pull| pull.remote.state == state;
        if recomparison.without.is_empty() {
            let pull = pull.filter(in_state(RemotePullState::Merged)).ok_or(Code::NotReady)?;
            let compared = self.compare_definition(ctx, actor_id, run_id, &pull).await?;
            ensure(compared.is_some(), Code::NotReady)?;
            return required(ctx, &*context.store, run_id).await;
        }
        ensure(pull.is_some_and(|pull| in_state(RemotePullState::Open)(&pull)), Code::NotReady)?;
        let redo = self.redo_without(ctx, actor_id, &project, &run, &recomparison).await?;
        let reason = format!("개선점 {}을 뺀 묶음으로 다시 비교합니다.", recomparison.without.join(", "));
        self.end_bundle(ctx, project_id, &bundle.value.id, &reason).await?;
        Ok(redo)
    }

    /// Queues the improvement request that works the batch's points again without some of them.
    async fn redo_without(
        &self,
        ctx: &Ctx,
        actor_id: &str,
        project: &Project,
        run: &Entry<Run>,
        recomparison: &Recomparison,
    ) -> Result<Entry<Run>> {
        let Recomparison { without, active_minutes } = recomparison;
        let without = without.as_slice();
        let known = leavable_out(&run.value);
        let is_left = |point: &&Value| {
            let id = point.member("id").as_js();
            !id.is_some_and(|id| without.iter().any(|left_out| id == *left_out))
        };
        let improvement = improvement_of(&run.value).ok_or(Code::NotFound)?;
        let stored = run.object().object("improvement").ok_or(Code::NotFound)?;
        let points: Vec<&Value> = stored.array("points").unwrap_or_default().iter().filter(is_left).collect();
        // A revision works under a new finite allowance the administrator names; the request's use stays recorded.
        let active_minutes = active_minutes
            .filter(|_| without.iter().all(|id| known.contains(id)) && !points.is_empty())
            .ok_or(Code::InvalidInput)?;

        let review_id = improvement.review_id.as_str();
        // Leaving points out after seeing results never changes the cases: the redo keeps the batch's set.
        let mut fixed = obj! {
            "reviewId" => review_id,
            "points" => points.into_iter().collect::<Value>(),
            "caseIds" => stored.member("caseIds"),
            "casesLeftOut" => stored.member("casesLeftOut"),
        };
        if stored.truthy("originRunIds") {
            fixed.set("originRunIds", stored.member("originRunIds"));
        }
        let id = batch_run_id(obj! { "improvementBatch" => review_id, "without" => without });
        let request = BatchRequest {
            id: &id,
            improvement: fixed,
            case_ids: &improvement.case_ids,
            review_id,
            budget_id: hash(obj! { "improvement" => review_id, "without" => without }),
            revision: Some(Revision { of: &run.value.id, active_ms: active_minutes * 60_000.0 }),
        };
        self.queue_batch(ctx, actor_id, project, request).await
    }
}
