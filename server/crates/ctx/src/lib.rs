//! The context a piece of work runs under ([`Ctx`]): its cancellation, its deadline and the values its caller
//! passed down.

use std::any::{Any, TypeId};
use std::fmt;
use std::future::Future;
use std::pin::pin;
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use tokio::time::Instant;
use tokio_util::sync::CancellationToken;

use base::{Error, Result};

/// The work was cancelled.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Canceled;

/// The work's time ran out.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DeadlineExceeded;

impl fmt::Display for Canceled {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("context canceled")
    }
}

impl fmt::Display for DeadlineExceeded {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("context deadline exceeded")
    }
}

impl std::error::Error for Canceled {}
impl std::error::Error for DeadlineExceeded {}

/// What a piece of work runs under: whether it was cancelled, until when it may run, and the values its caller passed
/// down, such as the store transaction it belongs to. It is passed explicitly as the first argument. Cloning shares
/// it; a derived context ends when the one it came from does.
///
/// Nothing ends work by dropping its future: a dropped future leaves what it had started without its ending. Work asks
/// the context ([`Ctx::check`]) or lets it end a wait ([`Ctx::run`]); a caller that stops waiting leaves the work
/// running ([`Ctx::settle`], [`Settled`]).
#[derive(Clone)]
pub struct Ctx {
    scope: Arc<Scope>,
    values: Option<Arc<Entry>>,
}

/// How a scope ended: as [`Canceled`] or [`DeadlineExceeded`], and the cause it was cancelled with.
#[derive(Clone)]
struct End {
    error: Error,
    cause: Error,
}

struct Scope {
    token: CancellationToken,
    /// The tokens of the other contexts this one or one it came from is linked to.
    others: Vec<CancellationToken>,
    /// How the scope ended, set before the token is cancelled.
    end: OnceLock<End>,
    deadline: Option<Instant>,
    parents: Vec<Arc<Scope>>,
}

struct Entry {
    key: TypeId,
    value: Arc<dyn Any + Send + Sync>,
    rest: Option<Arc<Entry>>,
}

impl Scope {
    /// How this scope or one it came from ended; the nearest one, as each scope takes over its parent's.
    fn ended(&self) -> Option<&End> {
        if let Some(end) = self.end.get() {
            return Some(end);
        }
        if let Some(end) = self.parents.iter().find_map(|parent| parent.ended()) {
            return Some(self.end.get_or_init(|| end.clone()));
        }
        if self.deadline.is_some_and(|deadline| Instant::now() >= deadline) {
            let error = Error::from(DeadlineExceeded);
            return Some(self.end.get_or_init(|| End { error: error.clone(), cause: error }));
        }
        None
    }

    /// Waits until this scope's token or one it is linked to is cancelled.
    async fn cancelled(&self) {
        if self.others.is_empty() {
            return self.token.cancelled().await;
        }
        let tokens = std::iter::once(&self.token).chain(&self.others);
        futures::future::select_all(tokens.map(|token| Box::pin(token.cancelled()))).await;
    }
}

fn earlier(a: Option<Instant>, b: Option<Instant>) -> Option<Instant> {
    match (a, b) {
        (Some(a), Some(b)) => Some(a.min(b)),
        (a, b) => a.or(b),
    }
}

impl Default for Ctx {
    fn default() -> Ctx {
        Ctx::background()
    }
}

impl Ctx {
    /// A context that is never cancelled, has no deadline and carries nothing.
    pub fn background() -> Ctx {
        let scope = Scope {
            token: CancellationToken::new(),
            others: Vec::new(),
            end: OnceLock::new(),
            deadline: None,
            parents: Vec::new(),
        };
        Ctx { scope: Arc::new(scope), values: None }
    }

    fn child(&self, deadline: Option<Instant>) -> Ctx {
        let scope = Scope {
            token: self.scope.token.child_token(),
            others: self.scope.others.clone(),
            end: OnceLock::new(),
            deadline: earlier(self.scope.deadline, deadline),
            parents: vec![self.scope.clone()],
        };
        Ctx { scope: Arc::new(scope), values: self.values.clone() }
    }

    /// A context that ends when the guard cancels it or is dropped.
    #[must_use = "dropping the guard cancels the context"]
    pub fn with_cancel(&self) -> (Ctx, CancelGuard) {
        let ctx = self.child(None);
        let guard = CancelGuard { ctx: ctx.clone() };
        (ctx, guard)
    }

    /// A context with this one's values that ends when this one or `other` does.
    pub fn linked(&self, other: &Ctx) -> Ctx {
        let mut others = self.scope.others.clone();
        others.push(other.scope.token.clone());
        others.extend_from_slice(&other.scope.others);
        let scope = Scope {
            token: self.scope.token.child_token(),
            others,
            end: OnceLock::new(),
            deadline: earlier(self.scope.deadline, other.scope.deadline),
            parents: vec![self.scope.clone(), other.scope.clone()],
        };
        Ctx { scope: Arc::new(scope), values: self.values.clone() }
    }

    /// A context whose time runs out after `timeout`, or with this one's when that is earlier.
    pub fn with_timeout(&self, timeout: Duration) -> Ctx {
        self.with_deadline(Instant::now() + timeout)
    }

    /// A context whose time runs out at `deadline`, or with this one's when that is earlier.
    pub fn with_deadline(&self, deadline: Instant) -> Ctx {
        self.child(Some(deadline))
    }

