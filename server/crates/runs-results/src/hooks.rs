//! The workspace hooks of a round, read from the result its worker returned as JSON.

use base::Result;
use cruntime::{HookResult, HookResultHook, HookResultStatus};
use cstore::Run;
use ctx::Ctx;
use futures::future::BoxFuture;
use jsjson::Value;
use platform::StateStore;
use pull_tasks::{MAX_REPORTED_HOOKS, StoredHook};

use crate::values::{items, text};

/// The workspace hooks a result reports, as its round keeps them: at most [`MAX_REPORTED_HOOKS`] are read, and one whose
/// members are not of the reported types is not kept. Empty when none is kept, and the round then has no `hooks`.
pub async fn reported_hooks(
    ctx: &Ctx,
    store: &dyn StateStore,
    run: &Run,
    reported: &Value,
) -> Result<Vec<StoredHook>> {
    let mut kept = Vec::new();
    for hook in items(reported).iter().take(MAX_REPORTED_HOOKS).filter_map(hook_result) {
        kept.extend(StoredHook::of(ctx, store, &run.project_id, &hook).await?);
    }
    Ok(kept)
}

/// What a project keeps of one reported preparation step, as a baseline's verification asks it
/// (see [`KeepHook`](profile::KeepHook)).
pub(crate) fn kept_step<'a>(
    ctx: &'a Ctx,
    store: &'a dyn StateStore,
    project_id: &'a str,
    step: &'a HookResult,
) -> BoxFuture<'a, Result<Option<cstore::HookResult>>> {
    Box::pin(async move { Ok(StoredHook::of(ctx, store, project_id, step).await?.map(Into::into)) })
}

/// A reported hook: a hook, status and output that are strings, the first two known ones, and a finite duration that is
/// not negative, rounded to whole milliseconds; None for anything else.
fn hook_result(value: &Value) -> Option<HookResult> {
    let hook = HookResultHook::parse(&text(value.member("hook")))?;
    let status = HookResultStatus::parse(&text(value.member("status")))?;
    value.member("output").as_js()?;
    let duration = value.member("durationMs").as_number().filter(|ms| ms.is_finite() && *ms >= 0.0)?;
    Some(HookResult {
        output: text(value.member("output")),
        duration_ms: (duration + 0.5).floor() as i64,
        not_run: value.member("notRun").as_bool(),
        ..HookResult::new(hook, status)
    })
}
