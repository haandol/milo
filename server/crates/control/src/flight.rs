//! Work that several callers wait for.

use ctx::Settled;
use futures::FutureExt;
use futures::future::{BoxFuture, Shared};

/// Work in a task of its own, which every clone of it waits for.
pub(crate) type Flight<T> = Shared<BoxFuture<'static, T>>;

pub(crate) fn fly<T: Clone + Send + Sync + 'static>(work: impl Future<Output = T> + Send + 'static) -> Flight<T> {
    Settled::spawn(work).join().boxed().shared()
}
