use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use async_trait::async_trait;
use base::Result;
use control_loop::{LoopDefinitions, LoopPatternPeriods, LoopWriteBack};
use control_testkit::{Hook, World};
use ctx::Ctx;

/// What a world's control loop does within its passes and beside them, as the test has it: it asks for the pattern reviews
/// that are due once in each pass, before anything else, and reads the projects' definitions beside it.
pub struct LoopWork {
    periods: Arc<dyn LoopPatternPeriods>,
    /// Runs in each pass of the loop, before the pattern reviews.
    pub within: Hook<(), ()>,
    /// Is each read of the definitions; without it there is none.
    pub beside: Hook<(), ()>,
    passes: AtomicUsize,
    reads_begun: AtomicUsize,
    reads_ended: AtomicUsize,
}

impl LoopWork {
    /// Takes the place of both in the control loop of the world, which writes no ticket back either.
    pub fn of(world: &mut World) -> Arc<LoopWork> {
        let work = Arc::new(LoopWork {
            periods: world.services.loop_services.pattern_periods.clone(),
            within: Hook::default(),
            beside: Hook::default(),
            passes: AtomicUsize::new(0),
            reads_begun: AtomicUsize::new(0),
            reads_ended: AtomicUsize::new(0),
        });
        world.rewire(|services| {
            services.pattern_periods = work.clone();
            services.factory_definitions = work.clone();
            services.ticket_write_back = work.clone();
        });
        work
    }

    /// How many passes the loop made.
    pub fn passes(&self) -> usize {
        self.passes.load(Ordering::Relaxed)
    }

    /// How many reads of the definitions began and ended.
    pub fn reads(&self) -> (usize, usize) {
        (self.reads_begun.load(Ordering::Relaxed), self.reads_ended.load(Ordering::Relaxed))
    }
}

#[async_trait]
impl LoopPatternPeriods for LoopWork {
    async fn due(&self, ctx: &Ctx) -> Result<()> {
        self.passes.fetch_add(1, Ordering::Relaxed);
        if let Some(within) = self.within.asked(|| ()) {
            within.await?;
        }
        self.periods.due(ctx).await
    }
}

#[async_trait]
impl LoopDefinitions for LoopWork {
    async fn observe_all(&self, _: &Ctx, _: Option<i64>) -> Result<()> {
        self.reads_begun.fetch_add(1, Ordering::Relaxed);
        if let Some(read) = self.beside.asked(|| ()) {
            read.await?;
        }
        self.reads_ended.fetch_add(1, Ordering::Relaxed);
        Ok(())
    }
}

#[async_trait]
impl LoopWriteBack for LoopWork {
    async fn reconcile_all(&self, _: &Ctx, _: Option<i64>) -> Result<()> {
        Ok(())
    }
}
