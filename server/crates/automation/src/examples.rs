//! The pull requests whose tier a person judged, which train and validate rubrics.

use base::Result;
use cstore::{Example, ExampleCounterexampleKind, ExamplePurpose, Pull, RemotePullState, Role, User};
use ctx::Ctx;
use domain::{Code, ensure};
use jsjson::{JsStr, Object, Value, obj, to_value};
use records::input::{bounded_text, strict_object};
use records::{Entry, put, required};
use reviewtier::Tier;

use crate::automation::Automation;

const MAX_EXPLANATION: usize = 4000;

/// What a counterexample keeps of the judgment it contradicts.
const KEPT_OF_JUDGMENT: [&str; 9] =
    ["tier", "judged", "requiredApprovals", "headSha", "fingerprint", "at", "rubric", "review", "reasons"];

impl Automation {
    /// Records the tier a person judged for an accessible pull request of the connected repository: the pull request as the
    /// provider shows it now, the tier, whether it trains or validates a rubric, and the person's explanation without the
    /// project's secrets.
    pub async fn mark(&self, ctx: &Ctx, actor: &User, project_id: &str, input: &Value) -> Result<Entry<Example>> {
        let input = strict_object(input, &["remoteId", "tier", "purpose", "explanation"])?;
        let remote_id = &remote_id(input)?;
        let tier = choice(input, "tier", Tier::parse)?;
        let purpose = choice(input, "purpose", ExamplePurpose::parse)?;
        let explanation = &explanation(input)?;
        let context = &*self.context;
        let project = context.project(ctx, &actor.id, project_id, Role::Contributor).await?;
        let credential = self.credential(ctx, &project).await?;
        let remote = self.source()?.pull(ctx, (&project.connection).into(), &credential, remote_id).await?;
        let remote = &to_value(&remote)?;
        let marking = context.write(ctx, &actor.id, project_id, "example.marked", remote_id, |ctx| async move {
            context.project(&ctx, &actor.id, project_id, Role::Contributor).await?;
            let entity = context.new_entity(project_id)?;
            let explanation = context.store.redact(&ctx, project_id, explanation).await?;
            let example = entity
                .object()
                .with("remote", remote)
                .with("tier", tier.as_str())
                .with("purpose", purpose.as_str())
                .with("explanation", explanation)
                .with("markedBy", &actor.id);
            put::<Example>(&ctx, &*context.store, example, 0.0).await
        });
        marking.await
    }

    /// Keeps operating feedback that contradicts a Milo pull request's judged tier as a validation case linked to that
    /// judgment: a tier objection while the judgment stands, or a revert or defect after the merge. The case fixes the judged
    /// diff and the tier the person confirmed; it changes no rubric and no mode.
    pub async fn counterexample(
        &self,
        ctx: &Ctx,
        actor: &User,
        project_id: &str,
        pull_id: &str,
        input: &Value,
    ) -> Result<Entry<Example>> {
        let input = strict_object(input, &["kind", "tier", "explanation"])?;
        let kind = choice(input, "kind", ExampleCounterexampleKind::parse)?;
        let tier = choice(input, "tier", Tier::parse)?;
        let explanation = &explanation(input)?;
        let context = &*self.context;
        let store = &*context.store;
        let project = context.project(ctx, &actor.id, project_id, Role::Contributor).await?;
        let pull = required::<Pull>(ctx, store, pull_id).await?;
        ensure(pull.value.project_id == project_id, Code::NotFound)?;
        let judgment = pull.value.tier_judgment.get().ok_or(Code::NotReady)?;
        // A revert or a defect follows a merge; an objection answers the judgment that stands.
        let is_merged = pull.value.remote.state == RemotePullState::Merged;
        ensure(kind == ExampleCounterexampleKind::Objection || is_merged, Code::InvalidInput)?;
        let credential = self.credential(ctx, &project).await?;
        let target = (&project.connection).into();
        let remote = self.source()?.pull(ctx, target, &credential, &pull.value.remote.remote_id).await?;
        let is_judged_diff = remote.head_sha == judgment.head_sha && remote.base_sha == pull.value.remote.base_sha;
        ensure(is_judged_diff, Code::Conflict)?;
        let remote = &to_value(&remote)?;
        let fingerprint = &judgment.fingerprint;
        let stored = pull.object().member("tierJudgment");
        let kept: Object = KEPT_OF_JUDGMENT.iter().map(|name| (*name, stored.member(name))).collect();
        let kept = &kept;
        let action = "example.counterexample";
        let keeping = context.write(ctx, &actor.id, project_id, action, pull_id, |ctx| async move {
            context.project(&ctx, &actor.id, project_id, Role::Contributor).await?;
            let current = required::<Pull>(&ctx, store, pull_id).await?.value;
            let standing = current.tier_judgment.get().map(|judgment| &judgment.fingerprint);
            ensure(standing == Some(fingerprint), Code::Conflict)?;
            let entity = context.new_entity(project_id)?;
            let explanation = store.redact(&ctx, project_id, explanation).await?;
            let example = entity
                .object()
                .with("remote", remote)
                .with("tier", tier.as_str())
                .with("purpose", ExamplePurpose::Validation.as_str())
                .with("explanation", explanation)
                .with("markedBy", &actor.id)
                .with("counterexample", obj! { "kind" => kind.as_str(), "pullId" => pull_id, "judgment" => kept });
            put::<Example>(&ctx, store, example, 0.0).await
        });
        keeping.await
    }
}

/// The member as one of the values `parse` knows.
pub(crate) fn choice<T>(input: &Object, name: &str, parse: impl Fn(&str) -> Option<T>) -> Result<T> {
    let choice = input.string(name).and_then(JsStr::to_str).and_then(parse);
    Ok(choice.ok_or(Code::InvalidInput)?)
}

/// The number the provider gives a pull request.
fn remote_id(input: &Object) -> Result<String> {
    let id = input.string("remoteId").and_then(JsStr::to_str);
    let id = id.filter(|id| !id.is_empty() && id.bytes().all(|digit| digit.is_ascii_digit()));
    Ok(id.ok_or(Code::InvalidInput)?.to_owned())
}

fn explanation(input: &Object) -> Result<String> {
    let explanation = bounded_text(input.string("explanation"), 1, MAX_EXPLANATION)?;
    Ok(explanation.well_formed().into_owned())
}
