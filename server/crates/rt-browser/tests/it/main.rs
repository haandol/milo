testmods::dir!("tests/it");

// A process group is only proven gone where `/proc` tells it.

use std::future::Future;
use std::time::Duration;

/// The outcome of work that has to end. A test whose clock is paused fails at once when it does not.
async fn soon<T>(work: impl Future<Output = T>) -> T {
    tokio::time::timeout(Duration::from_secs(30), work).await.expect("the work ends")
}
