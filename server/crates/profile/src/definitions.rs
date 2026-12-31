//! The observation of each project's factory definition on its default branch.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use async_trait::async_trait;
use base::Result;
use cruntime::RuntimeSnapshotFile;
use cstore::{
    FactoryAdjustment, FactoryDefinitionRecord, FactoryDefinitionRecordStatus as Status, FactoryGoal,
    FactoryOperations, FactorySource, Profile, ProfileFactory, Project, ProjectStatus, Role,
};
use ctx::Ctx;
use domain::{Code, FACTORY_PATH, Failure};
use factory::{Parsed, definition_parts};
use futures::future::BoxFuture;
use jsjson::{JsString, Object, Value};
use platform::Context;
use profile_domain::{UNREADABLE_DEFINITION, content_digest, definition_text, factory_candidate, parse_definition};
use records::{Entry, listed, required, stored, unique};

use crate::candidates::{merge_preview, normalized_candidate, same_adopted_content};
use crate::content::EXTENSIONS_REFUSED_REASON;
use crate::definition_records::{
    DefinitionTarget, Observation, SharedReads, factory_definition_record_id, factory_loop_record_id,
    kept_operations, operations_object, save_definition_record,
};
use crate::workflow::stale_workflow_references;

/// How often each project's definition is observed at most.
const OBSERVE_EVERY_MS: i64 = 60_000;

/// Why a candidate whose reviewed workflow is bound to evidence the branch moved past is recorded invalid.
const STALE_WORKFLOW: &str = "활성 워크플로우가 참조하는 기준선이 현재 기준 브랜치와 맞지 않아 워크플로우 호환을 확인할 수 없습니다. 참조를 갱신한 프로파일 개정이 필요합니다.";

/// A definition whose hold for an improvement batch is judged.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HeldDefinition {
    /// The definition file's digest.
    pub digest: String,
    /// The profile that would hold the definition; None when there is none yet.
    pub profile_id: Option<String>,
    /// The digest of the definition the default branch holds now; None when unknown.
    pub branch_digest: Option<String>,
    /// The digest of the text itself, the same whichever provider reads it; None when unknown.
    pub content_digest: Option<String>,
}

/// Records the observation that names a stored candidate, whose id it is given, in the transaction that stores it. It may
/// run again.
pub type RecordProposal<'a> =
    dyn Fn(Ctx, String) -> BoxFuture<'a, Result<Entry<FactoryDefinitionRecord>>> + Send + Sync + 'a;

/// The rules of the projects feature the observation needs.
#[async_trait]
pub trait DefinitionProjects: Send + Sync {
    /// Stores a profile candidate for the project at its revision `expected`, after the same validation as an
    /// administrator's revision, together with the record that names it: what fails in `record` stores nothing. Answers
    /// that record.
    async fn propose(
        &self,
        ctx: &Ctx,
        actor_id: &str,
        project_id: &str,
        candidate: &Object,
        expected: f64,
        record: &RecordProposal<'_>,
    ) -> Result<Entry<FactoryDefinitionRecord>>;

    /// Why a profile holding the definition may not be selected outside an improvement batch's bundle; None when it may. A
    /// failed provider read fails it.
    async fn definition_hold(
        &self,
        ctx: &Ctx,
        project_id: &str,
        definition: &HeldDefinition,
    ) -> Result<Option<String>>;

    /// The pull requests Milo records open of undecided improvement batches that change the factory definition.
    async fn batch_pulls_to_read(&self, ctx: &Ctx, project_id: &str) -> Result<Vec<String>>;
}

/// The delivery feature's read of a pull request from the provider.
#[async_trait]
pub trait PullRefresher: Send + Sync {
    /// Reads the pull request and records what it shows now, a merge included, as the control pass's read does.
    async fn refresh(&self, ctx: &Ctx, actor_id: &str, project_id: &str, pull_id: &str) -> Result<()>;
}

/// The factory loop feature's observation of the factory goal's definition, beside this one.
#[async_trait]
pub trait LoopObserver: Send + Sync {
    /// Observes the definition with what the pass already read. `previous` is its record as read before the pass read the
    /// source, None when there was none: the source read in `shared` stands only for a record read before it.
    async fn observe(
        &self,
        ctx: &Ctx,
        admin_id: &str,
        project_id: &str,
        shared: &SharedReads,
        previous: Option<Entry<FactoryDefinitionRecord>>,
    ) -> Result<()>;
}

