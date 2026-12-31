//! The bucket and what the API keeps in it.

use std::sync::{Arc, LazyLock};
use std::time::Duration;

use async_trait::async_trait;
use aws_sdk_s3::Client;
use aws_sdk_s3::config::Builder;
use aws_sdk_s3::config::http::HttpResponse;
use aws_sdk_s3::error::{ProvideErrorMetadata, SdkError};
use aws_sdk_s3::types::{BucketVersioningStatus, VersioningConfiguration};
use awsconf::SdkConfig;
use base::{Error, Result};
use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use bytes::{Bytes, BytesMut};
use cruntime::{INPUT_MAX_BYTES, OUTPUT_MAX_BYTES, RuntimeStartInput, RuntimeStartOutput};
use ctx::{Canceled, Ctx, DeadlineExceeded};
use domain::{Code, ensure, fail};
use regex::Regex;
use rt_grants::ObjectKind;
use sha2::{Digest, Sha256};
use store::{BodyBlob, CanonicalBlobs};

use crate::grants::{Grantor, expiry};

/// How long a job's input and output grants hold.
pub const GRANT_LIFETIME: Duration = Duration::from_secs(9 * 60 * 60);

/// Bounds one write, and one read with both of its attempts.
const OBJECT_TIMEOUT: Duration = Duration::from_secs(30);

/// The largest canonical body the bucket keeps.
const CANONICAL_MAX_BYTES: usize = 64 * 1024 * 1024;

static BUCKET_NAME: LazyLock<Regex> = LazyLock::new(|| js::ascii_pattern(r"^[a-z0-9][a-z0-9.-]{1,61}[a-z0-9]$"));
static CANONICAL_KEY: LazyLock<Regex> = LazyLock::new(|| js::ascii_pattern(r"^canonical/[a-f0-9]{64}\.json$"));
static RESULT_KEY: LazyLock<Regex> = LazyLock::new(|| js::ascii_pattern(r"^jobs/[A-Za-z0-9_-]+/output\.json$"));

/// Where the bucket is reached.
#[derive(Clone)]
pub struct Options {
    /// The S3-compatible endpoint the API reaches the bucket at, such as the development object store; None is AWS S3 in
    /// the configuration's Region.
    pub endpoint: Option<String>,
    /// Where the runtime reaches the bucket when that is not `endpoint`: grants are signed for it.
    pub grant_endpoint: Option<String>,
    /// Names the bucket in the path instead of the host, as an S3-compatible endpoint needs.
    pub path_style: bool,
    /// The clock that dates each grant when it is signed, in milliseconds since the epoch.
    pub now: Arc<dyn Fn() -> i64 + Send + Sync>,
}

impl Default for Options {
    fn default() -> Options {
        Options { endpoint: None, grant_endpoint: None, path_style: false, now: Arc::new(base::system_now) }
    }
}

/// The bucket. Canonical data never becomes a grant: a grant names only one job's input object at one version, or that
/// job's output key. Each call makes a single attempt; a read that a lost connection interrupted is made once more
/// within the same time, and a conditional write is never sent again.
pub struct Artifacts {
    bucket: String,
    endpoint: Option<String>,
    client: Client,
    grants: Grantor,
    now: Arc<dyn Fn() -> i64 + Send + Sync>,
}

/// A job's stored input and the grants a runtime start carries for it.
#[derive(Clone)]
pub struct Prepared {
    pub input: RuntimeStartInput,
    pub output: RuntimeStartOutput,
    pub input_key: String,
    pub output_key: String,
    pub input_version: String,
}

struct Object {
    body: Bytes,
    version: Option<String>,
}

/// A call to the bucket that failed.
struct Failed {
    /// What the service answered; None when it answered nothing.
    code: Option<String>,
    /// Whether a lost connection ended the call after the service can have received it.
    interrupted: bool,
    error: Error,
}

impl From<Error> for Failed {
    fn from(error: Error) -> Failed {
        Failed { code: None, interrupted: false, error }
    }
}

impl Failed {
    /// Whether the answer to a conditional write leaves open what is there: an object that existed before, a write at the
    /// same time, or no answer.
    fn is_uncertain(&self) -> bool {
        let is_open = matches!(
            self.code.as_deref(),
            Some("PreconditionFailed" | "ConditionalRequestConflict" | "RequestTimeout")
        );
        is_open || self.interrupted || self.error.has::<DeadlineExceeded>() || self.error.has::<Canceled>()
    }
}

/// Waits for one call to the bucket.
async fn call<T, E>(
    ctx: &Ctx,
    sent: impl Future<Output = Result<T, SdkError<E, HttpResponse>>>,
) -> Result<T, Failed>
where
    SdkError<E, HttpResponse>: ProvideErrorMetadata + std::error::Error + Send + Sync + 'static,
{
    ctx.run(sent).await?.map_err(|error| {
        let code = error.code().or_else(|| stated_by_status(error.raw_response()?)).map(str::to_owned);
        let broke_off = matches!(error, SdkError::ResponseError(_));
        let error = Error::new(error);
        let is_lost = broke_off || error.find().is_some_and(httpc::Error::may_have_arrived);
        Failed { code, interrupted: is_lost, error }
    })
}

