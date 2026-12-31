//! What every profile candidate has to satisfy, whoever makes it.

use std::error::Error;
use std::fmt;

use base::Result;
use ctx::Ctx;
use domain::{Code, Failure, ensure};
use jsjson::Object;
use liquid::template_problem;
use platform::{Context, ensure_no_project_secret};
use profile_domain::is_secret_shaped;

/// The members a stored profile has of its own, which a new candidate gets anew.
const RECORD_MEMBERS: [&str; 8] =
    ["id", "projectId", "revision", "createdAt", "updatedAt", "validated", "compatible", "evolutionId"];

/// A stored profile's content in its key order, without the members a new candidate gets of its own: identity,
/// revision, times, validation and the evolution that produced it.
pub fn profile_content(profile: &Object) -> Object {
    let mut content = profile.clone();
    for member in RECORD_MEMBERS {
        content.delete(member);
    }
    content
}

/// Why a profile that references extensions is refused: this installation has no path to register an extension and check
/// it, so a reference could only ever name an extension's own claim.
pub const EXTENSIONS_REFUSED_REASON: &str =
    "이 설치에는 확장을 등록하는 경로가 없어 확장을 참조하는 프로파일을 받지 않습니다.";

/// The refusal of a profile, candidate or activation that references extensions: a `not_ready` failure whose text people
/// read, the same one a repository definition's record shows, so every path names the reference as the reason.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ExtensionsRefused;

impl fmt::Display for ExtensionsRefused {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(EXTENSIONS_REFUSED_REASON)
    }
}

impl Error for ExtensionsRefused {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        static CAUSE: Failure = Failure { code: Code::NotReady };
        Some(&CAUSE)
    }
}

/// Refuses a profile, candidate or activation that references extensions: until a registration path exists, no extension
/// can be checked, so none is used.
pub fn ensure_no_extensions(extensions: &[String]) -> Result<()> {
    if extensions.is_empty() { Ok(()) } else { Err(base::Error::new(ExtensionsRefused)) }
}

/// The content check every profile candidate passes wherever it is made (an administrator's revision, a repository
/// definition, a review or improvement bundle): it holds no secret-shaped text and none of the project's stored secrets,
/// and instructions it treats as a template parse as one. Anything else is `invalid_input`.
pub async fn ensure_candidate_content(
    ctx: &Ctx,
    context: &Context,
    project_id: &str,
    candidate: &Object,
) -> Result<()> {
    ensure(!is_secret_shaped(&candidate.to_json()), Code::InvalidInput)?;
    ensure_no_project_secret(ctx, &*context.store, project_id, &candidate.into()).await?;
    let instructions = candidate.string("harnessInstructions").filter(|_| candidate.truthy("instructionsTemplate"));
    ensure(instructions.and_then(template_problem).is_none(), Code::InvalidInput)
}
