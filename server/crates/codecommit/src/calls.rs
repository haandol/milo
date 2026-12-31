//! How a call to AWS is sent: its time limit, which calls are repeated, and the fixed category of its failure.

use std::time::Duration;

use aws_smithy_runtime_api::client::result::SdkError;
use awsconf::ProvideErrorMetadata;
use base::{Error, Result};
use connectors::providerhttp::bounded;
use connectors::source::{Authority, CommitLimitExceeded};
use ctx::Ctx;
use domain::Code;

/// The codes of a refused credential or permission.
const DENIED: &[&str] = &[
    "AccessDenied",
    "AccessDeniedException",
    "UnrecognizedClientException",
    "InvalidClientTokenId",
    "ExpiredToken",
    "ExpiredTokenException",
    "EncryptionKeyAccessDeniedException",
    "EncryptionKeyDisabledException",
];

/// The codes of a write the repository refused because what it was based on moved.
const CONFLICTING: &[&str] = &[
    "ParentCommitIdOutdatedException",
    "BranchNameExistsException",
    "TipOfSourceReferenceIsDifferentException",
    "PullRequestAlreadyClosedException",
    "ManualMergeRequiredException",
    "PullRequestApprovalRulesNotSatisfiedException",
    "IdempotencyParameterMismatchException",
    "NoChangeException",
];

/// The codes of a commit CodeCommit refused for its own limits. It was validated and rejected, so nothing was written:
/// the refusal is certain, unlike a lost or unexplained answer.
const PAST_LIMITS: &[&str] = &[
    "MaximumFileEntriesExceededException",
    "FileContentSizeLimitExceededException",
    "MaximumFileContentToLoadExceededException",
];

/// The codes of a throttled call. A read changes nothing, so it is sent again.
const THROTTLED: &[&str] = &["ThrottlingException", "TooManyRequestsException", "RequestLimitExceeded"];

/// How many times one read is sent at most.
const READ_ATTEMPTS: u32 = 4;

/// The longest first wait before a read is sent again; each further wait may be twice as long.
const READ_RETRY: Duration = Duration::from_millis(250);

/// A failed call: the error code the service answered. None when it answered none, did not answer in time or was not
/// reached. The service's text goes no further than this.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CallFailure(Option<String>);

impl CallFailure {
    pub fn is_one_of(&self, codes: &[&str]) -> bool {
        self.0.as_deref().is_some_and(|code| codes.contains(&code))
    }

    pub fn is_denied(&self) -> bool {
        self.is_one_of(DENIED)
    }

    /// The public failure of a read.
    pub fn of_read(&self) -> Error {
        if self.is_denied() { Code::ProviderDenied.error() } else { Code::ProviderUnavailable.error() }
    }

    /// The public failure of a write: unknown unless the service said that it refused it.
    fn of_write(&self) -> Error {
        if self.is_denied() {
            Code::ProviderDenied.error()
        } else if self.is_one_of(CONFLICTING) {
            Code::Conflict.error()
        } else if self.is_one_of(PAST_LIMITS) {
            CommitLimitExceeded.into()
        } else {
            Code::OutcomeUnknown.error()
        }
    }
}

/// Sends one call, which ends after the provider time limit or sooner when `ctx` ends.
pub async fn timed<T, E, R>(
    ctx: &Ctx,
    call: impl Future<Output = Result<T, SdkError<E, R>>>,
) -> Result<T, CallFailure>
where
    E: ProvideErrorMetadata,
{
    match bounded(ctx).run(call).await {
        Ok(Ok(answer)) => Ok(answer),
        Ok(Err(error)) => Err(CallFailure(error.code().map(str::to_owned))),
        Err(_) => Err(CallFailure(None)),
    }
}

/// Sends a read, each time with a time limit of its own. A throttled one is sent again after a random wait that may grow
/// with each attempt, so that reads made side by side do not come back together.
async fn repeated<T, E, R, F>(ctx: &Ctx, call: impl Fn() -> F) -> Result<T, CallFailure>
where
    E: ProvideErrorMetadata,
    F: Future<Output = Result<T, SdkError<E, R>>>,
{
    let mut longest = READ_RETRY;
    for _ in 1..READ_ATTEMPTS {
        match timed(ctx, call()).await {
            Err(failure) if failure.is_one_of(THROTTLED) => {}
            answer => return answer,
        }
        ctx.sleep(longest.mul_f64(fastrand::f64())).await.map_err(|_| CallFailure(None))?;
        longest *= 2;
    }
    timed(ctx, call()).await
}

/// Sends a read. A write never goes through here (see [`write()`]).
pub async fn read<T, E, R, F>(ctx: &Ctx, call: impl Fn() -> F) -> Result<T>
where
    E: ProvideErrorMetadata,
    F: Future<Output = Result<T, SdkError<E, R>>>,
{
    repeated(ctx, call).await.map_err(|failure| failure.of_read())
}

/// Sends a read of something that may not exist: None when the service answers one of the codes that say so.
pub async fn find<T, E, R, F>(ctx: &Ctx, missing: &[&str], call: impl Fn() -> F) -> Result<Option<T>>
where
    E: ProvideErrorMetadata,
    F: Future<Output = Result<T, SdkError<E, R>>>,
{
    match repeated(ctx, call).await {
        Ok(answer) => Ok(Some(answer)),
        Err(failure) if failure.is_one_of(missing) => Ok(None),
        Err(failure) => Err(failure.of_read()),
    }
}

/// Checks the authority right before the write is sent, and sends it exactly once.
pub async fn write<T, E, R>(
    ctx: &Ctx,
    authority: &dyn Authority,
    call: impl Future<Output = Result<T, SdkError<E, R>>>,
) -> Result<T>
where
    E: ProvideErrorMetadata,
{
    authority.check(ctx).await?;
    timed(ctx, call).await.map_err(|failure| failure.of_write())
}

/// Sends a call that cannot succeed, for it names a commit or pull request that does not exist or two references that
/// are the same. Its refusal shows whether the role may do such a thing, and nothing changes: false for a denial, true for
/// one of the `expected` refusals, and None for every other answer.
pub async fn authorized<T, E, R>(
    ctx: &Ctx,
    expected: &[&str],
    call: impl Future<Output = Result<T, SdkError<E, R>>>,
) -> Option<bool>
where
    E: ProvideErrorMetadata,
{
    match timed(ctx, call).await {
        Err(failure) if failure.is_denied() => Some(false),
        Err(failure) if failure.is_one_of(expected) => Some(true),
        _ => None,
    }
}
