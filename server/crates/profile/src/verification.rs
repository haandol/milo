//! The verification of a factory definition by a project's baseline run.

use base::Result;
use cruntime::{
    Check, FactoryVerificationInput, FactoryVerificationInputSource, FactoryVerificationOutput,
    FactoryVerificationOutputCheck, FactoryVerificationOutputCheckStatus as CheckStatus, HookResult,
    RuntimeSnapshot,
};
use cstore::{
    BaselineChangeArtifact, BaselineFactoryVerificationSource as Source,
    BaselineFactoryVerificationStatus as Status, DevelopmentCheck, EChangeEncoding, FactoryCheckVerification,
    FactoryCheckVerificationReason, FactoryCheckVerificationStatus, FactoryCheckVerificationStep, FactoryGoal,
    HookResultHook, ProfileFactory, Run, RunKind,
};
use ctx::Ctx;
use domain::{FACTORY_PATH, check_identity, registered_check, stored_check};
use factory::definition_parts;
use futures::future::BoxFuture;
use jsjson::{Object, Value, obj};
use platform::{StateStore, hash_text};
use profile_domain::{UNREADABLE_DEFINITION, definition_text, parse_definition};
use yaml_edit::verified_definition;

use crate::drafts::factory_draft_at;

/// Why a draft project's candidate cannot be adopted as complete: its definition candidate is missing.
pub const DRAFT_UNVERIFIED: &str =
    "팩토리 정의 초안을 기준선 커밋에서 검증하지 못해 팩토리 정의 후보가 없습니다. 기준선을 다시 준비해야 합니다.";

/// Why a candidate of a commit with its own definition lacks the evidence it needs.
pub const REPOSITORY_UNVERIFIED: &str =
    "기준선 커밋의 MILO.md 검사를 확인한 결과가 없습니다. 기준선을 다시 준비해야 합니다.";

/// Why a draft revision a baseline run fixed cannot be verified.
const DRAFT_REVISION_GONE: &str = "이 실행이 고정한 초안 개정을 찾을 수 없습니다.";

/// What a baseline run does with its factory definition, fixed by the run alone so its dispatch and its acceptance agree.
/// The definition is the commit's own `MILO.md` or, when the commit has none, the draft revision the run fixed when it
/// was admitted.
#[derive(Clone, Debug, PartialEq)]
pub enum VerificationPlan {
    /// The definition's checks run.
    Verify(PlannedVerification),
    /// The definition has errors, or its draft revision is no longer kept: nothing runs for it.
    Invalid { source: Source, digest: String, problems: Vec<String> },
}

/// A definition whose checks run.
#[derive(Clone, Debug, PartialEq)]
pub struct PlannedVerification {
    pub text: String,
    pub source: Source,
    /// The checks the definition would register over the run's profile, and the language tools and the `after_create` hook
    /// that prepare them. A check's kind is not the runner's: it stays here for the checks that pass to keep.
    pub input: FactoryVerificationInput,
}

impl PlannedVerification {
    /// What the runner receives, its members in the order the runtime contract sends them.
    pub fn input_object(&self) -> Object {
        let input = &self.input;
        let checks = input.checks.iter().map(|check| {
            let mut object = check_object(&check.name, &check.command);
            if let Some(timeout) = check.timeout_ms {
                object.set("timeoutMs", timeout);
            }
            object
        });
        let mut object = obj! {
            "source" => input.source.as_str(),
            "digest" => &input.digest,
            "checks" => checks.collect::<Value>(),
        };
        if let Some(after_create) = &input.after_create {
            object.set("afterCreate", after_create);
        }
        if let Some(timeout) = input.hook_timeout_ms {
            object.set("hookTimeoutMs", timeout);
        }
        if let Some(tools) = &input.tools {
            object.set("tools", tools.iter().map(|(tool, version)| (tool.as_str(), version)).collect::<Object>());
        }
        object
    }
}

fn check_object(name: &str, command: &[String]) -> Object {
    obj! { "name" => name, "command" => command }
}

/// The verification plan of a baseline run over the snapshot of its commit; None for a run of another kind, and for a
/// commit without `MILO.md` when the run fixed no draft.
pub async fn factory_verification_plan(
    ctx: &Ctx,
    store: &dyn StateStore,
    run: &Run,
    snapshot: &RuntimeSnapshot,
) -> Result<Option<VerificationPlan>> {
    if run.kind != RunKind::Baseline {
        return Ok(None);
    }
    let file = snapshot.files.iter().find(|file| file.path == FACTORY_PATH);
    let invalid = |source, digest: &str, problem: &str| {
        let problems = vec![problem.to_owned()];
        Ok(Some(VerificationPlan::Invalid { source, digest: digest.to_owned(), problems }))
    };
    let (source, text) = if let Some(file) = file {
        match definition_text(file) {
            Some(text) => (Source::Repository, text.into_owned()),
            None => return invalid(Source::Repository, &file.digest, UNREADABLE_DEFINITION),
        }
    } else if let Some(fixed) = run.factory_draft.get() {
        let draft = factory_draft_at(ctx, store, &run.project_id, fixed.revision).await?;
        match draft.filter(|draft| draft.digest == fixed.digest) {
            Some(draft) => (Source::Draft, draft.text),
            None => return invalid(Source::Draft, &fixed.digest, DRAFT_REVISION_GONE),
        }
    } else {
        return Ok(None);
    };
    Ok(Some(plan_of(run, source, text)))
}

