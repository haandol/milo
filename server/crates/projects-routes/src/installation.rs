use base::Result;
use ctx::Ctx;
use httpapp::{Request, Response};
use jsjson::{Object, Value, obj};
use ports::{Runner, ToolReadiness, Unsupported};
use routes::{Api, id};

/// The settings of the installation, for any signed-in user. The status of its tools is the one the runtime's probes last
/// recorded, so reading it starts no runtime session and calls no model.
pub(crate) async fn settings(api: &Api, ctx: &Ctx, request: &Request, _: &mut Response) -> Result<Object> {
    api.actor(ctx, request).await?;
    let context = api.context();
    let (tools, checked_at) = recorded_tools(ctx, context.runner.as_deref()).await?;
    Ok(obj! { "origins" => context.origins.clone(), "tools" => tools, "toolsCheckedAt" => checked_at })
}

/// The status of the runtime's tools and when it was checked: null both while none was recorded for the current image or
/// the runner records none. Without a runner nothing is ready, and nothing was checked.
async fn recorded_tools(ctx: &Ctx, runner: Option<&dyn Runner>) -> Result<(Value, Value)> {
    let Some(runner) = runner else { return Ok((tools(&ToolReadiness::default()), Value::Null)) };
    let recorded = match runner.recorded_readiness(ctx).await {
        Err(error) if error.has::<Unsupported>() => None,
        recorded => recorded?,
    };
    Ok(match recorded {
        Some(checked) => (tools(&checked.readiness), checked.observed_at.into()),
        None => (Value::Null, Value::Null),
    })
}

fn tools(readiness: &ToolReadiness) -> Value {
    let version = |version: &Option<String>| Value::or_null(version.as_ref());
    let tools = obj! {
        "runtime" => readiness.runtime,
        "codex" => version(&readiness.codex),
        "adrWriter" => version(&readiness.adr_writer),
        "ontologyWriter" => version(&readiness.ontology_writer),
        "modelConfigured" => readiness.model_configured,
    };
    tools.into()
}

pub(crate) async fn enable_agent(api: &Api, ctx: &Ctx, request: &Request, _: &mut Response) -> Result<Object> {
    let operator = api.actor(ctx, request).await?;
    let user = api.services.projects.agent_enabled(ctx, &operator, id(request), &request.json_body()?).await?;
    Ok(obj! { "user" => user.raw() })
}
