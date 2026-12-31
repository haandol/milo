//! Work whose panic is a failure like any other.

use std::panic::AssertUnwindSafe;

use base::Result;
use futures::FutureExt;
use platform::Panicked;

/// Runs the work; a panic of it is the error [`Panicked`].
pub(crate) async fn recovered<T>(work: impl Future<Output = Result<T>>) -> Result<T> {
    AssertUnwindSafe(work).catch_unwind().await.unwrap_or_else(|_| Err(Panicked.into()))
}
