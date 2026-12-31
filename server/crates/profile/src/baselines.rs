//! The adoption of a project's reviewed baseline candidates.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use base::Result;
use cruntime::RuntimeSnapshot;
use cstore::{
    Baseline, BaselineChange, BaselineStatus, Coverage, CoverageStatus, Evolution, EvolutionStatus, FileChange,
    Project, Pull, RemotePullState, Role,
};
use ctx::Ctx;
use domain::{Code, ensure};
use futures::future::BoxFuture;
use jsjson::{Object, Value, format_number, obj};
use platform::Context;
use records::{Entry, listed, put, required, stored};
use workscope::baseline::{changed_paths, reviewed_document, tree_is_source_plus_changes};

use crate::milo_merges::Interval;
use crate::repository::Repository;

/// The coverage reason of a file the merged initialization added.
const REVIEWED_INITIALIZATION: &str = "관리자가 검토한 초기화 변경에 포함된 파일입니다.";

/// Sends the project's requests whose analysis or decisions rest on meaning the adopted business model states differently
/// back to confirmation, as the actor's change, inside the caller's transaction. It is
/// [`requests::require_meaning_reconfirmation`] over every request of the project; the arguments are the project and the
/// actor.
pub type ReconfirmMeaning =
    Arc<dyn for<'a> Fn(&'a Ctx, &'a str, &'a str) -> BoxFuture<'a, Result<()>> + Send + Sync>;

/// Adopts a project's reviewed baseline candidates and business models: by an administrator or, for a baseline the
/// branch moved on without changing a reviewed document outside merged Milo changes, automatically.
pub struct Baselines {
    pub(crate) context: Arc<Context>,
    pub(crate) reconfirm_meaning: ReconfirmMeaning,
    /// The last judgement per project that a candidate waits for an administrator: the candidate's revision and the
    /// adoption it would inherit.
    waiting: Mutex<HashMap<String, String>>,
}

/// The automatic renewal of an inherited adoption.
struct Renewal {
    previous_id: String,
    /// The version the inherited adoption was judged at.
    adopted_sha: String,
    grounds: Grounds,
}

/// Why an adoption may be renewed without an administrator.
enum Grounds {
    /// The difference is exactly these merged pull requests of Milo.
    MiloPulls(Vec<String>),
    /// Other commits changed these paths, and no reviewed document among them.
    OtherCommits(Vec<String>),
}

/// The adoption one transaction records.
struct Adoption<'a> {
    actor_id: &'a str,
    project_id: &'a str,
    id: &'a str,
    revision: f64,
    adopted_sha: String,
    coverage: Value,
    renewal: Option<&'a Renewal>,
}

/// Refuses (`not_ready`) the adoption of a record a proposed evolution bundle targets: a separate adoption cannot
/// activate one member of a pending coordinated change.
pub async fn ensure_independent_adoption(ctx: &Ctx, context: &Context, project_id: &str, id: &str) -> Result<()> {
    let bundles = listed::<Evolution>(ctx, &*context.store, Some(project_id)).await?;
    let is_targeted = bundles.iter().any(|bundle| {
        bundle.value.status == EvolutionStatus::Proposed
            && bundle.value.targets.iter().any(|target| target.id == id)
    });
    ensure(!is_targeted, Code::NotReady)
}

impl Baselines {
    pub fn new(context: Arc<Context>, reconfirm_meaning: ReconfirmMeaning) -> Baselines {
        Baselines { context, reconfirm_meaning, waiting: Mutex::default() }
    }

