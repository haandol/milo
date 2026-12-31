//! The factory loop's own definition, `.milo/factory/MILO.md`.

use std::sync::Arc;

use async_trait::async_trait;
use base::Result;
use cruntime::RuntimeSnapshotFile;
use cstore::{
    FactoryAdjustment, FactoryDefinitionRecord, FactoryDefinitionRecordStatus as Status, FactoryGoal,
    FactoryLoopDefinition, FactorySource, ProfileFactory, Project, Role,
};
use ctx::Ctx;
use domain::{Code, Failure, ensure};
use factory::{LOOP_PATH, Parsed, definition_parts};
use factory_loop_domain::{LoopSettings, loop_settings, same_settings};
use jsjson::{JsString, Object, Value, obj};
use platform::{Context, StateStore, ensure_no_project_secret, hash};
use profile::{
    DefinitionTarget, LoopObserver, Observation, SharedReads, factory_loop_record_id, kept_operations,
    operations_object, save_definition_record,
};
use profile_domain::{UNREADABLE_DEFINITION, definition_text, is_secret_shaped, parse_definition};
use records::{Entry, listed, put, required, stored};
use store::Kind;

use crate::definition_candidate::candidate_record;

/// Why a definition that holds something of the shape of a secret is recorded invalid.
const SECRET_SHAPED: &str = "정의에 비밀처럼 보이는 값이 있습니다.";

/// Why a definition that holds one of the project's secrets is recorded invalid.
const PROJECT_SECRET: &str = "정의에 프로젝트 비밀이 있습니다.";

/// The project's active factory loop definition; None while an administrator activated none.
pub async fn active_definition(
    ctx: &Ctx,
    store: &dyn StateStore,
    project: &Project,
) -> Result<Option<Entry<FactoryLoopDefinition>>> {
    match active_id(project) {
        Some(id) => required(ctx, store, id).await.map(Some),
        None => Ok(None),
    }
}

fn active_id(project: &Project) -> Option<&str> {
    project.factory_loop_definition_id.get().map(String::as_str)
}

/// The factory goal of a project's factory definition. It observes `.milo/factory/MILO.md` on the default branch under
/// the same rules as `MILO.md`, where Codex time limits apply at once and everything else becomes a candidate an
/// administrator activates, and activates the exact candidate an administrator chooses.
pub struct FactoryLoopDefinitions {
    context: Arc<Context>,
}

/// What an observation finds the commit's definition to be.
struct Finding {
    status: Status,
    digest: Option<String>,
    problems: Vec<String>,
    /// The stored definition with these settings, or the one this observation proposes.
    definition_id: Option<String>,
    /// The operational settings in effect, which follow the definition without adoption.
    operations: Value,
    ignored: Vec<JsString>,
    adjusted: Vec<FactoryAdjustment>,
    /// The candidate to store with the record that names it.
    candidate: Option<Object>,
}

#[async_trait]
impl LoopObserver for FactoryLoopDefinitions {
    /// A commit is read once per active definition. What it records, and the candidate it stores, are written only while
    /// the record is still the one the observation started from (see [`save_definition_record`]).
    async fn observe(
        &self,
        ctx: &Ctx,
        admin_id: &str,
        project_id: &str,
        shared: &SharedReads,
        previous: Option<Entry<FactoryDefinitionRecord>>,
    ) -> Result<()> {
        let context = &*self.context;
        let record_id = factory_loop_record_id(project_id);
        // The record is read before the branch head, as for the product's definition: a source another observation of the
        // pass read stands only for the record read before it.
        let (previous, source) = match shared.source() {
            Some(source) => (previous, source),
            None => {
                let previous = stored(ctx, &*context.store, &record_id).await?;
                (previous, context.current_source(ctx, admin_id, project_id).await?)
            }
        };
        let commit = &source.branch_sha;
        let project = context.project(ctx, admin_id, project_id, Role::Admin).await?;
        if let Some(previous) = &previous
            && previous.value.commit == *commit
            && *previous.object().member("activeProfileId") == Value::or_null(active_id(&project))
        {
            return Ok(());
        }
        let snapshot = shared.snapshot(ctx, context, &project, commit).await?;
        let file = snapshot.files.iter().find(|file| file.path == LOOP_PATH);
        let finding = self.judge(ctx, &project, commit, file, previous.as_ref()).await?;
        let observation = Observation {
            commit,
            digest: finding.digest.as_deref(),
            status: finding.status,
            problems: &finding.problems,
            profile_id: finding.definition_id.as_deref(),
            operations: finding.operations.clone(),
            ignored: &finding.ignored,
            adjusted: &finding.adjusted,
            active_profile_id: active_id(&project),
        };
        let target = DefinitionTarget {
            project: &project,
            previous: previous.as_ref(),
            id: &record_id,
            goal: FactoryGoal::Factory,
            path: LOOP_PATH,
        };
        let proposed = finding.definition_id.as_deref().zip(finding.candidate.as_ref());
        save_definition_record(ctx, context, target, &observation.object(), |ctx| async move {
            match proposed {
                Some((id, candidate)) => self.propose(&ctx, admin_id, project_id, id, candidate).await,
                None => Ok(()),
            }
        })
        .await?;
        Ok(())
    }
}

impl FactoryLoopDefinitions {
    pub fn new(context: Arc<Context>) -> FactoryLoopDefinitions {
        FactoryLoopDefinitions { context }
    }

