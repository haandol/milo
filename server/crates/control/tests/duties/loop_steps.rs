use std::collections::HashSet;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use async_trait::async_trait;
use base::Result;
use control_loop::{LoopAutomation, LoopDefinitions, LoopLanding};
use control_testkit::{Gate, Hook, World};
use cstore::{Project, Pull, User};
use ctx::Ctx;
use records::Entry;

/// The automation and the landing that a world's control loop drives, which counts what the loop asks for.
pub struct LoopSteps {
    automation: Arc<dyn LoopAutomation>,
    landing: Arc<dyn LoopLanding>,
    classified: AtomicUsize,
    considered: AtomicUsize,
    /// Runs right after each tier processing.
    pub after_classify: Hook<(), ()>,
}

impl LoopSteps {
    /// Takes the place of both in the control loop of the world.
    pub fn of(world: &mut World) -> Arc<LoopSteps> {
        let services = &world.services.loop_services;
        let steps = Arc::new(LoopSteps {
            automation: services.automation.clone(),
            landing: services.landing.clone(),
            classified: AtomicUsize::new(0),
            considered: AtomicUsize::new(0),
            after_classify: Hook::default(),
        });
        world.rewire(|services| {
            services.automation = steps.clone();
            services.landing = steps.clone();
        });
        steps
    }

    /// How many tier processings and steps toward a merge the loop asked for.
    pub fn counts(&self) -> (usize, usize) {
        (self.classified.load(Ordering::Relaxed), self.considered.load(Ordering::Relaxed))
    }
}

#[async_trait]
impl LoopLanding for LoopSteps {
    async fn consider(&self, ctx: &Ctx, admin: &User, project: &Project, pull: &Entry<Pull>) -> Result<()> {
        self.considered.fetch_add(1, Ordering::Relaxed);
        self.landing.consider(ctx, admin, project, pull).await
    }
}

#[async_trait]
impl LoopAutomation for LoopSteps {
    async fn classify(&self, ctx: &Ctx, actor: &User, project_id: &str, id: &str) -> Result<Entry<Pull>> {
        self.classified.fetch_add(1, Ordering::Relaxed);
        let classified = self.automation.classify(ctx, actor, project_id, id).await;
        if let Some(after) = self.after_classify.asked(|| ()) {
            after.await?;
        }
        classified
    }

    async fn cancel_queued(&self, ctx: &Ctx, actor: &User, project_id: &str, id: &str) -> Result<()> {
        self.automation.cancel_queued(ctx, actor, project_id, id).await
    }

    async fn stop_queued(
        &self,
        ctx: &Ctx,
        actor: &User,
        project_id: &str,
        pull_ids: &HashSet<String>,
    ) -> Result<()> {
        self.automation.stop_queued(ctx, actor, project_id, pull_ids).await
    }

    async fn withdraw_all_disallowed(&self, ctx: &Ctx, actor: &User, project_id: &str) -> Result<()> {
        self.automation.withdraw_all_disallowed(ctx, actor, project_id).await
    }

    async fn reconciler(&self, ctx: &Ctx, pull: &Pull) -> Result<Option<User>> {
        self.automation.reconciler(ctx, pull).await
    }

    async fn is_current(&self, ctx: &Ctx, pull: &Entry<Pull>) -> Result<bool> {
        self.automation.is_current(ctx, pull).await
    }

    async fn show_administered(&self, ctx: &Ctx, id: &str, is_missing: bool) -> Result<()> {
        self.automation.show_administered(ctx, id, is_missing).await
    }

    async fn merge(&self, ctx: &Ctx, actor: &User, project_id: &str, id: &str) -> Result<()> {
        self.automation.merge(ctx, actor, project_id, id).await
    }

    async fn voided(&self, ctx: &Ctx, pull: &Pull, project: &Project) -> Result<bool> {
        self.automation.voided(ctx, pull, project).await
    }

    async fn withdraw_voided(&self, ctx: &Ctx, actor: &User, project_id: &str, id: &str) -> Result<()> {
        self.automation.withdraw_voided(ctx, actor, project_id, id).await
    }

    async fn unheld(&self, ctx: &Ctx, pull: &Entry<Pull>) -> Result<bool> {
        self.automation.unheld(ctx, pull).await
    }

    async fn unruled(&self, ctx: &Ctx, pull: &Entry<Pull>, project: &Project) -> Result<bool> {
        self.automation.unruled(ctx, pull, project).await
    }
}

/// Reads of the projects' definitions beside the loop that never end.
pub struct EndlessReads {
    /// Opens as the first read begins.
    pub begun: Gate,
}

impl EndlessReads {
    /// Takes the place of the reads in the control loop of the world.
    pub fn of(world: &mut World) -> Arc<EndlessReads> {
        let reads = Arc::new(EndlessReads { begun: Gate::closed() });
        world.rewire(|services| services.factory_definitions = reads.clone());
        reads
    }
}

#[async_trait]
impl LoopDefinitions for EndlessReads {
    async fn observe_all(&self, _: &Ctx, _: Option<i64>) -> Result<()> {
        self.begun.open();
        std::future::pending().await
    }
}