/// Observes each project's factory definition on its default branch and turns a new, valid one into a profile candidate
/// under the administrator's authority. It never activates anything: activation stays an administrator's action on the
/// exact candidate.
pub struct FactoryDefinitions {
    context: Arc<Context>,
    projects: Arc<dyn DefinitionProjects>,
    delivery: Arc<dyn PullRefresher>,
    factory_loop: Arc<dyn LoopObserver>,
    /// When each project was last observed.
    observed: Mutex<HashMap<String, i64>>,
}

/// What an observation starts from.
#[derive(Clone, Copy)]
struct Observed<'a> {
    project: &'a Project,
    /// The project's record as it was before the branch head was read.
    previous: Option<&'a Entry<FactoryDefinitionRecord>>,
    /// The default branch's commit.
    commit: &'a str,
}

/// What an observation finds the commit's definition to be.
struct Finding {
    status: Status,
    digest: Option<String>,
    /// The digest of the text itself, once the file reads as text.
    content_digest: Option<String>,
    problems: Vec<String>,
    profile_id: Option<String>,
    operations: Operations,
    ignored: Vec<JsString>,
    adjusted: Vec<FactoryAdjustment>,
}

/// The operational settings an observation leaves in effect. They follow the definition without adoption.
enum Operations {
    /// The commit has no definition.
    None,
    /// An invalid definition keeps the last valid ones.
    Kept,
    Defined(FactoryOperations),
}

/// A definition that reads and parses.
struct Definition<'a> {
    digest: &'a str,
    content_digest: String,
    parsed: Parsed,
}

/// What follows from a valid definition.
enum Judgement {
    Recorded(Finding),
    /// It is new: this profile candidate is to be stored and named by the record.
    Candidate(Object),
}

impl FactoryDefinitions {
    /// `delivery` reads the pull requests of improvement batches before a definition is judged held.
    pub fn new(
        context: Arc<Context>,
        projects: Arc<dyn DefinitionProjects>,
        delivery: Arc<dyn PullRefresher>,
        factory_loop: Arc<dyn LoopObserver>,
    ) -> FactoryDefinitions {
        FactoryDefinitions { context, projects, delivery, factory_loop, observed: Mutex::default() }
    }

    fn observed(&self) -> MutexGuard<'_, HashMap<String, i64>> {
        self.observed.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Observes every active project with a human administrator at most once a minute. A failed observation leaves the
    /// project's record and is made again by a later pass, and that of one goal leaves the other's.
    ///
    /// No project's observation starts at or after `until` (None for no bound): the projects observed longest ago come
    /// first, so the ones a bounded pass leaves are the first the next pass observes.
    pub async fn observe_all(&self, ctx: &Ctx, until: Option<i64>) -> Result<()> {
        let context = &*self.context;
        let now = context.now();
        let mut projects = listed::<Project>(ctx, &*context.store, None).await?;
        {
            let observed = self.observed();
            projects.sort_by_key(|project| observed.get(&project.value.id).copied());
        }
        for project in projects.iter().map(|project| &project.value) {
            if until.is_some_and(|until| context.now() >= until) {
                break;
            }
            if project.status == ProjectStatus::Active && self.is_due(&project.id, now) {
                self.observe_goals(ctx, &project.id).await?;
            }
        }
        Ok(())
    }

    /// Whether the project was not observed within the last minute; it then counts as observed now.
    fn is_due(&self, project_id: &str, now: i64) -> bool {
        let mut observed = self.observed();
        if observed.get(project_id).is_some_and(|at| *at > now - OBSERVE_EVERY_MS) {
            return false;
        }
        observed.insert(project_id.to_owned(), now);
        true
    }

    /// Observes each goal's definition on its own, with one source read and one snapshot of the commit they share.
    async fn observe_goals(&self, ctx: &Ctx, project_id: &str) -> Result<()> {
        let context = &*self.context;
        let Some(admin) = context.administrator(ctx, project_id).await? else { return Ok(()) };
        let shared = SharedReads::default();
        // Each observation reads its record before the branch head, so the factory loop's is read before the product's
        // observation reads the head.
        let loop_record = factory_loop_record_id(project_id);
        let previous = stored::<FactoryDefinitionRecord>(ctx, &*context.store, &loop_record).await?;
        // A failure leaves the last record; the next pass reads again.
        let _ = self.observe(ctx, &admin.id, project_id, &shared).await;
        let _ = self.factory_loop.observe(ctx, &admin.id, project_id, &shared, previous).await;
        Ok(())
    }

