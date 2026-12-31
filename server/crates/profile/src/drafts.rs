//! A project's factory definition draft.

use std::error::Error;
use std::fmt;
use std::sync::Arc;

use base::Result;
use cstore::{FactoryDraft, FactoryGoal, Role};
use ctx::Ctx;
use domain::{Code, Failure, ensure};
use jsjson::{JsString, Object, Value, obj};
use platform::{Context, StateStore, ensure_no_project_secret, hash, hash_text};
use profile_domain::{is_secret_shaped, parse_definition};
use records::{Entry, put, stored};
use store::Kind;

/// The longest draft taken, in code points: a definition's front matter and its body together.
pub const FACTORY_DRAFT_MAX: usize = 200_000;

/// Why a draft holding a secret-shaped value is refused.
pub const SECRET_DRAFT_PROBLEM: &str = "비밀로 보이는 값이 있습니다. 비밀은 연결 입력으로만 넘깁니다.";

/// The largest whole number a revision may be, the last that has no neighbour written the same.
const MAX_SAFE_INTEGER: f64 = 9_007_199_254_740_991.0;

/// A draft refused before anything is stored, with the reasons the definition parser gives: an `invalid_input` failure.
/// They name keys and rules, never the draft's values. Its text is what people read: the refusal and its reasons.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DraftRejected {
    pub problems: Vec<String>,
}

impl fmt::Display for DraftRejected {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "팩토리 정의 초안을 받지 않았습니다. {}", self.problems.join(" "))
    }
}

impl Error for DraftRejected {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        static CAUSE: Failure = Failure { code: Code::InvalidInput };
        Some(&CAUSE)
    }
}

/// The project's one draft record.
pub fn factory_draft_id(project_id: &str) -> String {
    hash(obj! { "factoryDraft" => project_id })[..32].to_owned()
}

/// The draft as stored at the revision; None when that revision is not kept.
pub async fn factory_draft_at(
    ctx: &Ctx,
    store: &dyn StateStore,
    project_id: &str,
    revision: f64,
) -> Result<Option<FactoryDraft>> {
    let id = factory_draft_id(project_id);
    let kept = store.revisions(ctx, Kind::FactoryDrafts, &id, project_id, revision as i64 - 1, 1).await?;
    let draft = kept.first().map(|draft| cstore::decode::<FactoryDraft>(draft)).transpose()?;
    Ok(draft.filter(|draft| draft.revision == revision))
}

/// A project's factory definition draft: the text an administrator, or the installation agent acting as one, submits for
/// a repository whose branch may have no `MILO.md` yet. It is untrusted input.
///
/// Storing it changes nothing else, no profile, run, permission, approval or budget: a baseline run admitted afterwards
/// verifies it in Milo's isolation and proposes the definition of the checks that passed through the reviewed
/// initialization pull request, and only what an administrator merges there and activates as a profile ever applies.
pub struct FactoryDrafts {
    context: Arc<Context>,
}

/// A draft write: the revision the writer read, 0 for a project without a draft, and the text.
struct DraftInput<'a> {
    revision: f64,
    text: &'a JsString,
}

/// Reads a draft write exactly: an object of a whole, non-negative revision and a text of 1 to [`FACTORY_DRAFT_MAX`] code
/// points, nothing else.
fn read_input(input: &Value) -> Option<DraftInput<'_>> {
    let input = input.as_object().filter(|input| input.len() == 2)?;
    let revision = input
        .number("revision")
        .filter(|revision| revision.fract() == 0.0 && (0.0..=MAX_SAFE_INTEGER).contains(revision))?;
    let Value::String(text) = input.member("text") else { return None };
    (1..=FACTORY_DRAFT_MAX).contains(&text.code_point_count()).then_some(DraftInput { revision, text })
}

impl FactoryDrafts {
    pub fn new(context: Arc<Context>) -> FactoryDrafts {
        FactoryDrafts { context }
    }

    /// The current draft with its text, for an administrator; None when the project has none.
    pub async fn draft(&self, ctx: &Ctx, actor_id: &str, project_id: &str) -> Result<Option<Entry<FactoryDraft>>> {
        self.context.project(ctx, actor_id, project_id, Role::Admin).await?;
        stored(ctx, &*self.context.store, &factory_draft_id(project_id)).await
    }

    /// Stores a new draft revision over the one the writer read, a `{revision, text}`, and answers it as stored.
    ///
    /// It must pass the repository definition's own rules (syntax, known keys, value ranges and template) and hold nothing
    /// shaped like a secret ([`DraftRejected`]) nor any of the project's secrets (`invalid_input`); otherwise it is
    /// refused and the stored draft stays as it was. A revision other than the stored one is a `conflict`. The same text
    /// again over the same revision stores nothing new.
    pub async fn save(
        &self,
        ctx: &Ctx,
        actor_id: &str,
        project_id: &str,
        input: &Value,
    ) -> Result<Entry<FactoryDraft>> {
        let DraftInput { revision, text } = read_input(input).ok_or(Code::InvalidInput)?;
        let context = &*self.context;
        context.project(ctx, actor_id, project_id, Role::Admin).await?;
        if let Err(problems) = parse_definition(text, FactoryGoal::Product) {
            return Err(base::Error::new(DraftRejected { problems }));
        }
        if is_secret_shaped(&text.well_formed()) {
            let problems = vec![SECRET_DRAFT_PROBLEM.to_owned()];
            return Err(base::Error::new(DraftRejected { problems }));
        }
        let id = &factory_draft_id(project_id);
        let digest = &hash_text(text);
        let held = stored::<FactoryDraft>(ctx, &*context.store, id).await?;
        if let Some(held) = held.filter(|held| held.value.revision == revision && held.value.digest == *digest) {
            return Ok(held);
        }
        let saved = context.write(ctx, actor_id, project_id, "factory_draft.saved", id, |ctx| async move {
            let ctx = &ctx;
            let store = &*context.store;
            context.project(ctx, actor_id, project_id, Role::Admin).await?;
            ensure_no_project_secret(ctx, store, project_id, &text.into()).await?;
            let current = stored::<FactoryDraft>(ctx, store, id).await?;
            let current_revision = current.as_ref().map_or(0.0, |current| current.value.revision);
            ensure(current_revision == revision, Code::Conflict)?;
            let record: Object = match &current {
                Some(current) => current.object().clone(),
                None => context.entity(project_id, id).object(),
            };
            let record = record
                .with("text", text)
                .with("digest", digest)
                .with("submittedBy", actor_id)
                .with("updatedAt", context.now());
            put::<FactoryDraft>(ctx, store, record, revision).await
        });
        saved.await
    }
}
