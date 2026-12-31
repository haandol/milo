//! Taking tracker events in as work.

use std::sync::Arc;

use async_trait::async_trait;
use base::Result;
use ctx::Ctx;
use platform::Context;

/// Takes tracker events in as work: the connections an administrator makes, their polls, and each event's receipt with
/// the request revision it starts. Events come only from Milo's own authenticated reads.
pub struct Intake {
    pub(crate) context: Arc<Context>,
    pub(crate) removals: Option<Arc<dyn Removals>>,
}

impl Intake {
    /// The intake of the context's trackers. `removals` learns of the tickets their tracker reported removed; without it
    /// the next re-read holds their work.
    pub fn new(context: Arc<Context>, removals: Option<Arc<dyn Removals>>) -> Intake {
        Intake { context, removals }
    }
}

/// Learns that a ticket was removed at its tracker.
#[async_trait]
pub trait Removals: Send + Sync {
    /// Holds the work of the removed ticket, as a re-read that no longer finds it does. When this fails, the next
    /// re-read holds the work instead.
    async fn removed(&self, ctx: &Ctx, connection_id: &str, object_id: &str) -> Result<()>;
}
