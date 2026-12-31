//! A request's analysis as it will be once a bundle is activated.

use base::Result;
use ctx::Ctx;
use domain::{Code, ensure};
use factory_loop_domain::ANALYSIS_PROSE;
use jsjson::{Object, Value};
use platform::{StateStore, redact_prose};
use records::object;
use store::Kind;

/// What the preview is made of.
pub struct Preview<'a> {
    /// The request's current analysis; None for a bundle without a request or for a request without one.
    pub analysis: Option<&'a Object>,
    /// What the owner states instead of it, member by member.
    pub supplied: Option<&'a Object>,
    /// The business model the bundle adopts.
    pub model_id: Option<&'a str>,
}

/// The analysis the bundle gives its request; None when the request has none. It becomes the request's analysis once the
/// bundle is activated, and the input of the work after it.
pub async fn analysis_preview(
    ctx: &Ctx,
    store: &dyn StateStore,
    project_id: &str,
    preview: Preview<'_>,
) -> Result<Option<Object>> {
    let Preview { analysis, supplied, model_id } = preview;
    ensure(supplied.is_none() || analysis.is_some(), Code::NotReady)?;
    let Some(mut analysis) = analysis.cloned() else { return Ok(None) };
    if let Some(supplied) = supplied {
        let supplied = redact_prose(ctx, store, project_id, supplied.into(), &ANALYSIS_PROSE).await?;
        if let Value::Object(supplied) = supplied {
            analysis.extend(supplied);
        }
    }
    if let (Some(scope), Some(model_id)) = (analysis.object_mut("workScope"), model_id) {
        let model = object(&store.require(ctx, Kind::Ontologies, model_id).await?)?;
        let business_model = model.object("businessModel").ok_or(Code::NotReady)?;
        if supplied.is_none() {
            restate(scope, &model, business_model).ok_or(Code::NotReady)?;
        }
        // The activation makes the model's next revision.
        let revision = model.number("revision").unwrap_or_default() + 1.0;
        analysis.set("ontologyId", model.member("id")).set("ontologyRevision", revision);
    }
    Ok(Some(analysis))
}

/// Restates the scope's meaning as the model has it: each of its contexts, rules, steps and handoffs, the terms of its
/// contexts, and what each work unit answers for. None when the model lacks one of the scope's elements.
fn restate(scope: &mut Object, model: &Object, business_model: &Object) -> Option<()> {
    for member in ["contexts", "rules", "steps", "handoffs"] {
        let restated = |stated: &Object| {
            objects(business_model.member(member)).find(|element| element.member("id") == stated.member("id"))
        };
        let restated: Option<Vec<Object>> =
            objects(scope.member(member)).map(|stated| restated(stated).cloned()).collect();
        scope.set(member, restated?);
    }
    let contexts: Vec<Object> = objects(scope.member("contexts")).cloned().collect();
    let context_of =
        |item: &Object| contexts.iter().find(|context| context.member("id") == item.member("contextId"));
    let concepts = objects(model.member("concepts")).filter(|concept| context_of(concept).is_some());
    scope.set("concepts", concepts.collect::<Value>());
    let units = scope.get_mut("workUnits").and_then(Value::as_array_mut);
    for unit in units.into_iter().flatten().filter_map(Value::as_object_mut) {
        if let Some(context) = context_of(unit) {
            unit.set("responsibility", context.member("responsibility"));
        }
    }
    Some(())
}

/// The objects of a JSON list; none for a value that is no list.
fn objects(list: &Value) -> impl Iterator<Item = &Object> {
    list.as_array().unwrap_or_default().iter().filter_map(Value::as_object)
}
