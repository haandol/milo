//! What a later change showed of an adopted evolution.

use base::Result;
use cstore::{BusinessScenario, BusinessVerificationVerdict, Evolution, EvolutionStatus, Run, WorkRequest};
use ctx::Ctx;
use jsjson::{Object, Value, obj};
use platform::{Context, hash};
use records::{Entry, put, required, stored};
use review_domain::business_verification_passed;
use rules::improvement::scenarios_preserved;
use store::{Kind, atomic};

use crate::evidence::revision_from;
use crate::values::{is_text, items};

const UNPRESERVED: &str = "원래 시나리오와 같은 기준의 비교가 필요합니다.";
const INEXACT: &str = "채택한 조합과 고정 입력이 다릅니다.";
const CONFIRMED: &str = "채택 개정을 사용한 실제 변경과 필수 시나리오를 확인했습니다.";
const UNCONFIRMED: &str = "실제 변경·필수 검사 또는 완료 근거가 미확인입니다.";

/// Records on the adopted evolution a change ran under what the change showed. It confirms the evolution when it kept
/// its scenarios under exactly the adopted combination with verified business evidence, violates it when its
/// verification was violated, and is unknown otherwise. Each scenario's status is recorded as the reviewed evidence had it
/// and as the change left it, with the change's digest and paths.
pub(crate) async fn reflect(ctx: &Ctx, context: &Context, run: &Entry<Run>, evolution_id: &str) -> Result<()> {
    let store = &*context.store;
    let Some(evolution) = stored::<Evolution>(ctx, store, evolution_id).await? else { return Ok(()) };
    if evolution.value.status != EvolutionStatus::Adopted
        || !is_of_request(ctx, context, &evolution.value, &run.value).await?
    {
        return Ok(());
    }
    let Some(reflection) = reflection_of(ctx, context, &evolution.value, run).await? else { return Ok(()) };
    let digest = &hash(&reflection);
    let is_recorded = |evolution: &Object| {
        let prior = reflections(evolution).find(|item| is_text(item.member("runId"), &run.value.id));
        prior.is_some_and(|prior| hash(prior) == *digest)
    };
    if is_recorded(evolution.object()) {
        return Ok(());
    }
    let (evolution, reflection) = (&evolution, &reflection);
    let transaction = atomic(store, ctx, |ctx| async move {
        let latest = required::<Run>(&ctx, store, &run.value.id).await?;
        if latest.value.revision != run.value.revision {
            return Ok(());
        }
        let current = required::<Evolution>(&ctx, store, &evolution.value.id).await?;
        if current.value.status != EvolutionStatus::Adopted || is_recorded(current.object()) {
            return Ok(());
        }
        let others = reflections(current.object()).filter(|item| !is_text(item.member("runId"), &run.value.id));
        let recorded: Value = others.cloned().chain([Value::from(reflection)]).collect();
        let next = current.object().clone().with("reflections", recorded).with("updatedAt", context.now());
        put::<Evolution>(&ctx, store, next, current.value.revision).await?;
        Ok(())
    });
    transaction.await
}

fn reflections(evolution: &Object) -> impl Iterator<Item = &Value> {
    items(evolution.member("reflections")).iter()
}

/// Whether the change is work the evolution was made for: any of the project's, or that of the evolution's own request.
async fn is_of_request(ctx: &Ctx, context: &Context, evolution: &Evolution, run: &Run) -> Result<bool> {
    let Some(request_id) = evolution.request_id.as_deref().filter(|id| !id.is_empty()) else { return Ok(true) };
    if run.request_id.as_deref().is_none_or(str::is_empty) {
        return Ok(false);
    }
    let request = required::<WorkRequest>(ctx, &*context.store, request_id).await?.value;
    Ok(request.logical_key == run.logical_key)
}

/// What the change showed; None when the evolution was never activated.
async fn reflection_of(
    ctx: &Ctx,
    context: &Context,
    evolution: &Evolution,
    run: &Entry<Run>,
) -> Result<Option<Object>> {
    let Some(activation) = &evolution.activation else { return Ok(None) };
    let value = &run.value;
    let required = &evolution.scenarios;
    let scope = value.analysis_snapshot.get().and_then(|analysis| analysis.work_scope.as_ref());
    let is_preserved =
        !required.is_empty() && scenarios_preserved(required, scope.map_or(&[], |scope| &scope.scenarios));
    let is_exact = value.baseline_id.as_ref() == Some(&activation.baseline_id)
        && value.ontology_id == activation.ontology_id
        && value.profile.id == activation.profile_id
        && value.source_sha == activation.source_sha;
    let has_passed = business_verification_passed(run.object());
    let proof = value.business_verification.as_ref();
    let verdict = match proof.map(|proof| proof.verdict) {
        Some(BusinessVerificationVerdict::Violated) => "violated",
        _ if is_preserved && is_exact && has_passed => "confirmed",
        _ => "unknown",
    };
    let reason = match (is_preserved, is_exact, has_passed) {
        (false, _, _) => UNPRESERVED,
        (_, false, _) => INEXACT,
        (_, _, true) => CONFIRMED,
        _ => UNCONFIRMED,
    };
    let revision = evolution.review_revision;
    let review =
        revision_from(ctx, context, Kind::Reviews, &evolution.review_id, &evolution.project_id, revision).await?;
    let compared = |scenario: &BusinessScenario| {
        let after = proof.and_then(|proof| proof.scenarios.iter().find(|item| item.id == scenario.id));
        obj! {
            "id" => &scenario.id,
            "before" => review.as_ref().and_then(|review| reviewed_status(review, &scenario.id)).unwrap_or("unknown".into()),
            "after" => after.map_or("unknown", |item| item.status.as_str()),
        }
    };
    let changes = run.object().member("changes");
    Ok(Some(obj! {
        "runId" => &value.id,
        "verdict" => verdict,
        "reason" => reason,
        "scenarios" => required.iter().map(compared).collect::<Vec<_>>(),
        "changeDigest" => hash(changes),
        "paths" => items(changes).iter().map(|change| change.member("path")).collect::<Value>(),
    }))
}

/// A scenario's status as the first session of the review's evidence that verified it left it.
fn reviewed_status(review: &Object, scenario_id: &str) -> Option<Value> {
    let sessions = items(review.member("evidence").member("sessions")).iter();
    let mut verified =
        sessions.flat_map(|session| items(session.member("businessVerification").member("scenarios")));
    let scenario = verified.find(|item| is_text(item.member("id"), scenario_id))?;
    Some(scenario.member("status")).filter(|status| status.truthy()).cloned()
}
