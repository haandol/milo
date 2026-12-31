//! What a run cost, as one line of the operational log.

use async_trait::async_trait;
use cstore::{CostPrices, Decision, Run, WorkRequest};
use ctx::Ctx;
use platform::{CostLog, LogKeys, RunEndObserver, StateStore};
use records::{listed, stored};
use rules::budget::ended_active_ms;
use rules::run_cost::{Prices, owner_paths, tokens};

use crate::FactoryTelemetry;

/// How many parents a request's canary is looked for in. A split or discovered request's parent has no parent, so one is
/// enough; the bound only keeps a malformed chain finite.
const LINEAGE_MAX: usize = 8;

#[async_trait]
impl RunEndObserver for FactoryTelemetry {
    /// Writes the `run.cost` line of a run whose end was just committed: its project, request, source ticket and run, kind
    /// and model, its cumulative tokens and active time, the four prices and the estimate the end froze (the
    /// installation's current prices and no estimate when none was frozen), whether it is canary work, and the plain
    /// owning ADR paths of its request's approved decisions.
    ///
    /// A run that ends again after resuming writes another line with its new totals, so the last line of each run is its
    /// cost. Milo adds nothing up; Logs Insights does. A read that fails only leaves its part out.
    async fn run_ended(&self, ctx: &Ctx, run: &Run) {
        let context = &*self.context;
        if !context.logging() {
            return;
        }
        let store = &*context.store;
        let request_id = run.request_id.as_deref().filter(|id| !id.is_empty());
        let request = match request_id {
            Some(id) => stored::<WorkRequest>(ctx, store, id).await.ok().flatten(),
            None => None,
        };
        let request = request.as_ref().map(|request| &request.value);
        let ticket = request.and_then(|request| request.ticket.get()?.identifier.as_deref());
        let spent = tokens(run);
        let estimate = run.cost_estimate.as_ref();
        let cost = CostLog {
            kind: run.kind,
            model: run.model.clone(),
            input_tokens: spent.input,
            cached_input_tokens: spent.cached,
            output_tokens: spent.output,
            active_ms: ended_active_ms(run, estimate.map_or(context.now() as f64, |estimate| estimate.at)),
            prices: estimate.map_or(context.prices, |estimate| frozen(&estimate.prices)),
            usd: estimate.map(|estimate| estimate.usd),
            canary: match request {
                Some(request) => is_canary_work(ctx, store, request).await,
                None => false,
            },
            adr_paths: match request_id {
                Some(id) => adr_paths(ctx, store, &run.project_id, id).await,
                None => Vec::new(),
            },
        };
        let keys = LogKeys {
            project_id: Some(&run.project_id),
            request_id,
            ticket,
            run_id: Some(&run.id),
            cost: Some(cost),
            ..LogKeys::default()
        };
        context.log("run.cost", keys);
    }
}

fn frozen(prices: &CostPrices) -> Prices {
    Prices {
        input_per_million: Some(prices.input_per_million),
        cached_input_per_million: Some(prices.cached_input_per_million),
        output_per_million: Some(prices.output_per_million),
        runtime_per_hour: Some(prices.runtime_per_hour),
    }
}

/// Whether the request is canary work: it, or a request it was split from or discovered in, is a factory canary's. One of
/// them that cannot be read ends the search, and the work counts as none.
async fn is_canary_work(ctx: &Ctx, store: &dyn StateStore, request: &WorkRequest) -> bool {
    if request.canary.is_some() {
        return true;
    }
    let mut parent = parent_id(request);
    for _ in 0..LINEAGE_MAX {
        let Some(id) = parent else { return false };
        let Ok(Some(request)) = stored::<WorkRequest>(ctx, store, &id).await else { return false };
        if request.value.canary.is_some() {
            return true;
        }
        parent = parent_id(&request.value);
    }
    false
}

fn parent_id(request: &WorkRequest) -> Option<String> {
    request.parent_id.get().filter(|id| !id.is_empty()).cloned()
}

async fn adr_paths(ctx: &Ctx, store: &dyn StateStore, project_id: &str, request_id: &str) -> Vec<String> {
    let decisions = listed::<Decision>(ctx, store, Some(project_id)).await.unwrap_or_default();
    owner_paths(
        decisions.iter().map(|decision| &decision.value).filter(|decision| decision.request_id == request_id),
    )
}