    /// Observes the product definition on the default branch now and answers its record as stored.
    ///
    /// A commit is read once per active profile: a candidate is built, or an equal one reused, only over the profile
    /// active now, so applying it never brings back what an earlier active profile held. The same commit under the same
    /// active profile is read again only when whether its definition is held changed since it was recorded, as when Milo
    /// saw the merge of a batch waiting on it only after recording a candidate; never while the active profile itself
    /// holds that definition, from which a hold withholds nothing.
    ///
    /// A definition an improvement batch changed gets no candidate: it is recorded held and its digest kept among the
    /// record's held digests. Before judging that, the pull requests Milo records open of undecided batches that change
    /// the definition are read, so a merge a person made since is recorded first; if one cannot be read, or the provider
    /// for whether a candidate's commit holds such a merge, the observation fails and records nothing.
    ///
    /// What it records, and the candidate it builds, are written only while the record is still the one the observation
    /// started from: an observation that lands after another one recorded meanwhile, by this process or another, writes
    /// nothing and fails with `conflict` (see [`save_definition_record`]).
    pub async fn observe(
        &self,
        ctx: &Ctx,
        admin_id: &str,
        project_id: &str,
        shared: &SharedReads,
    ) -> Result<Entry<FactoryDefinitionRecord>> {
        let context = &*self.context;
        // The record is read before the branch head: a newer head another observation records after this read then changes
        // the record's revision, so this observation's write is refused instead of replacing it.
        let record_id = factory_definition_record_id(project_id);
        let previous = stored::<FactoryDefinitionRecord>(ctx, &*context.store, &record_id).await?;
        let source = context.current_source(ctx, admin_id, project_id).await?;
        let commit = source.branch_sha.clone();
        shared.set_source(source);
        let project = context.project(ctx, admin_id, project_id, Role::Admin).await?;
        if let Some(previous) = &previous
            && previous.value.commit == commit
            && previous.value.active_profile_id.get() == Some(&project.profile_id)
            && !self.hold_changed(ctx, project_id, &previous.value).await?
        {
            return Ok(previous.clone());
        }
        let snapshot = shared.snapshot(ctx, context, &project, &commit).await?;
        let observed = Observed { project: &project, previous: previous.as_ref(), commit: &commit };
        let file = snapshot.files.iter().find(|file| file.path == FACTORY_PATH);
        let definition = match read_definition(file) {
            Ok(definition) => definition,
            Err(finding) => return self.save(ctx, observed, finding).await,
        };
        match self.judge(ctx, admin_id, observed, &definition).await? {
            Judgement::Recorded(finding) => self.save(ctx, observed, finding).await,
            Judgement::Candidate(candidate) => self.propose(ctx, admin_id, observed, &definition, &candidate).await,
        }
    }

    /// Whether the definition an earlier observation recorded would now be held for an improvement batch, or no longer
    /// is: a candidate recorded before Milo saw the merged batch waiting on it, or before a batch's comparison took that
    /// definition up. Only what can need a candidate is judged again: an absent, invalid or applied definition, and one
    /// the active profile itself holds, stand as recorded.
    async fn hold_changed(&self, ctx: &Ctx, project_id: &str, previous: &FactoryDefinitionRecord) -> Result<bool> {
        let Some(digest) = &previous.digest else { return Ok(false) };
        let is_open = matches!(previous.status, Status::Proposed | Status::Unchanged | Status::Held);
        let is_active =
            previous.profile_id.is_some() && previous.profile_id.as_ref() == previous.active_profile_id.get();
        if !is_open || is_active {
            return Ok(false);
        }
        let definition = HeldDefinition {
            digest: digest.clone(),
            profile_id: previous.profile_id.clone(),
            branch_digest: Some(digest.clone()),
            content_digest: previous.content_digest.get().cloned(),
        };
        let hold = self.projects.definition_hold(ctx, project_id, &definition).await?;
        Ok(hold.is_some() != (previous.status == Status::Held))
    }

