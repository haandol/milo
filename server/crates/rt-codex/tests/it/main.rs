testmods::dir!("tests/it");

use std::future::Future;

use base::Result;
use ctx::Ctx;
use rt_codex::appserver::{AfterTurn, Turn};

/// Answers each completed turn with the test's own function.
struct After<F>(F);

#[async_trait::async_trait]
impl<F, R> AfterTurn for After<F>
where
    F: FnMut(Turn) -> R + Send,
    R: Future<Output = Result<Option<String>>> + Send,
{
    async fn after_turn(&mut self, _: &Ctx, turn: Turn) -> Result<Option<String>> {
        (self.0)(turn).await
    }
}