    /// Renews the project's baseline without an administrator, only when the fresh candidate proposes no harness change,
    /// conflict or unknown area and its version either is exactly the version an administrator adopted plus the changes of
    /// Milo's pull requests the provider confirms merged after it, on disjoint paths, or differs from it, whoever
    /// committed the difference, in no reviewed document: a harness, decision or factory definition file changed outside
    /// Milo's merged changes waits for an administrator's review. An adoption a harness change or a reconnect invalidated
    /// is never inherited.
    ///
    /// The renewed record names the inherited baseline and the merged pull requests, audited as `baseline.renewed`, or,
    /// over other commits, every changed path, audited as `baseline.renewed_branch`. None waits for an administrator;
    /// that judgement is remembered for the same candidate revision and inherited adoption, so waiting does not read the
    /// source again.
    pub async fn renew_after_merge(
        &self,
        ctx: &Ctx,
        actor_id: &str,
        project_id: &str,
        id: &str,
    ) -> Result<Option<Entry<Baseline>>> {
        let store = &*self.context.store;
        let project = self.context.project(ctx, actor_id, project_id, Role::Admin).await?;
        let candidate = required::<Baseline>(ctx, store, id).await?.value;
        ensure(candidate.project_id == project_id, Code::NotFound)?;
        let is_plain = candidate.status == BaselineStatus::Candidate && candidate.changes.is_empty();
        if !is_plain || !is_complete(&candidate) {
            return Ok(None);
        }
        let Some(baseline_id) = &project.baseline_id else { return Ok(None) };
        let Some(previous) = stored::<Baseline>(ctx, store, baseline_id).await? else { return Ok(None) };
        let previous = previous.value;
        let Some(adopted_sha) = inheritable(&previous, &candidate.source_sha) else { return Ok(None) };
        let revision = format_number(candidate.revision);
        let judgement = [&*candidate.id, &*revision, &*previous.id, &**adopted_sha].join(":");
        if self.is_waiting(project_id, &judgement) {
            return Ok(None);
        }
        let grounds = self.renewal_grounds(ctx, &project, adopted_sha, &candidate.source_sha).await?;
        let Some(grounds) = grounds else {
            self.waiting().insert(project_id.to_owned(), judgement);
            return Ok(None);
        };
        self.waiting().remove(project_id);
        let renewal = Renewal { previous_id: previous.id.clone(), adopted_sha: adopted_sha.clone(), grounds };
        self.adopt_reviewed(ctx, actor_id, project_id, id, candidate.revision, Some(&renewal)).await.map(Some)
    }

    fn waiting(&self) -> MutexGuard<'_, HashMap<String, String>> {
        self.waiting.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn is_waiting(&self, project_id: &str, judgement: &str) -> bool {
        self.waiting().get(project_id).is_some_and(|waiting| waiting == judgement)
    }

    /// Why the version `candidate_sha` may inherit the adoption at `adopted_sha`; None when it waits for an administrator.
    async fn renewal_grounds(
        &self,
        ctx: &Ctx,
        project: &Project,
        adopted_sha: &str,
        candidate_sha: &str,
    ) -> Result<Option<Grounds>> {
        let repository = Repository::open(ctx, &self.context, project).await?;
        let before = repository.snapshot(ctx, adopted_sha).await?;
        let after = repository.snapshot(ctx, candidate_sha).await?;
        let interval = Interval {
            repository: &repository,
            from_sha: adopted_sha,
            to_sha: candidate_sha,
            before: &before,
            after: &after,
        };
        if let Some(pulls) = interval.milo_merges(ctx, &*self.context.store, &project.id).await? {
            return Ok(Some(Grounds::MiloPulls(pulls)));
        }
        // Other commits leave every reviewed document as it was adopted: the fresh analysis carries the rest.
        let changed = changed_paths(&before, &after);
        let is_unreviewed = |paths: &Vec<String>| !paths.iter().any(|path| reviewed_document(path));
        Ok(changed.filter(is_unreviewed).map(Grounds::OtherCommits))
    }

    /// An administrator's adoption of a reviewed baseline revision.
    ///
    /// An unchanged candidate is adopted at its own version, which must still be the branch head. A candidate with
    /// harness changes is adopted only after its initialization pull request is merged according to the provider, at the
    /// merged branch head, and only when that whole tree is the frozen source plus exactly the reviewed changes and every
    /// source file was reviewed. The adoption replaces any earlier one, which becomes stale.
    pub async fn adopt(
        &self,
        ctx: &Ctx,
        actor_id: &str,
        project_id: &str,
        id: &str,
        revision: f64,
    ) -> Result<Entry<Baseline>> {
        self.adopt_reviewed(ctx, actor_id, project_id, id, revision, None).await
    }

