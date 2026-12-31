//! What a run shows of the app it changed, for the members of its project: screens of its preview, and the report and
//! captures of its UI test. They leave Milo no other way.

use base::Result;
use cstore::Role;
use ctx::Ctx;
use domain::{Code, ensure};
use httpapp::{Request, Response};
use jsjson::{Object, Value, obj};
use platform::Context;
use records::{object, stored_object};
use routes::{Api, id, project_id};
use store::Kind;

/// The run with the id; one of another project is `not_found`.
pub(crate) async fn project_run(ctx: &Ctx, context: &Context, project_id: &str, id: &str) -> Result<Object> {
    let run = object(&context.store.require(ctx, Kind::Runs, id).await?)?;
    ensure(run.text("projectId") == project_id, Code::NotFound)?;
    Ok(run)
}

/// The run the path names, for a member of its project.
async fn member_run(api: &Api, ctx: &Ctx, request: &Request) -> Result<Object> {
    let actor = api.actor(ctx, request).await?;
    let (context, project_id) = (api.context(), project_id(request));
    context.project(ctx, &actor.id, project_id, Role::Viewer).await?;
    project_run(ctx, context, project_id, id(request)).await
}

/// The record of the kind with the id when it was made for this run.
async fn made_for(ctx: &Ctx, context: &Context, run: &Object, kind: Kind, id: &str) -> Result<Option<Object>> {
    let record = stored_object(ctx, &*context.store, kind, id).await?;
    Ok(record.filter(|record| record.text("runId") == run.text("id")))
}

/// The preview screens of the run's latest round, each with its image; null for one that is no longer kept.
pub(crate) async fn screens(api: &Api, ctx: &Ctx, request: &Request, _: &mut Response) -> Result<Object> {
    let run = member_run(api, ctx, request).await?;
    let mut screens = Vec::new();
    for screen in run.array("screens").unwrap_or_default().iter().filter_map(Value::as_object) {
        let image = match screen.text("screenId") {
            id if id.is_empty() => None,
            id => made_for(ctx, api.context(), &run, Kind::Screens, &id).await?.and_then(image_of),
        };
        screens.push(screen.clone().with("png", Value::or_null(image)));
    }
    Ok(obj! { "screens" => screens })
}

fn image_of(mut screen: Object) -> Option<Value> {
    screen.delete("png")
}

/// The UI test report of the run's latest evaluation, with its steps and the ids of its captures but no image; null when
/// the run shows none or the record is another evaluation's.
pub(crate) async fn ui_test_report(api: &Api, ctx: &Ctx, request: &Request, _: &mut Response) -> Result<Object> {
    let run = member_run(api, ctx, request).await?;
    let report = match run.object("uiTestReport") {
        Some(summary) => {
            let id = summary.text("reportId");
            let report = made_for(ctx, api.context(), &run, Kind::UiTestReports, &id).await?;
            report.filter(|report| report.number("round") == summary.number("round"))
        }
        None => None,
    };
    Ok(obj! { "report" => Value::or_null(report) })
}

/// One capture of the run's UI test with its image, null when the screen is no such capture.
pub(crate) async fn ui_test_screen(api: &Api, ctx: &Ctx, request: &Request, _: &mut Response) -> Result<Object> {
    let run = member_run(api, ctx, request).await?;
    let id = request.param("screenId").unwrap_or_default();
    let screen = made_for(ctx, api.context(), &run, Kind::Screens, id).await?;
    let image = screen.filter(|screen| screen.truthy("uiReportId")).and_then(image_of);
    Ok(obj! { "screenId" => id, "png" => Value::or_null(image) })
}
