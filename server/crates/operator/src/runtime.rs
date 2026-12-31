use std::io::Write;
use std::sync::Arc;

use base::{Result, bail, err};
use config::Options;
use ctx::Ctx;
use persistence::Environment;
use ports::{Runner, ToolReadiness};
use telemetry::Component;

/// Assembles the platform as the API does and asks its runner's probe once.
pub async fn probe(ctx: &Ctx, environment: &Environment) -> Result<ToolReadiness> {
    // The standard output is the report's.
    let output = Arc::new(|line: &str| eprint!("{line}"));
    let platform = config::load(ctx, environment, Options { output, ..Options::new(Component::Api) }).await;
    // The cause may hold a detail of the environment, which the API's log leaves out as well.
    let platform = platform.map_err(|_| err!("the platform could not be assembled from the API's settings"))?;
    let readiness = platform.runner.readiness(ctx).await;
    let _ = platform.close(ctx).await;
    readiness
}

/// Reports each tool's readiness, never why it is not ready, and fails when any is not.
pub fn check(readiness: &ToolReadiness, out: &mut impl Write) -> Result<()> {
    let ToolReadiness { runtime, codex, adr_writer, ontology_writer, model_configured } = readiness;
    let tools = [codex, adr_writer, ontology_writer];
    let [codex, adr_writer, ontology_writer] = tools.map(|version| version.as_deref().unwrap_or("unavailable"));
    writeln!(out, "Runtime: {runtime}")?;
    writeln!(out, "Codex: {codex}")?;
    writeln!(out, "ADR writer: {adr_writer}")?;
    writeln!(out, "Ontology writer: {ontology_writer}")?;
    writeln!(out, "Model configured: {model_configured}")?;
    if !runtime || !model_configured || tools.iter().any(|version| version.is_none()) {
        bail!("the Code Runtime is not ready");
    }
    Ok(())
}