    async fn adopt_reviewed(
        &self,
        ctx: &Ctx,
        actor_id: &str,
        project_id: &str,
        id: &str,
        revision: f64,
        renewal: Option<&Renewal>,
    ) -> Result<Entry<Baseline>> {
        let context = &*self.context;
        context.project(ctx, actor_id, project_id, Role::Admin).await?;
        ensure_independent_adoption(ctx, context, project_id, id).await?;
        let candidate = required::<Baseline>(ctx, &*context.store, id).await?;
        ensure(candidate.value.project_id == project_id, Code::NotFound)?;
        let branch_sha = context.current_source(ctx, actor_id, project_id).await?.branch_sha;
        let coverage = if candidate.value.changes.is_empty() {
            ensure(branch_sha == candidate.value.source_sha, Code::Conflict)?;
            candidate.object().member("coverage").clone()
        } else {
            self.merged_coverage(ctx, actor_id, project_id, &candidate, &branch_sha).await?
        };
        let action = match renewal.map(|renewal| &renewal.grounds) {
            None => "baseline.adopted",
            Some(Grounds::MiloPulls(_)) => "baseline.renewed",
            Some(Grounds::OtherCommits(_)) => "baseline.renewed_branch",
        };
        let adoption = &Adoption { actor_id, project_id, id, revision, adopted_sha: branch_sha, coverage, renewal };
        let recorded = context.write(ctx, actor_id, project_id, action, id, |ctx| async move {
            self.record_adoption(&ctx, adoption).await
        });
        recorded.await
    }

    /// The coverage of a changed candidate at the merged version: that of each reviewed file at its digest there, and of
    /// each file the merged change added. The change is merged when the provider says so of its initialization pull
    /// request (`not_ready` before that; one of another project or run is `not_found`).
    async fn merged_coverage(
        &self,
        ctx: &Ctx,
        actor_id: &str,
        project_id: &str,
        candidate: &Entry<Baseline>,
        merged_sha: &str,
    ) -> Result<Value> {
        let context = &*self.context;
        let baseline = &candidate.value;
        let pull_id = baseline.pull_id.as_ref().ok_or(Code::NotReady)?;
        let pull = required::<Pull>(ctx, &*context.store, pull_id).await?.value;
        ensure(pull.project_id == project_id && pull.run_id == baseline.run_id, Code::NotFound)?;
        let project = context.project(ctx, actor_id, project_id, Role::Admin).await?;
        let repository = Repository::open(ctx, context, &project).await?;
        let remote = repository.pull(ctx, &pull.remote.remote_id).await?;
        ensure(remote.state == RemotePullState::Merged, Code::NotReady)?;
        let merged = repository.snapshot(ctx, merged_sha).await?;
        let original = repository.snapshot(ctx, &baseline.source_sha).await?;
        ensure(merged.complete && original.complete, Code::NotReady)?;
        let coverage = coverage_after_merge(candidate, &original, &merged)?;
        let latest = context.current_source(ctx, actor_id, project_id).await?;
        ensure(latest.branch_sha == merged_sha, Code::Conflict)?;
        Ok(coverage)
    }

    /// Adopts the candidate in the caller's transaction, where everything it rests on is read again. A renewal inherits
    /// the adoption it was judged against only while that is still the project's baseline, still at that version and still
    /// inheritable: a harness change or a reconnect committed while the provider was read ends it as a conflict, and the
    /// next pass leaves the candidate to an administrator.
    async fn record_adoption(&self, ctx: &Ctx, adoption: &Adoption<'_>) -> Result<Entry<Baseline>> {
        let Adoption { actor_id, project_id, id, .. } = *adoption;
        let context = &*self.context;
        let store = &*context.store;
        let project = context.project(ctx, actor_id, project_id, Role::Admin).await?;
        let current = required::<Baseline>(ctx, store, id).await?;
        ensure_independent_adoption(ctx, context, project_id, id).await?;
        ensure(current.value.revision == adoption.revision, Code::Conflict)?;
        if let Some(renewal) = adoption.renewal {
            ensure(project.baseline_id.as_ref() == Some(&renewal.previous_id), Code::Conflict)?;
            let previous = stored::<Baseline>(ctx, store, &renewal.previous_id).await?;
            let inherited =
                previous.as_ref().and_then(|previous| inheritable(&previous.value, &current.value.source_sha));
            ensure(inherited == Some(&renewal.adopted_sha), Code::Conflict)?;
        }
        let is_adoptable =
            matches!(current.value.status, BaselineStatus::Candidate | BaselineStatus::AwaitingMerge);
        ensure(is_adoptable && is_complete(&current.value), Code::NotReady)?;
        for earlier in listed::<Baseline>(ctx, store, Some(project_id)).await? {
            if earlier.value.id != id && earlier.value.status == BaselineStatus::Adopted {
                let stale = earlier
                    .object()
                    .clone()
                    .with("status", BaselineStatus::Stale.as_str())
                    .with("updatedAt", context.now());
                put::<Baseline>(ctx, store, stale, earlier.value.revision).await?;
            }
        }
        let mut adopted = current
            .object()
            .clone()
            .with("status", BaselineStatus::Adopted.as_str())
            .with("adoptedSha", &adoption.adopted_sha)
            .with("coverage", &adoption.coverage)
            .with("adoptedBy", actor_id);
        if let Some(renewal) = adoption.renewal {
            adopted.set("renewal", renewal.object());
        }
        adopted.set("updatedAt", context.now());
        let adopted = put::<Baseline>(ctx, store, adopted, adoption.revision).await?;
        let project = required::<Project>(ctx, store, project_id).await?;
        let next = project
            .object()
            .clone()
            .with("baselineId", id)
            .with("authorityEpoch", project.value.authority_epoch + 1.0)
            .with("updatedAt", context.now());
        put::<Project>(ctx, store, next, project.value.revision).await?;
        Ok(adopted)
    }
}