fn plan_of(run: &Run, source: Source, text: String) -> VerificationPlan {
    let digest = hash_text(&*text);
    let definition = match parse_definition(&*text, FactoryGoal::Product) {
        Ok(parsed) => parsed.definition,
        Err(problems) => return VerificationPlan::Invalid { source, digest, problems },
    };
    // What the definition would register over the run's profile: a key it leaves out keeps the profile's value.
    let checks = if definition.checks.is_absent() {
        run.profile.checks.iter().map(registered_check).collect()
    } else {
        definition.checks.get().cloned().unwrap_or_default()
    };
    let inherited = run.profile.factory.clone().unwrap_or_default();
    let (_, settings) = definition_parts(&definition, &inherited);
    let ProfileFactory { hooks, tools, .. } = settings;
    let hooks = hooks.unwrap_or_default();
    let input = FactoryVerificationInput {
        digest,
        checks,
        after_create: hooks.after_create.filter(|script| !script.is_empty()),
        hook_timeout_ms: hooks.timeout_ms.filter(|timeout| *timeout != 0.0).map(|timeout| timeout as i64),
        tools: tools.filter(|tools| !tools.is_empty()),
        ..FactoryVerificationInput::new(match source {
            Source::Draft => FactoryVerificationInputSource::Draft,
            Source::Repository => FactoryVerificationInputSource::Repository,
        })
    };
    VerificationPlan::Verify(PlannedVerification { text, source, input })
}

/// Whether two checks are the same registered check: the same name and the same command.
pub fn same_check(a: &Check, b: &Check) -> bool {
    check_identity(&a.name, &a.command) == check_identity(&b.name, &b.command)
}

/// Whether a runner's answer verified exactly the planned definition and checks, in order, each passed without a reason or
/// excluded with one.
fn answers(input: &FactoryVerificationInput, output: &FactoryVerificationOutput) -> bool {
    output.digest == input.digest
        && output.checks.len() == input.checks.len()
        && output.checks.iter().zip(&input.checks).all(|(answered, asked)| {
            check_identity(&answered.name, &answered.command) == check_identity(&asked.name, &asked.command)
                && (answered.status == CheckStatus::Passed) == answered.reason.is_none()
        })
}

/// What a run of the project keeps of one reported preparation step: its output redacted against the project's secrets and
/// truncated; None for a step it does not keep. The arguments are the store, the project and the step. It is the runs
/// feature's rule, called in the caller's transaction.
pub type KeepHook = for<'a> fn(
    &'a Ctx,
    &'a dyn StateStore,
    &'a str,
    &'a HookResult,
) -> BoxFuture<'a, Result<Option<cstore::HookResult>>>;

/// What a baseline candidate records of its definition's verification.
#[derive(Clone, Debug, Default)]
pub struct AcceptedVerification {
    /// The verification as the baseline's record keeps it; None for none.
    pub verification: Option<Object>,
    /// The change that adds `MILO.md`, as the baseline's record keeps it; None for none.
    pub change: Option<Object>,
    /// The checks the harness guidance must then state.
    pub registered: Vec<DevelopmentCheck>,
    /// What keeps the candidate from being complete.
    pub conflict: Option<&'static str>,
}

