//! The check of the conductor step a piece of work belongs to.

use base::Result;
use ctx::Ctx;

use crate::{Guard, guard};

/// The check of the step the context's work belongs to; None marks work that runs outside its step's check.
struct StepGuard(Option<Guard>);

/// A context whose canonical transactions each first make the check, inside the transaction and before its writes: a
/// conductor's step must still be its run's current conductor. The transaction serializes with every other writer,
/// so nothing can supersede the step between that check and the commit.
pub fn within_step(ctx: &Ctx, guard: Guard) -> Ctx {
    ctx.with_value(StepGuard(Some(guard)))
}

/// A context whose transactions first make the enclosing step's check, when there is one, and then this one: for a
/// part of the work whose writes stop before the rest of its step's do.
pub fn within_narrower_step(ctx: &Ctx, narrower: Guard) -> Ctx {
    let Some(enclosing) = step_guard(ctx) else { return within_step(ctx, narrower) };
    let both = guard(move |ctx: Ctx| {
        let (enclosing, narrower) = (enclosing(ctx.clone()), narrower.clone());
        async move {
            enclosing.await?;
            narrower(ctx).await
        }
    });
    within_step(ctx, both)
}

/// A context whose transactions skip the current step's check: for the runner adapter's own execution records, whose
/// refused write would otherwise read as a failed execution.
pub fn outside_step(ctx: &Ctx) -> Ctx {
    ctx.with_value(StepGuard(None))
}

/// Makes the current step's check, as a guarded transaction does before its writes.
pub async fn check_step(ctx: &Ctx) -> Result<()> {
    match step_guard(ctx) {
        Some(guard) => guard(ctx.clone()).await,
        None => Ok(()),
    }
}

fn step_guard(ctx: &Ctx) -> Option<Guard> {
    ctx.value::<StepGuard>().and_then(|step| step.0.clone())
}
