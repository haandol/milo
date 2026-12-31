use base::Result;
use cstore::{Run, RunScreenStatus, Screen};
use ctx::Ctx;
use js::prefix_utf16;
use jsjson::{JsStr, Object, Value, obj};
use platform::Context;
use records::{put, stored};

use crate::values::{derived_id, is_text};

/// How many captured preview screens a round keeps.
const SCREENS_MAX: usize = 10;
/// The longest reason of a failed capture, in UTF-16 code units.
const REASON_MAX: usize = 200;
const NOT_CAPTURED: &str = "The route could not be captured.";

/// Keeps each captured preview screen of a round as a record of its own and answers what the run carries of all of them:
/// the route, the side and what became of the capture. A round recorded again replaces its screens. The writes are the
/// caller's transaction's.
pub(crate) async fn keep_screens(
    ctx: &Ctx,
    context: &Context,
    run: &Run,
    round: usize,
    captures: &[Value],
) -> Result<Vec<Object>> {
    let mut kept = Vec::new();
    for capture in captures.iter().take(SCREENS_MAX) {
        let is_captured = is_text(capture.member("status"), RunScreenStatus::Captured.as_str())
            && capture.member("png").truthy()
            && capture.member("digest").truthy();
        let (screen_id, status, reason) = if is_captured {
            let id = keep_screen(ctx, context, run, round, capture).await?;
            (Some(id), RunScreenStatus::Captured, None)
        } else {
            let reason = capture.member("reason").as_js().unwrap_or(JsStr::new(NOT_CAPTURED));
            (None, RunScreenStatus::Failed, Some(prefix_utf16(reason, REASON_MAX)))
        };
        kept.push(obj! {
            "screenId" => Value::or_null(screen_id),
            "route" => capture.member("route"),
            "side" => capture.member("side"),
            "status" => status.as_str(),
            "reason" => Value::or_null(reason),
        });
    }
    Ok(kept)
}

async fn keep_screen(ctx: &Ctx, context: &Context, run: &Run, round: usize, capture: &Value) -> Result<String> {
    let (side, route) = (capture.member("side"), capture.member("route"));
    let id = derived_id(obj! { "screen" => &run.id, "round" => round, "side" => side, "route" => route });
    let screen = context
        .entity(&run.project_id, &id)
        .object()
        .with("runId", &run.id)
        .with("round", round)
        .with("route", route)
        .with("side", side)
        .with("digest", capture.member("digest"))
        .with("png", capture.member("png"));
    put_screen(ctx, context, &id, screen).await?;
    Ok(id)
}

/// Stores a screen record in place of an earlier one with its id.
pub(crate) async fn put_screen(ctx: &Ctx, context: &Context, id: &str, screen: Object) -> Result<()> {
    let store = &*context.store;
    let earlier = stored::<Screen>(ctx, store, id).await?;
    let expected = earlier.map_or(0.0, |earlier| earlier.value.revision);
    put::<Screen>(ctx, store, screen, expected).await.map(drop)
}