    /// A context with this one's values that neither its cancellation nor its deadline ends, for what must be
    /// finished or recorded after the work was stopped.
    pub fn without_cancel(&self) -> Ctx {
        Ctx { values: self.values.clone(), ..Ctx::background() }
    }

    /// The context carrying `value`, which [`Ctx::value`] answers by its type. A value of the same type further out
    /// is hidden, not replaced.
    pub fn with_value<T: Send + Sync + 'static>(&self, value: T) -> Ctx {
        let entry = Entry { key: TypeId::of::<T>(), value: Arc::new(value), rest: self.values.clone() };
        Ctx { scope: self.scope.clone(), values: Some(Arc::new(entry)) }
    }

    /// The value of type `T` the context carries, the innermost one.
    pub fn value<T: Send + Sync + 'static>(&self) -> Option<&T> {
        self.values().next()
    }

    /// Every value of type `T` the context carries, innermost first, for a type whose values belong to different
    /// owners, such as the open transactions of two stores.
    pub fn values<T: Send + Sync + 'static>(&self) -> impl Iterator<Item = &T> {
        std::iter::successors(self.values.as_deref(), |entry| entry.rest.as_deref())
            .filter(|entry| entry.key == TypeId::of::<T>())
            .filter_map(|entry| entry.value.downcast_ref())
    }

    /// Whether the context ended and as what: [`Canceled`] or [`DeadlineExceeded`]; None while it goes on.
    pub fn ended(&self) -> Option<Error> {
        self.scope.ended().map(|end| end.error.clone())
    }

    /// Why the context ended: what it was cancelled with, and otherwise what [`Ctx::ended`] answers.
    pub fn cause(&self) -> Option<Error> {
        self.scope.ended().map(|end| end.cause.clone())
    }

    /// Whether the context ended.
    pub fn is_ended(&self) -> bool {
        self.scope.ended().is_some()
    }

    /// Fails when the context ended.
    pub fn check(&self) -> Result<()> {
        self.ended().map_or(Ok(()), Err)
    }

    pub fn deadline(&self) -> Option<Instant> {
        self.scope.deadline
    }

    /// Waits until the context ends and answers as what.
    pub async fn done(&self) -> Error {
        loop {
            if let Some(ended) = self.ended() {
                return ended;
            }
            match self.scope.deadline {
                Some(deadline) => {
                    let _ = tokio::time::timeout_at(deadline, self.scope.cancelled()).await;
                }
                None => self.scope.cancelled().await,
            }
        }
    }

    /// Runs one wait until it is over or the context ends, and drops it then: a request to a service, a read of a pipe,
    /// a sleep. Work that must reach its own ending is not run through it. A context that already ended starts nothing.
    pub async fn run<T>(&self, wait: impl Future<Output = T>) -> Result<T> {
        self.check()?;
        let wait = pin!(wait);
        tokio::select! {
            biased;
            value = wait => Ok(value),
            ended = self.done() => Err(ended),
        }
    }

    /// Runs `work` as a task of its own and waits for it until the context ends. Work the caller stops waiting for
    /// goes on to its own ending. A context that ended before the work did is the answer, also when both are over.
    pub async fn settle<T: Send + 'static>(&self, work: impl Future<Output = T> + Send + 'static) -> Result<T> {
        self.check()?;
        let work = pin!(Settled::spawn(work).join());
        tokio::select! {
            biased;
            ended = self.done() => Err(ended),
            value = work => self.check().map(|()| value),
        }
    }

    /// Waits for `duration`; fails when the context ends first.
    pub async fn sleep(&self, duration: Duration) -> Result<()> {
        self.run(tokio::time::sleep(duration)).await
    }
}

impl fmt::Debug for Ctx {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Ctx").field("ended", &self.ended()).field("deadline", &self.scope.deadline).finish()
    }
}

/// Cancels a context: when asked, and when dropped.
pub struct CancelGuard {
    ctx: Ctx,
}

impl CancelGuard {
    /// Cancels the context and what came from it. Only the first cause counts.
    pub fn cancel(&self) {
        self.cancel_because(Canceled);
    }

    /// Cancels the context with a cause, which [`Ctx::cause`] answers.
    pub fn cancel_because(&self, cause: impl Into<Error>) {
        // A context that already ended keeps its reason.
        if self.ctx.scope.ended().is_none() {
            let _ = self.ctx.scope.end.set(End { error: Canceled.into(), cause: cause.into() });
        }
        self.ctx.scope.token.cancel();
    }

    /// Leaves the context running after the guard is gone; it still ends with the one it came from.
    pub fn disarm(self) {
        std::mem::forget(self);
    }
}

impl Drop for CancelGuard {
    fn drop(&mut self) {
        self.cancel();
    }
}

/// Work that runs to its own ending even when nobody waits for it any more: a task of its own, whose value every
/// waiter can await. A panic of the work is the panic of the one that awaits it.
pub struct Settled<T>(tokio::task::JoinHandle<T>);

impl<T: Send + 'static> Settled<T> {
    pub fn spawn(work: impl Future<Output = T> + Send + 'static) -> Settled<T> {
        Settled(tokio::spawn(work))
    }

    /// The work of a task that was spawned already, and that nothing aborts.
    pub fn of(task: tokio::task::JoinHandle<T>) -> Settled<T> {
        Settled(task)
    }

    pub async fn join(self) -> T {
        match self.0.await {
            Ok(value) => value,
            Err(error) => match error.try_into_panic() {
                Ok(panic) => std::panic::resume_unwind(panic),
                // Nothing aborts the task, so it can only be gone with its runtime.
                Err(_) => std::future::pending().await,
            },
        }
    }
}
