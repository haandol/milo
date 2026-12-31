//! The factory definition that a batch's pull request holds, and the profile candidate it yields.

use base::Result;
use cruntime::{EEncoding, RuntimeSnapshot, RuntimeSnapshotFile};
use cstore::{Benchmark, FactoryGoal, FactorySource, Profile, Project, Pull, RemotePullState, Run};
use ctx::Ctx;
use domain::{Code, FACTORY_PATH, ensure};
use factory::Parsed;
use factory_loop_domain::improvement_of;
use js::prefix_utf16;
use jsjson::{Object, Value};
use platform::source_credential;
use profile::profile_content;
use profile_candidate::parse_candidate;
use profile_domain::{content_digest, definition_text, factory_candidate, parse_definition};
use records::{Entry, required, stored};

use crate::Improvements;
use crate::improvements::comparison_id;

/// What the name of a candidate that keeps the active profile's settings keeps of its name, in UTF-16 code units.
const NAME_KEPT: usize = 185;

/// The definition a batch's pull request holds now.
pub(crate) struct Held {
    project: Project,
    /// The commit that was read.
    sha: String,
    /// Its `MILO.md`; None when it has none.
    pub(crate) file: Option<RuntimeSnapshotFile>,
}

impl Improvements {
    /// The definition the batch's pull request holds now, as the provider answers it: its head while it is open, the default
    /// branch once it was merged. An incomplete read is `not_ready`.
    pub(crate) async fn held_definition(
        &self,
        ctx: &Ctx,
        administrator_id: &str,
        run: &Run,
        pull: &Pull,
    ) -> Result<Held> {
        let context = &*self.context;
        let project = required::<Project>(ctx, &*context.store, &run.project_id).await?.value;
        let sha = match pull.remote.state {
            RemotePullState::Merged => context.current_source(ctx, administrator_id, &project.id).await?.branch_sha,
            RemotePullState::Open | RemotePullState::Closed => pull.remote.head_sha.clone(),
        };
        let file = definition_file(self.snapshot(ctx, &project, &sha).await?);
        Ok(Held { project, sha, file })
    }

    /// The `MILO.md` text of the commit the request works from; None when it has none.
    pub(crate) async fn base_definition(&self, ctx: &Ctx, run: &Run) -> Result<Option<String>> {
        let project = required::<Project>(ctx, &*self.context.store, &run.project_id).await?.value;
        let file = definition_file(self.snapshot(ctx, &project, &run.source_sha).await?);
        Ok(file.and_then(text_of))
    }

    /// The project's complete snapshot of the commit; an incomplete one, or one of another commit, is `not_ready`.
    async fn snapshot(&self, ctx: &Ctx, project: &Project, sha: &str) -> Result<RuntimeSnapshot> {
        let context = &*self.context;
        let connection = &project.connection;
        let credential = context.store.secret(ctx, &project.id, &connection.credential_id).await?;
        let source = context.source.as_deref().ok_or(Code::NotReady)?;
        let snapshot = source.snapshot(ctx, connection, &source_credential(credential), sha).await?;
        ensure(snapshot.complete && snapshot.sha == sha, Code::NotReady)?;
        Ok(snapshot)
    }

    /// The profile candidate the held definition yields: its `MILO.md` over the active profile, or the active profile's
    /// settings when it has none. It is `not_ready` while the file's content is not at hand, and `invalid_input` for a file
    /// that is no valid definition, one the snapshot takes for no text among them.
    pub(crate) async fn held_candidate(&self, ctx: &Ctx, held: &Held) -> Result<Object> {
        let active = required::<Profile>(ctx, &*self.context.store, &held.project.profile_id).await?;
        let Some(file) = &held.file else { return renamed_candidate(&active, " · 개선 묶음") };
        ensure(file.content.is_some(), Code::NotReady)?;
        let text = &*definition_text(file).ok_or(Code::InvalidInput)?;
        let parsed = parse_definition(text, FactoryGoal::Product).map_err(|_| Code::InvalidInput)?;
        let source = FactorySource {
            path: FACTORY_PATH.to_owned(),
            commit: held.sha.clone(),
            digest: file.digest.clone(),
            content_digest: Some(content_digest(text)),
        };
        defined_candidate(&active, &parsed, source)
    }

    /// Whether comparing the definition whose `MILO.md` is `file`, None for none, would start a comparison: the batch
    /// compared nothing yet, or another `MILO.md` than this one.
    ///
    /// The files are told apart by the digest of their text, which a provider's own digest of the file is not.
    pub(crate) async fn is_new_definition(
        &self,
        ctx: &Ctx,
        run: &Run,
        file: Option<&RuntimeSnapshotFile>,
    ) -> Result<bool> {
        let store = &*self.context.store;
        let Some(id) = improvement_of(run).and_then(comparison_id) else { return Ok(true) };
        let Some(benchmark) = stored::<Benchmark>(ctx, store, id).await? else { return Ok(true) };
        let profile = required::<Profile>(ctx, store, &benchmark.value.candidate.profile_id).await?.value;
        let compared = profile.source.get().map(|source| source.content_digest.as_ref().unwrap_or(&source.digest));
        let digest_of = |file| definition_text(file).map(|text| content_digest(&*text));
        let held = file.map(|file| digest_of(file).unwrap_or_else(|| file.digest.clone()));
        Ok(compared != held.as_ref())
    }
}

fn definition_file(snapshot: RuntimeSnapshot) -> Option<RuntimeSnapshotFile> {
    snapshot.files.into_iter().find(|file| file.path == FACTORY_PATH)
}

/// The file's text as UTF-8, whatever the snapshot takes the file for; None when the snapshot keeps it without its
/// content.
fn text_of(file: RuntimeSnapshotFile) -> Option<String> {
    let content = file.content?;
    Some(match file.encoding {
        EEncoding::Base64 => jsjson::decode_utf8(&js::decode_base64(content)).into_owned(),
        EEncoding::Utf8 => content,
    })
}

/// The active profile's settings as a candidate without a source, its name with the suffix.
pub(crate) fn renamed_candidate(active: &Entry<Profile>, suffix: &str) -> Result<Object> {
    let mut name = prefix_utf16(&active.value.name, NAME_KEPT);
    name.push_str(suffix);
    let candidate = profile_content(active.object())
        .with("name", name)
        .with("parentId", &active.value.id)
        .with("source", Value::Null);
    Ok(parse_candidate(&candidate.into()).map_err(|_| Code::InvalidInput)?)
}

/// The candidate a definition from the source yields over the active profile, as the profile schema takes it.
pub(crate) fn defined_candidate(active: &Entry<Profile>, parsed: &Parsed, source: FactorySource) -> Result<Object> {
    let candidate = factory_candidate(&active.value, &parsed.definition, &parsed.body, source);
    let candidate = jsjson::to_value(&candidate)?;
    Ok(parse_candidate(&candidate).map_err(|_| Code::InvalidInput)?)
}