impl Renewal {
    /// The renewal as the baseline's record keeps it.
    fn object(&self) -> Object {
        let (pulls, changed) = match &self.grounds {
            Grounds::MiloPulls(pulls) => (pulls.as_slice(), None),
            Grounds::OtherCommits(paths) => (&[][..], Some(paths.as_slice())),
        };
        let mut renewal = obj! { "previousBaselineId" => &self.previous_id, "pullIds" => pulls };
        if let Some(changed) = changed {
            renewal.set("changedPaths", changed);
        }
        renewal
    }
}

/// Whether the candidate leaves nothing open: no conflict and no unknown area.
fn is_complete(baseline: &Baseline) -> bool {
    baseline.conflicts.is_empty() && baseline.coverage.iter().all(|entry| entry.status != CoverageStatus::Unknown)
}

/// The version of the adoption that an automatic renewal to a candidate at `candidate_sha` may inherit: an administrator
/// adopted it at another version, and only the branch moving on aged it. An adoption a harness change or a reconnect
/// invalidated waits for an administrator's review.
fn inheritable<'a>(previous: &'a Baseline, candidate_sha: &str) -> Option<&'a String> {
    let is_valid = previous.adopted_by.is_some() && previous.invalidated_by.is_none();
    previous.adopted_sha.as_ref().filter(|sha| is_valid && *sha != candidate_sha)
}

/// The coverage of the merged tree, which has to be the reviewed source plus exactly the reviewed changes, with every
/// file of that source reviewed at its digest (`conflict` otherwise).
fn coverage_after_merge(
    candidate: &Entry<Baseline>,
    original: &RuntimeSnapshot,
    merged: &RuntimeSnapshot,
) -> Result<Value> {
    let baseline = &candidate.value;
    let recorded = candidate.object().array("coverage").unwrap_or_default().iter().filter_map(Value::as_object);
    let mut reviewed: HashMap<&str, (&Coverage, &Object)> = HashMap::new();
    for (entry, object) in baseline.coverage.iter().zip(recorded) {
        // Of two entries for one path the first counts.
        reviewed.entry(&entry.path).or_insert((entry, object));
    }
    let is_reviewed = original.files.iter().all(|file| {
        reviewed.get(&*file.path).is_some_and(|(entry, _)| {
            entry.digest.as_ref() == Some(&file.digest) && entry.status != CoverageStatus::Unknown
        })
    });
    let changes: Vec<FileChange> = baseline.changes.iter().map(file_change).collect();
    ensure(is_reviewed && tree_is_source_plus_changes(original, &changes, merged), Code::Conflict)?;
    let entries = merged.files.iter().map(|file| {
        let entry = match reviewed.get(&*file.path) {
            Some((_, object)) => (*object).clone(),
            None => obj! {
                "path" => &file.path,
                "status" => CoverageStatus::Analyzed.as_str(),
                "reason" => REVIEWED_INITIALIZATION,
            },
        };
        entry.with("digest", &file.digest)
    });
    Ok(entries.collect())
}

fn file_change(change: &BaselineChange) -> FileChange {
    FileChange {
        path: change.path.clone(),
        content: change.content.clone(),
        encoding: change.encoding,
        executable: change.executable,
    }
}