/// What the status of a refusal says that states no code. Only an empty 404 says that there is no such object: one with
/// something else in it can be the page of another server.
fn stated_by_status(answer: &HttpResponse) -> Option<&'static str> {
    match answer.status().as_u16() {
        404 if answer.body().bytes().is_some_and(<[u8]>::is_empty) => Some("NotFound"),
        408 => Some("RequestTimeout"),
        412 => Some("PreconditionFailed"),
        _ => None,
    }
}

/// The endpoint with a slash at its end: the SDK puts the bucket's name right behind the endpoint's path.
fn with_slash(endpoint: &str) -> String {
    format!("{}/", endpoint.trim_end_matches('/'))
}

impl Artifacts {
    /// The bucket, reached with the configuration's credentials and Region. A name that S3 does not accept is `not_ready`.
    pub fn new(bucket: &str, config: &SdkConfig, options: Options) -> Result<Artifacts> {
        ensure(BUCKET_NAME.is_match(bucket), Code::NotReady)?;
        let Options { endpoint, grant_endpoint, path_style, now } = options;
        let mut client = Builder::from(&awsconf::with_attempts(config, 1)).force_path_style(path_style);
        if let Some(endpoint) = &endpoint {
            client = client.endpoint_url(with_slash(endpoint));
        }
        let grant_endpoint = grant_endpoint.as_deref().or(endpoint.as_deref()).map(with_slash);
        let grants = Grantor::new(bucket, config, grant_endpoint.as_deref(), path_style)?;
        Ok(Artifacts {
            bucket: bucket.to_owned(),
            endpoint,
            client: Client::from_conf(client.build()),
            grants,
            now,
        })
    }

    /// The bucket's name.
    pub fn bucket(&self) -> &str {
        &self.bucket
    }

    /// The latest version of an object of at most `maximum` bytes; a larger one is `provider_unavailable`.
    async fn object(&self, ctx: &Ctx, key: &str, maximum: usize) -> Result<Object, Failed> {
        let ctx = &ctx.with_timeout(OBJECT_TIMEOUT);
        match self.read_object(ctx, key, maximum).await {
            Err(failed) if failed.interrupted && !ctx.is_ended() => self.read_object(ctx, key, maximum).await,
            read => read,
        }
    }

    async fn read_object(&self, ctx: &Ctx, key: &str, maximum: usize) -> Result<Object, Failed> {
        let request = self.client.get_object().bucket(&self.bucket).key(key);
        let mut answer = call(ctx, request.send()).await?;
        let stated = answer.content_length.and_then(|length| usize::try_from(length).ok());
        ensure(stated.is_none_or(|length| length <= maximum), Code::ProviderUnavailable)?;
        let mut body = BytesMut::new();
        while let Some(chunk) = ctx.run(answer.body.next()).await? {
            let chunk = chunk.map_err(|error| Failed { code: None, interrupted: true, error: error.into() })?;
            ensure(chunk.len() <= maximum - body.len(), Code::ProviderUnavailable)?;
            body.extend_from_slice(&chunk);
        }
        Ok(Object { body: body.freeze(), version: answer.version_id })
    }

    /// Writes `body` at `key` unless an object is already there, and answers the version that holds `body`. A write whose
    /// outcome is uncertain is never sent again: what a read finds there settles it, and other bytes are a `conflict`.
    async fn write_once(&self, ctx: &Ctx, key: &str, body: &Bytes) -> Result<Option<String>> {
        let request = self
            .client
            .put_object()
            .bucket(&self.bucket)
            .key(key)
            .body(body.clone().into())
            .content_type("application/json")
            .if_none_match("*")
            .checksum_sha256(STANDARD.encode(Sha256::digest(body)));
        let failed = match call(&ctx.with_timeout(OBJECT_TIMEOUT), request.send()).await {
            Ok(written) => return Ok(written.version_id),
            Err(failed) => failed,
        };
        if !failed.is_uncertain() {
            return Err(failed.error);
        }
        let Ok(existing) = self.object(ctx, key, CANONICAL_MAX_BYTES).await else { return Err(failed.error) };
        ensure(existing.body == *body, Code::Conflict)?;
        Ok(existing.version)
    }