    /// Judges a valid definition over the profile active now.
    async fn judge(
        &self,
        ctx: &Ctx,
        admin_id: &str,
        observed: Observed<'_>,
        definition: &Definition<'_>,
    ) -> Result<Judgement> {
        let context = &*self.context;
        let project = observed.project;
        let settings = &definition.parsed.definition;
        let profiles = listed::<Profile>(ctx, &*context.store, Some(&project.id)).await?;
        let active = required::<Profile>(ctx, &*context.store, &project.profile_id).await?;
        let candidate = definition.candidate(&active.value, observed.commit)?;
        let normalized = match normalized_candidate(&candidate)? {
            Ok(normalized) => normalized,
            Err(problems) => return Ok(Judgement::Recorded(definition.refused(problems))),
        };
        // Nothing needs adoption: the active profile holds this very definition, or only operational settings changed and
        // they need no candidate.
        if same_adopted_content(active.object(), &normalized.content, settings) {
            let is_own = source_of(&active.value).is_some_and(|source| source.digest == definition.digest);
            let status = if is_own { Status::Unchanged } else { Status::Applied };
            return Ok(Judgement::Recorded(definition.valid(status, Some(active.value.id))));
        }
        if normalized.content.array("extensions").is_some_and(|extensions| !extensions.is_empty()) {
            let problem = EXTENSIONS_REFUSED_REASON.to_owned();
            return Ok(Judgement::Recorded(definition.refused(vec![problem])));
        }
        // An earlier candidate is reused only when it holds exactly what this definition yields over the active profile,
        // whatever profile it was first built over.
        let pending = profiles.iter().find(|profile| {
            profile.value.id != active.value.id
                && source_of(&profile.value).is_some()
                && same_adopted_content(profile.object(), &normalized.content, settings)
        });
        let pending = pending.map(|profile| profile.value.id.clone());
        if let Some(reason) = self.hold(ctx, admin_id, &project.id, definition, pending.clone()).await? {
            let held = Finding { problems: vec![reason], ..definition.valid(Status::Held, None) };
            return Ok(Judgement::Recorded(held));
        }
        if pending.is_some() {
            return Ok(Judgement::Recorded(definition.valid(Status::Unchanged, pending)));
        }
        // A reviewed workflow bound to evidence the branch has moved past cannot be checked against it until an
        // administrator revises it. That lasts, so it is recorded with its reason instead of being read again as a race.
        let workflow = Some(&normalized.workflow);
        if stale_workflow_references(ctx, context, project, workflow, observed.commit).await? {
            return Ok(Judgement::Recorded(definition.refused(vec![STALE_WORKFLOW.to_owned()])));
        }
        Ok(Judgement::Candidate(candidate))
    }

    /// Why the definition becomes no candidate of its own, over whichever profile, when an improvement batch changed it:
    /// only that batch's bundle activates it, after its comparison. A person may have merged such a batch since Milo last
    /// read its pull request, so it is read now and its merge recorded before the definition the merge left is judged; a
    /// read that fails records nothing.
    async fn hold(
        &self,
        ctx: &Ctx,
        admin_id: &str,
        project_id: &str,
        definition: &Definition<'_>,
        profile_id: Option<String>,
    ) -> Result<Option<String>> {
        for pull in self.projects.batch_pulls_to_read(ctx, project_id).await? {
            self.delivery.refresh(ctx, admin_id, project_id, &pull).await?;
        }
        let definition = HeldDefinition {
            digest: definition.digest.to_owned(),
            profile_id,
            branch_digest: Some(definition.digest.to_owned()),
            content_digest: Some(definition.content_digest.clone()),
        };
        self.projects.definition_hold(ctx, project_id, &definition).await
    }

