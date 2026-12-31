use std::sync::Arc;

use tokio::sync::Semaphore;

/// Lets nothing pass until the test opens it. Its clones are one gate.
#[derive(Clone)]
pub struct Gate(Arc<Semaphore>);

impl Gate {
    pub fn closed() -> Gate {
        Gate(Arc::new(Semaphore::new(0)))
    }

    /// Lets everything pass from now on.
    pub fn open(&self) {
        self.0.close();
    }

    pub async fn passed(&self) {
        // The semaphore never has a permit: it ends the wait as it is closed.
        let _ = self.0.acquire().await;
    }
}