    /// Stores a job's input, its JSON text, once at the job's input key, and grants the runtime a presigned GET of exactly
    /// that version and a presigned POST of the job's output key with a JSON body of at least one byte and at most what
    /// the runtime contract allows. Each grant holds for [`GRANT_LIFETIME`] from the second it is signed in.
    ///
    /// An input beyond the contract's size is `not_ready`, and so is a bucket that keeps no versions. Preparing the same
    /// job with another input is a `conflict`.
    pub async fn prepare(&self, ctx: &Ctx, work_id: &str, input: Bytes) -> Result<Prepared> {
        ensure(input.len() <= INPUT_MAX_BYTES, Code::NotReady)?;
        let input_key = rt_grants::key(work_id, ObjectKind::Input)?;
        let output_key = rt_grants::key(work_id, ObjectKind::Output)?;
        let version = self.write_once(ctx, &input_key, &input).await?;
        let input_version =
            version.filter(|version| !version.is_empty() && version != "null").ok_or(Code::NotReady)?;
        let signer = self.grants.signer(ctx).await?;
        let read_at = (self.now)();
        Ok(Prepared {
            input: RuntimeStartInput {
                url: signer.read(&input_key, &input_version, read_at)?,
                sha256: hex::encode(Sha256::digest(&input)),
                bytes: input.len() as i64,
                expires_at: expiry(read_at),
            },
            output: signer.upload(&output_key, OUTPUT_MAX_BYTES, (self.now)()),
            input_key,
            output_key,
            input_version,
        })
    }

    /// Reads a job's output; None when there is none. A key of anything else is `invalid_input`. A refused read is told
    /// apart by listing exactly that key: None when the listing shows no such object, `provider_denied` when it does, and
    /// otherwise the listing's own failure. Any other failed read is `provider_unavailable`.
    pub async fn result(&self, ctx: &Ctx, key: &str) -> Result<Option<Bytes>> {
        ensure(RESULT_KEY.is_match(key), Code::InvalidInput)?;
        let failed = match self.object(ctx, key, OUTPUT_MAX_BYTES).await {
            Ok(object) => return Ok(Some(object.body)),
            Err(failed) => failed,
        };
        match failed.code.as_deref() {
            Some("NoSuchKey" | "NotFound") => Ok(None),
            Some("AccessDenied") => {
                ensure(!self.is_listed(ctx, key).await?, Code::ProviderDenied)?;
                Ok(None)
            }
            _ => fail(Code::ProviderUnavailable),
        }
    }

    /// Whether the bucket lists an object with exactly this key.
    async fn is_listed(&self, ctx: &Ctx, key: &str) -> Result<bool> {
        let request = self.client.list_objects_v2().bucket(&self.bucket).prefix(key).max_keys(1);
        let listed =
            call(&ctx.with_timeout(OBJECT_TIMEOUT), request.send()).await.map_err(|failed| failed.error)?;
        Ok(listed.contents().iter().any(|object| object.key() == Some(key)))
    }

    /// Creates the bucket, with versions, on an explicit development endpoint of plain HTTP (`not_ready` anywhere else); one
    /// that exists already is kept. An installation's bucket is made by its deployment, never here.
    pub async fn initialize_local(&self, ctx: &Ctx) -> Result<()> {
        let is_local = self
            .endpoint
            .as_ref()
            .is_some_and(|endpoint| uri::parse(endpoint).is_ok_and(|url| url.scheme() == "http"));
        ensure(is_local, Code::NotReady)?;
        match call(ctx, self.client.create_bucket().bucket(&self.bucket).send()).await {
            Err(Failed { code: Some(code), .. })
                if matches!(code.as_str(), "BucketAlreadyOwnedByYou" | "BucketAlreadyExists") => {}
            created => {
                created.map_err(|failed| failed.error)?;
            }
        }
        let versions = VersioningConfiguration::builder().status(BucketVersioningStatus::Enabled).build();
        let request = self.client.put_bucket_versioning().bucket(&self.bucket).versioning_configuration(versions);
        call(ctx, request.send()).await.map_err(|failed| failed.error)?;
        Ok(())
    }
}

/// A canonical body is kept under its digest, so writing the same body again answers the same reference.
#[async_trait]
impl CanonicalBlobs for Artifacts {
    /// A body beyond the size the bucket keeps is `not_ready`.
    async fn write(&self, ctx: &Ctx, body: Bytes) -> Result<BodyBlob> {
        ensure(body.len() <= CANONICAL_MAX_BYTES, Code::NotReady)?;
        let sha256 = hex::encode(Sha256::digest(&body));
        let key = format!("canonical/{sha256}.json");
        self.write_once(ctx, &key, &body).await?;
        Ok(BodyBlob { key, sha256, bytes: body.len() as u64 })
    }

    /// Verifies the size and digest of what it reads: a reference to anything else than a canonical body, and bytes that do
    /// not match it, are `not_ready`.
    async fn read(&self, ctx: &Ctx, reference: &BodyBlob) -> Result<Bytes> {
        let stated = usize::try_from(reference.bytes).ok().filter(|bytes| *bytes <= CANONICAL_MAX_BYTES);
        let stated = stated.filter(|_| CANONICAL_KEY.is_match(&reference.key)).ok_or(Code::NotReady)?;
        let body = self.object(ctx, &reference.key, stated).await.map_err(|failed| failed.error)?.body;
        let matches = body.len() == stated && hex::encode(Sha256::digest(&body)) == reference.sha256;
        ensure(matches, Code::NotReady)?;
        Ok(body)
    }
}
