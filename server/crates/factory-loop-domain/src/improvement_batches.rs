use std::fmt;

use async_trait::async_trait;
use base::Result;
use cstore::{
    EChangeEncoding, Evolution, EvolutionStatus, FileChange, Pull, RemotePullState, Run, RunImprovement, RunStatus,
};
use domain::{Code, FACTORY_PATH, Failure};
use sha2::{Digest, Sha256};

/// The statuses of a run whose work is not over yet.
pub const ACTIVE_STATUSES: [RunStatus; 4] =
    [RunStatus::Queued, RunStatus::Running, RunStatus::AwaitingUser, RunStatus::AwaitingExternal];

/// How long after claiming its batch a comparison may read the definition the batch's pull request holds; otherwise it
/// records nothing and lets go, for the next attempt to read again. Each provider request of the read is bounded by 15
/// seconds and each git command by two minutes; the dispatcher pass that makes the next attempt ends within five minutes
/// anyway.
pub const COMPARISON_READ_MS: i64 = 5 * 60_000;

/// How much longer a comparison then has to record its bundle and comparison, store reads and writes only, in one
/// transaction, or it records nothing.
pub const COMPARISON_RECORD_MS: i64 = 60_000;

/// How long a comparison's claim on its batch lives: its read and record time limits together. Past it the attempt that
/// claimed the batch can record nothing any more, so the claim is no one's: it refuses no end and holds nothing, and the
/// end, the next attempt or any control pass lets it go.
pub const COMPARISON_CLAIM_MS: i64 = COMPARISON_READ_MS + COMPARISON_RECORD_MS;

/// The most kept cases one comparison replays besides the grouped requests' own.
pub const KEPT_CASES_MAX: usize = 200;

/// Whether a comparison that may still record claims the batch at `now`: a claim younger than [`COMPARISON_CLAIM_MS`].
pub fn comparison_claimed(improvement: &RunImprovement, now: f64) -> bool {
    improvement.comparing.as_ref().is_some_and(|claim| now - claim.at < COMPARISON_CLAIM_MS as f64)
}

/// The points a revision of the improvement request may leave out: all of them, by id, one at least staying.
pub fn leavable_out(run: &Run) -> Vec<String> {
    run.improvement.iter().flat_map(|improvement| &improvement.points).map(|point| point.id.clone()).collect()
}

schemaset::text_enum! {
    /// Where an improvement batch stands.
    pub enum BatchState {
        /// Its run is queued, running or waiting, or its committed batch is still to be published, compared, merged or
        /// decided.
        Open = "open",
        /// Its bundle was activated and its definition is still the active profile.
        Adopted = "adopted",
        /// After its activation the profile it replaced was activated again.
        RolledBack = "rolled_back",
        /// Another profile was activated in its place.
        Superseded = "superseded",
        /// It ended without activation: its bundle was rejected, its pull request closed without merging, it committed
        /// nothing, or it was ended with a reason before it was presented or decided.
        Ended = "ended",
    }
}

/// Where the batch of `run` stands, given the project's pull requests and bundles. A decided request, passed or not, is
/// open until its pull request is decided, also while its publication still has to be made.
pub fn state_of_batch<'a>(
    run: &Run,
    pulls: impl IntoIterator<Item = &'a Pull> + Clone,
    bundles: impl IntoIterator<Item = &'a Evolution>,
) -> BatchState {
    if ACTIVE_STATUSES.contains(&run.status) {
        return BatchState::Open;
    }
    let decided = matches!(run.status, RunStatus::Completed | RunStatus::Failed);
    let Some(improvement) =
        run.improvement.as_ref().filter(|batch| decided && batch.commit.is_some() && batch.ended.is_none())
    else {
        return BatchState::Ended;
    };
    let bundle_id = improvement.evolution_id.as_deref();
    let bundle = bundles.into_iter().find(|bundle| Some(bundle.id.as_str()) == bundle_id);
    match bundle.map(|bundle| bundle.status) {
        Some(EvolutionStatus::Adopted) => match &improvement.deactivated {
            None => BatchState::Adopted,
            Some(deactivated) if deactivated.rollback => BatchState::RolledBack,
            Some(_) => BatchState::Superseded,
        },
        Some(EvolutionStatus::Rejected) => BatchState::Ended,
        Some(EvolutionStatus::Proposed) | None => match batch_pull(run, pulls) {
            Some(pull) if pull.remote.state == RemotePullState::Closed => BatchState::Ended,
            _ => BatchState::Open,
        },
    }
}

