//! How the Code Runtime is reached.

use std::sync::Arc;

use base::Result;
use ctx::Ctx;
use domain::Code;
use persistence::{Environment, Settings, local_secret};
use runtime_client::{AwsTransport, LocalTransport, RecordReader, Target, Transport, code_runtime_arn};

/// The image revision of a development host that states none.
const LOCAL_REVISION: &str = "0000000000000000000000000000000000000000";

/// The transport to the AgentCore runtime the deployment names, whose ARN `records` may hold; elsewhere to the development
/// host.
pub(crate) async fn transport(
    ctx: &Ctx,
    environment: &Environment,
    settings: &Settings,
    records: &dyn RecordReader,
) -> Result<Arc<dyn Transport>> {
    let Some(aws) = settings.aws() else {
        let token =
            local_secret(environment, "MILO_RUNTIME_CONTROL_TOKEN", "runtime-token", &settings.data_directory)?;
        let url = environment.or("MILO_RUNTIME_URL", "http://127.0.0.1:8086");
        let revision = environment.or("MILO_RUNTIME_REVISION", LOCAL_REVISION);
        return Ok(Arc::new(LocalTransport::new(url, &token, revision)?));
    };
    let lookup = |name: &str| environment.get(name).map(str::to_owned);
    let target = Target {
        arn: code_runtime_arn(ctx, &lookup, &settings.region, records).await?,
        qualifier: required(environment, "MILO_RUNTIME_QUALIFIER")?,
        revision: required(environment, "MILO_RUNTIME_REVISION")?,
    };
    Ok(Arc::new(AwsTransport::new(target, aws)?))
}

/// The variable's value; an absent or a blank one is `not_ready`.
fn required(environment: &Environment, name: &str) -> Result<String> {
    let value = environment.get(name).filter(|value| !value.trim().is_empty());
    Ok(value.ok_or(Code::NotReady)?.to_owned())
}