/// The verification a baseline candidate records from its run's answer (None for none), inside the acceptance's
/// transaction.
///
/// A draft's verification adds the `MILO.md` candidate of the checks that passed to the changes, and the harness guidance
/// must then state those checks as well; a commit's own definition is only evidence and its file stays as it is.
/// Preparation output is stored only as `keep` keeps it; check output never reached the control service. A draft that
/// could not be verified, or a commit's definition the run returned no result for, is a conflict, so the candidate is never
/// adopted as complete without its evidence; a commit's definition with errors is shown with them, as nothing could run.
pub async fn accepted_factory_verification(
    ctx: &Ctx,
    store: &dyn StateStore,
    run: &Run,
    snapshot: &RuntimeSnapshot,
    output: Option<&FactoryVerificationOutput>,
    keep: KeepHook,
) -> Result<AcceptedVerification> {
    let plan = match factory_verification_plan(ctx, store, run, snapshot).await? {
        None => return Ok(AcceptedVerification::default()),
        Some(VerificationPlan::Invalid { source, digest, problems }) => {
            let record = unverified_object(source, &digest, Status::Invalid, &problems);
            let conflict = (source == Source::Draft).then_some(DRAFT_UNVERIFIED);
            return Ok(AcceptedVerification { verification: Some(record), conflict, ..Default::default() });
        }
        Some(VerificationPlan::Verify(plan)) => plan,
    };
    let PlannedVerification { source, input, text } = &plan;
    let Some(output) = output.filter(|output| answers(input, output)) else {
        return Ok(AcceptedVerification {
            verification: Some(unverified_object(*source, &input.digest, Status::Missing, &[])),
            conflict: Some(match source {
                Source::Draft => DRAFT_UNVERIFIED,
                Source::Repository => REPOSITORY_UNVERIFIED,
            }),
            ..Default::default()
        });
    };
    let preparation = preparation(ctx, store, &run.project_id, output, keep).await?;
    let passed: Vec<DevelopmentCheck> = output
        .checks
        .iter()
        .zip(&input.checks)
        .filter(|(answered, _)| answered.status == CheckStatus::Passed)
        .map(|(_, asked)| stored_check(asked))
        .collect();
    let verified = obj! {
        "source" => source.as_str(),
        "digest" => &input.digest,
        "status" => Status::Verified.as_str(),
        "problems" => Vec::<Value>::new(),
        "preparation" => preparation,
        "checks" => output.checks.iter().map(verified_check_object).collect::<Value>(),
        "noChecks" => passed.is_empty(),
    };
    if *source == Source::Repository {
        let verification = Some(verified.with("candidate", false));
        return Ok(AcceptedVerification { verification, ..Default::default() });
    }
    let excluded: Vec<FactoryCheckVerification> =
        output.checks.iter().filter(|check| check.status == CheckStatus::Excluded).map(excluded_check).collect();
    let candidate = verified_definition(text, &passed, &excluded);
    let verification = Some(verified.with("candidate", candidate.is_some()));
    let Some(content) = candidate else {
        return Ok(AcceptedVerification { verification, conflict: Some(DRAFT_UNVERIFIED), ..Default::default() });
    };
    let change = obj! {
        "path" => FACTORY_PATH,
        "content" => content,
        "encoding" => EChangeEncoding::Utf8.as_str(),
        "artifact" => BaselineChangeArtifact::Preparation.as_str(),
    };
    Ok(AcceptedVerification { verification, change: Some(change), registered: passed, conflict: None })
}

/// The record of a verification for which nothing ran, or nothing that answers it.
fn unverified_object(source: Source, digest: &str, status: Status, problems: &[String]) -> Object {
    obj! {
        "source" => source.as_str(),
        "digest" => digest,
        "status" => status.as_str(),
        "problems" => problems,
        "preparation" => Vec::<Value>::new(),
        "checks" => Vec::<Value>::new(),
        "candidate" => false,
        "noChecks" => true,
    }
}

/// The steps that prepared the checks, as far as the run keeps them.
async fn preparation(
    ctx: &Ctx,
    store: &dyn StateStore,
    project_id: &str,
    output: &FactoryVerificationOutput,
    keep: KeepHook,
) -> Result<Vec<Object>> {
    let mut kept = Vec::new();
    for step in &output.preparation {
        let Some(step) = keep(ctx, store, project_id, step).await? else { continue };
        if matches!(step.hook, HookResultHook::InstallTools | HookResultHook::AfterCreate) {
            kept.push(obj! {
                "hook" => step.hook.as_str(),
                "status" => step.status.as_str(),
                "durationMs" => step.duration_ms,
                "output" => &step.output,
            });
        }
    }
    Ok(kept)
}

fn verified_check_object(check: &FactoryVerificationOutputCheck) -> Object {
    check_object(&check.name, &check.command)
        .with("status", check.status.as_str())
        .with("reason", Value::or_null(check.reason.map(|reason| reason.as_str())))
        .with("step", check.step.as_str())
        .with("exitCode", Value::or_null(check.exit_code))
        .with("durationMs", check.duration_ms)
}

/// An excluded check as the definition's comment names it: the name, the command and the reason.
fn excluded_check(check: &FactoryVerificationOutputCheck) -> FactoryCheckVerification {
    FactoryCheckVerification {
        name: check.name.clone(),
        command: check.command.clone(),
        reason: check.reason.and_then(|reason| FactoryCheckVerificationReason::parse(reason.as_str())),
        ..FactoryCheckVerification::new(
            FactoryCheckVerificationStatus::Excluded,
            FactoryCheckVerificationStep::Check,
        )
    }
}
