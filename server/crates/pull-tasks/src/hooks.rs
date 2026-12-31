use base::Result;
use cruntime::HookResult;
use cstore::{HookResultHook, HookResultStatus};
use ctx::Ctx;
use js::prefix_utf16;
use jsjson::{JsString, Object, Value, obj};
use platform::StateStore;

/// The longest hook output kept, in UTF-16 code units.
pub const HOOK_OUTPUT_MAX: usize = 4_000;

/// The most reported hooks of a round that are read: twice as many as there are hooks.
pub const MAX_REPORTED_HOOKS: usize = 2 * HookResultHook::ALL.len();

/// A workspace hook a round reported, or the installation of the declared tools before them, as a record keeps it.
#[derive(Clone, Debug, PartialEq)]
pub struct StoredHook {
    pub hook: HookResultHook,
    pub status: HookResultStatus,
    pub duration_ms: f64,
    /// Repository output, redacted against the project's secrets and then cut to [`HOOK_OUTPUT_MAX`], which can leave
    /// half a surrogate pair at its end.
    pub output: JsString,
    /// The round owed the hook and did not run it.
    pub not_run: bool,
}

impl StoredHook {
    /// What is kept of a reported hook; None for one the record contract does not know or with a negative duration.
    pub async fn of(
        ctx: &Ctx,
        store: &dyn StateStore,
        project_id: &str,
        reported: &HookResult,
    ) -> Result<Option<StoredHook>> {
        let hook = HookResultHook::parse(reported.hook.as_str());
        let status = HookResultStatus::parse(reported.status.as_str());
        let (Some(hook), Some(status), 0..) = (hook, status, reported.duration_ms) else { return Ok(None) };
        let output = store.redact(ctx, project_id, &reported.output).await?;
        Ok(Some(StoredHook {
            hook,
            status,
            duration_ms: reported.duration_ms as f64,
            output: prefix_utf16(output, HOOK_OUTPUT_MAX),
            not_run: reported.not_run == Some(true),
        }))
    }

    /// The hook as a record keeps it: hook, status, durationMs, output, and notRun when it was not run.
    pub fn record(&self) -> Object {
        let mut record = obj! {
            "hook" => self.hook.as_str(),
            "status" => self.status.as_str(),
            "durationMs" => self.duration_ms,
            "output" => &self.output,
        };
        if self.not_run {
            record.set("notRun", true);
        }
        record
    }
}

impl From<StoredHook> for cstore::HookResult {
    fn from(stored: StoredHook) -> cstore::HookResult {
        cstore::HookResult {
            duration_ms: stored.duration_ms,
            hook: stored.hook,
            not_run: stored.not_run.then_some(true),
            output: stored.output.well_formed().into_owned(),
            status: stored.status,
        }
    }
}

/// The hooks a round reported, as its attempt keeps them; empty when it reported none that is kept, and the attempt then
/// has no `hooks`.
pub async fn round_hooks(
    ctx: &Ctx,
    store: &dyn StateStore,
    project_id: &str,
    reported: &[HookResult],
) -> Result<Vec<StoredHook>> {
    let mut kept = Vec::new();
    for hook in reported.iter().take(MAX_REPORTED_HOOKS) {
        kept.extend(StoredHook::of(ctx, store, project_id, hook).await?);
    }
    Ok(kept)
}

/// Stored hooks as an attempt keeps them.
pub fn hook_records(hooks: &[StoredHook]) -> Value {
    hooks.iter().map(StoredHook::record).collect()
}