    /// Judges the definition file over the definition active now.
    async fn judge(
        &self,
        ctx: &Ctx,
        project: &Project,
        commit: &str,
        file: Option<&RuntimeSnapshotFile>,
        previous: Option<&Entry<FactoryDefinitionRecord>>,
    ) -> Result<Finding> {
        let absent = Finding {
            status: Status::Absent,
            digest: None,
            problems: Vec::new(),
            definition_id: None,
            operations: Value::Null,
            ignored: Vec::new(),
            adjusted: Vec::new(),
            candidate: None,
        };
        let Some(file) = file else { return Ok(absent) };
        let invalid = |problems| Finding {
            status: Status::Invalid,
            digest: Some(file.digest.clone()),
            problems,
            operations: kept_operations(previous),
            ..absent
        };
        let Some(text) = definition_text(file) else {
            return Ok(invalid(vec![UNREADABLE_DEFINITION.to_owned()]));
        };
        let parsed = match parse_definition(&*text, FactoryGoal::Factory) {
            Ok(parsed) => parsed,
            Err(problems) => return Ok(invalid(problems)),
        };

        let store = &*self.context.store;
        let active = active_definition(ctx, store, project).await?;
        let source = FactorySource {
            path: LOOP_PATH.to_owned(),
            commit: commit.to_owned(),
            digest: file.digest.clone(),
            content_digest: None,
        };
        let candidate = candidate_record(active.as_ref(), &parsed, source);
        if let Some(problem) = self.secret_in(ctx, &project.id, &candidate).await? {
            let Parsed { ignored, adjusted, .. } = parsed;
            return Ok(Finding { ignored, adjusted, ..invalid(vec![problem.to_owned()]) });
        }
        let valid = |status, definition_id| {
            let (operations, _) = definition_parts(&parsed.definition, &ProfileFactory::default());
            Finding {
                status,
                definition_id: Some(definition_id),
                operations: operations_object(&operations).into(),
                ignored: parsed.ignored,
                adjusted: parsed.adjusted,
                ..invalid(Vec::new())
            }
        };
        let settings: LoopSettings = jsjson::from_value((&candidate).into())?;
        let holds_them =
            |definition: &FactoryLoopDefinition| same_settings(&loop_settings(Some(definition)), &settings);
        if let Some(active) = active.as_ref().map(|active| &active.value).filter(|active| holds_them(active)) {
            let is_own = active.source.digest == file.digest;
            return Ok(valid(if is_own { Status::Unchanged } else { Status::Applied }, active.id.clone()));
        }
        let definitions = listed::<FactoryLoopDefinition>(ctx, store, Some(&project.id)).await?;
        if let Some(earlier) = definitions.into_iter().find(|definition| holds_them(&definition.value)) {
            return Ok(valid(Status::Unchanged, earlier.value.id));
        }
        let identity = obj! {
            "factoryLoopDefinition" => &project.id,
            "digest" => &file.digest,
            "parent" => candidate.member("parentId"),
        };
        let definition_id = hash(identity)[..36].to_owned();
        Ok(Finding { candidate: Some(candidate), ..valid(Status::Proposed, definition_id) })
    }

    /// Why the candidate cannot be kept, when it holds something of the shape of a secret or one of the project's.
    async fn secret_in(&self, ctx: &Ctx, project_id: &str, candidate: &Object) -> Result<Option<&'static str>> {
        if is_secret_shaped(&candidate.to_json()) {
            return Ok(Some(SECRET_SHAPED));
        }
        match ensure_no_project_secret(ctx, &*self.context.store, project_id, &candidate.into()).await {
            Ok(()) => Ok(None),
            Err(error) if error.has::<Failure>() => Ok(Some(PROJECT_SECRET)),
            Err(error) => Err(error),
        }
    }

    /// Stores the candidate under the id, unless an earlier observation did.
    async fn propose(
        &self,
        ctx: &Ctx,
        admin_id: &str,
        project_id: &str,
        id: &str,
        candidate: &Object,
    ) -> Result<()> {
        let context = &*self.context;
        let store = &*context.store;
        if store.get(ctx, Kind::FactoryLoopDefinitions, id).await?.is_none() {
            let mut record = context.entity(project_id, id).object();
            record.extend(candidate.iter());
            put::<FactoryLoopDefinition>(ctx, store, record, 0.0).await?;
        }
        store.audit(ctx, project_id, admin_id, "factory_loop_definition.proposed", id, context.now())
    }

    /// Activates the exact definition for new work, as an administrator at the project revision `expected`, and answers
    /// the project: its schedule applies from now, and the next pattern review and improvement batch run under it. Work
    /// already started keeps what it fixed.
    pub async fn activate(
        &self,
        ctx: &Ctx,
        actor_id: &str,
        project_id: &str,
        definition_id: &str,
        expected: f64,
    ) -> Result<Entry<Project>> {
        let context = &*self.context;
        let store = &*context.store;
        let action = "factory_loop_definition.activated";
        let activated = context.write(ctx, actor_id, project_id, action, definition_id, |ctx| async move {
            let ctx = &ctx;
            let project = context.project(ctx, actor_id, project_id, Role::Admin).await?;
            ensure(project.revision == expected, Code::Conflict)?;
            let definition = required::<FactoryLoopDefinition>(ctx, store, definition_id).await?;
            ensure(definition.value.project_id == project_id, Code::NotFound)?;
            let project = required::<Project>(ctx, store, project_id).await?;
            let record = project
                .object()
                .clone()
                .with("factoryLoopDefinitionId", definition_id)
                .with("factoryLoopActivatedAt", context.now())
                .with("updatedAt", context.now());
            put::<Project>(ctx, store, record, expected).await
        });
        activated.await
    }
}
