//! How a deployment names what is declared after the components that use it: the Code Runtime, a management screen's
//! address and its sign-in client.

use std::sync::LazyLock;

use async_trait::async_trait;
use aws_sdk_ssm::Client;
use awsconf::SdkConfig;
use base::{Error, Result};
use ctx::Ctx;
use domain::{Code, ensure};
use regex::Regex;

static RECORD_NAME: LazyLock<Regex> = LazyLock::new(|| js::ascii_pattern(r"^(?:/[A-Za-z0-9_.-]+)+$"));

static RUNTIME_ARN: LazyLock<Regex> = LazyLock::new(|| {
    js::ascii_pattern(r"^arn:aws(?:-cn|-us-gov)?:bedrock-agentcore:([a-z0-9-]+):[0-9]{12}:runtime/[A-Za-z0-9_-]+$")
});

/// The Region of a Code Runtime's ARN, None when the ARN names no runtime.
pub fn runtime_region(arn: &str) -> Option<&str> {
    RUNTIME_ARN.captures(arn)?.get(1).map(|region| region.as_str())
}

/// Reads the records a deployment leaves for the components it starts.
#[async_trait]
pub trait RecordReader: Send + Sync {
    /// The value of a record, None when it holds none.
    async fn read(&self, ctx: &Ctx, name: &str) -> Result<Option<String>>;
}

/// The deployment's records in Systems Manager Parameter Store; a read is tried three times.
pub struct ParameterReader(Client);

impl ParameterReader {
    pub fn new(config: &SdkConfig) -> ParameterReader {
        ParameterReader(Client::new(&awsconf::with_attempts(config, 3)))
    }
}

#[async_trait]
impl RecordReader for ParameterReader {
    async fn read(&self, ctx: &Ctx, name: &str) -> Result<Option<String>> {
        let answer = ctx.run(self.0.get_parameter().name(name).send()).await?.map_err(Error::new)?;
        Ok(answer.parameter.and_then(|parameter| parameter.value))
    }
}

/// What gives a component its settings: the value of a name, None when it is not set.
type Lookup<'a> = &'a (dyn Fn(&str) -> Option<String> + Sync);

/// The Code Runtime's ARN as the deployment gives it: `MILO_RUNTIME_ARN` itself, or `MILO_RUNTIME_ARN_PARAMETER` naming
/// the record of it, which is read once. The control steps read the record when they start, so that a release never makes
/// their update wait for the Code Runtime's.
///
/// Exactly one of the two is set, an empty one counting as not set, and the value names a runtime in `region`. Anything
/// else, a failed read too, is `not_ready`, and what the provider said stays out of it.
pub async fn code_runtime_arn(
    ctx: &Ctx,
    lookup: Lookup<'_>,
    region: &str,
    records: &dyn RecordReader,
) -> Result<String> {
    let setting = |name| lookup(name).filter(|value| !value.is_empty());
    let arn = match (setting("MILO_RUNTIME_ARN"), setting("MILO_RUNTIME_ARN_PARAMETER")) {
        (Some(arn), None) => arn,
        (None, Some(record)) => read(ctx, records, &record).await?,
        _ => return Err(Code::NotReady.error()),
    };
    ensure(runtime_region(&arn) == Some(region), Code::NotReady)?;
    Ok(arn)
}

/// The setting `name` as the deployment gives it: `name` itself, or `name` with `_PARAMETER` naming the record of it,
/// which is read once; None when neither is set. The API reads a management screen's address and sign-in client so,
/// because the screen's distribution and that client are declared after the API.
///
/// Both being set, a record name that is no absolute path, a failed read and an empty record are `not_ready`, and what
/// the provider said stays out of it. A setting that is set to nothing counts as set.
pub async fn recorded_setting(
    ctx: &Ctx,
    lookup: Lookup<'_>,
    name: &str,
    records: &dyn RecordReader,
) -> Result<Option<String>> {
    match (lookup(name), lookup(&format!("{name}_PARAMETER"))) {
        (direct, None) => Ok(direct),
        (None, Some(record)) => read(ctx, records, &record).await.map(Some),
        (Some(_), Some(_)) => Err(Code::NotReady.error()),
    }
}

/// What a record holds, which is never nothing.
async fn read(ctx: &Ctx, records: &dyn RecordReader, name: &str) -> Result<String> {
    ensure(RECORD_NAME.is_match(name), Code::NotReady)?;
    match records.read(ctx, name).await {
        Ok(Some(value)) if !value.is_empty() => Ok(value),
        _ => Err(Code::NotReady.error()),
    }
}