    /// Stores the candidate and the record naming it in one transaction, under the record's condition.
    ///
    /// The candidate passes the same validations as an administrator's revision: secrets, extensions and workflow
    /// compatibility. A refusal of them is the definition's and is recorded; a race or a provider failure is not its
    /// fault: nothing is recorded, and it is read again.
    async fn propose(
        &self,
        ctx: &Ctx,
        admin_id: &str,
        observed: Observed<'_>,
        definition: &Definition<'_>,
        candidate: &Object,
    ) -> Result<Entry<FactoryDefinitionRecord>> {
        let project = observed.project;
        let record = |ctx: Ctx, profile_id: String| -> BoxFuture<'_, _> {
            let finding = definition.valid(Status::Proposed, Some(profile_id));
            Box::pin(async move { self.save(&ctx, observed, finding).await })
        };
        let proposed =
            self.projects.propose(ctx, admin_id, &project.id, candidate, project.revision, &record).await;
        let refusal = match &proposed {
            Ok(_) => None,
            Err(error) => error.find::<Failure>().map(|failure| failure.code),
        };
        match refusal {
            Some(code @ (Code::InvalidInput | Code::NotReady)) => {
                let problem = format!("프로파일 검증을 통과하지 못했습니다 ({}).", code.as_str());
                self.save(ctx, observed, definition.refused(vec![problem])).await
            }
            _ => proposed,
        }
    }

    async fn save(
        &self,
        ctx: &Ctx,
        observed: Observed<'_>,
        finding: Finding,
    ) -> Result<Entry<FactoryDefinitionRecord>> {
        let Observed { project, previous, commit } = observed;
        let mut held = previous.and_then(|previous| previous.value.held_digests.clone()).unwrap_or_default();
        if finding.status == Status::Held {
            held = unique(held.into_iter().chain(finding.digest.clone()));
        }
        let observation = Observation {
            commit,
            digest: finding.digest.as_deref(),
            status: finding.status,
            problems: &finding.problems,
            profile_id: finding.profile_id.as_deref(),
            operations: match &finding.operations {
                Operations::None => Value::Null,
                Operations::Kept => kept_operations(previous),
                Operations::Defined(operations) => operations_object(operations).into(),
            },
            ignored: &finding.ignored,
            adjusted: &finding.adjusted,
            active_profile_id: Some(&project.profile_id),
        };
        let observation = observation
            .object()
            .with("contentDigest", Value::or_null(finding.content_digest))
            .with("heldDigests", held);
        let target = DefinitionTarget {
            project,
            previous,
            id: &factory_definition_record_id(&project.id),
            goal: FactoryGoal::Product,
            path: FACTORY_PATH,
        };
        save_definition_record(ctx, &self.context, target, &observation, |_| async { Ok(()) }).await
    }
}

/// The definition a profile was built from; None for one that a person wrote.
fn source_of(profile: &Profile) -> Option<&FactorySource> {
    profile.source.get().filter(|source| source.path == FACTORY_PATH)
}

/// Reads and parses the definition file, or answers what is recorded of one that is absent or invalid.
fn read_definition(file: Option<&RuntimeSnapshotFile>) -> std::result::Result<Definition<'_>, Finding> {
    let absent = Finding {
        status: Status::Absent,
        digest: None,
        content_digest: None,
        problems: Vec::new(),
        profile_id: None,
        operations: Operations::None,
        ignored: Vec::new(),
        adjusted: Vec::new(),
    };
    let Some(file) = file else { return Err(absent) };
    let invalid = |problems| Finding {
        status: Status::Invalid,
        digest: Some(file.digest.clone()),
        problems,
        operations: Operations::Kept,
        ..absent
    };
    let Some(text) = definition_text(file) else {
        return Err(invalid(vec![UNREADABLE_DEFINITION.to_owned()]));
    };
    let content_digest = content_digest(&*text);
    match parse_definition(&*text, FactoryGoal::Product) {
        Ok(parsed) => Ok(Definition { digest: &file.digest, content_digest, parsed }),
        Err(problems) => Err(Finding { content_digest: Some(content_digest), ..invalid(problems) }),
    }
}

impl Definition<'_> {
    /// The profile candidate the definition yields over the active profile.
    fn candidate(&self, active: &Profile, commit: &str) -> Result<Object> {
        let source = FactorySource {
            path: FACTORY_PATH.to_owned(),
            commit: commit.to_owned(),
            digest: self.digest.to_owned(),
            content_digest: Some(self.content_digest.clone()),
        };
        let Parsed { definition, body, .. } = &self.parsed;
        let candidate = jsjson::to_value(&factory_candidate(active, definition, body, source))?;
        let mut candidate = candidate.as_object().cloned().ok_or(Code::InternalError)?;
        let inherited = active.factory.as_ref().and_then(|factory| factory.preview.as_ref());
        merge_preview(&mut candidate, definition, inherited);
        Ok(candidate)
    }

    /// The definition as valid, its operational settings in effect.
    fn valid(&self, status: Status, profile_id: Option<String>) -> Finding {
        let (operations, _) = definition_parts(&self.parsed.definition, &ProfileFactory::default());
        Finding { status, profile_id, operations: Operations::Defined(operations), ..self.refused(Vec::new()) }
    }

    /// The definition as invalid over the active profile.
    fn refused(&self, problems: Vec<String>) -> Finding {
        Finding {
            status: Status::Invalid,
            digest: Some(self.digest.to_owned()),
            content_digest: Some(self.content_digest.clone()),
            problems,
            profile_id: None,
            operations: Operations::Kept,
            ignored: self.parsed.ignored.clone(),
            adjusted: self.parsed.adjusted.clone(),
        }
    }
}