/// The one pull request an improvement batch is presented as: the one its first commit made, or, for a batch worked
/// again without some points that has none of its own yet, the one of the batch it redoes, which its first commit
/// updates. No commit of the batch is sent to any other pull request, so a batch has at most one.
pub fn batch_pull<'a>(run: &Run, pulls: impl IntoIterator<Item = &'a Pull> + Clone) -> Option<&'a Pull> {
    let pull_of = |run_id: &str| pulls.clone().into_iter().find(|pull| pull.run_id == run_id);
    pull_of(&run.id).or_else(|| pull_of(run.predecessor_id.as_deref()?))
}

/// Why a definition an improvement batch changed is not selected as a profile outside that batch's bundle.
pub const BATCH_DEFINITION_HELD_REASON: &str = "개선 묶음이 바꾼 정의는 그 묶음의 벤치마크 비교를 거쳐 개선 묶음으로만 활성화할 수 있습니다. 병합한 정의가 비교한 정의와 다르면 묶음을 다시 비교해야 합니다.";

/// The refusal of a profile selection that would activate a definition an improvement batch changed outside that batch's
/// bundle: a [`Code::NotReady`] failure whose text people read is [`BATCH_DEFINITION_HELD_REASON`], the reason the
/// repository definition's record shows for the same definition.
#[derive(Clone, Copy, Debug)]
pub struct BatchDefinitionHeld;

impl fmt::Display for BatchDefinitionHeld {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(BATCH_DEFINITION_HELD_REASON)
    }
}

impl std::error::Error for BatchDefinitionHeld {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        static CAUSE: Failure = Failure { code: Code::NotReady };
        Some(&CAUSE)
    }
}

/// The `MILO.md` text the improvement request's latest build wrote, decoded from its encoding as UTF-8 (each invalid
/// sequence as U+FFFD); none when the build left the file as the base has it or removed it.
pub fn built_definition(run: &Run) -> Option<String> {
    let change = definition_changes(&run.changes).next()?;
    Some(jsjson::decode_utf8(&written_bytes(change)?).into_owned())
}

/// Whether the batch's own commit changes the factory definition.
pub fn changes_definition(run: &Run) -> bool {
    definition_changes(committed(run)).next().is_some()
}

/// The digests of the `MILO.md` the batch's own commit wrote: the SHA-256, in hex, of the bytes a provider reads back,
/// one per write that does not remove the file.
pub fn written_definitions(run: &Run) -> Vec<String> {
    definition_changes(committed(run))
        .filter_map(written_bytes)
        .map(|bytes| hex::encode(Sha256::digest(bytes)))
        .collect()
}

fn committed(run: &Run) -> &[FileChange] {
    run.improvement.as_ref().and_then(|improvement| improvement.commit.as_deref()).unwrap_or_default()
}

fn definition_changes(changes: &[FileChange]) -> impl Iterator<Item = &FileChange> {
    changes.iter().filter(|change| change.path == FACTORY_PATH)
}

/// The bytes a change writes; none when it removes the file.
fn written_bytes(change: &FileChange) -> Option<Vec<u8>> {
    let content = change.content.as_deref()?;
    Some(match change.encoding {
        EChangeEncoding::Base64 => js::decode_base64(content),
        EChangeEncoding::Utf8 => content.as_bytes().to_vec(),
    })
}

/// What a provider knows of a repository's history.
#[async_trait]
pub trait CommitAncestry: Send + Sync {
    /// Whether the history of `version` holds `commit`; none when the provider cannot say.
    async fn contains(&self, version: &str, commit: &str) -> Result<Option<bool>>;
}

/// Whether the provider shows that the history of `commit` holds none of the merge commits: false as soon as one is
/// unnamed, held, or its answer is unknown, asking no further. A failed question fails the answer.
pub async fn lacks_merges(commit: &str, merges: &[Option<&str>], ancestry: &dyn CommitAncestry) -> Result<bool> {
    for merge in merges {
        let Some(merge) = merge else { return Ok(false) };
        if ancestry.contains(commit, merge).await? != Some(false) {
            return Ok(false);
        }
    }
    Ok(true)
}
