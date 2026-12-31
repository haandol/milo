//! The operational settings applied to a project's work now.

use std::collections::HashMap;

use base::Result;
use cstore::FactoryDefinitionRecord;
use ctx::Ctx;
use factory::{EffectiveOperations, effective_operations};
use jsjson::Raw;
use platform::Context;
use profile::{factory_definition_record_id, factory_loop_record_id};
use records::Entry;
use store::Kind;

/// A project's operational settings: the values its factory definition last applied, or the installation defaults, always
/// within the installation's concurrency.
pub async fn project_operations(ctx: &Ctx, context: &Context, project_id: &str) -> Result<EffectiveOperations> {
    recorded_operations(ctx, context, &factory_definition_record_id(project_id)).await
}

/// The [`project_operations`] of each of the projects, by project, read at once.
pub async fn projects_operations(
    ctx: &Ctx,
    context: &Context,
    project_ids: &[String],
) -> Result<HashMap<String, EffectiveOperations>> {
    let record_ids: Vec<String> = project_ids.iter().map(|id| factory_definition_record_id(id)).collect();
    let records = context.store.get_many(ctx, Kind::FactoryDefinitions, record_ids.clone()).await?;
    let by_project = project_ids.iter().zip(&record_ids);
    by_project
        .map(|(project_id, record_id)| {
            Ok((project_id.clone(), effective(context, records.get(record_id).cloned())?))
        })
        .collect()
}

/// The operational settings of the project's factory loop: the Codex time limits its definition last applied, or the
/// installation defaults. It has no polling or concurrency setting of its own.
pub async fn factory_loop_operations(
    ctx: &Ctx,
    context: &Context,
    project_id: &str,
) -> Result<EffectiveOperations> {
    recorded_operations(ctx, context, &factory_loop_record_id(project_id)).await
}

async fn recorded_operations(ctx: &Ctx, context: &Context, record_id: &str) -> Result<EffectiveOperations> {
    effective(context, context.store.get(ctx, Kind::FactoryDefinitions, record_id).await?)
}

fn effective(context: &Context, record: Option<Raw>) -> Result<EffectiveOperations> {
    let record = record.map(Entry::<FactoryDefinitionRecord>::read).transpose()?;
    let operations = record.as_ref().and_then(|record| record.value.operations.get());
    Ok(effective_operations(operations, context.concurrency as f64))
}
