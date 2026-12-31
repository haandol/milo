use async_trait::async_trait;
use futures::future::BoxFuture;

use base::Result;
use ctx::Ctx;

use crate::{Reply, Request, Response};

/// Serves one route. A handler answers a value or a redirect; an error is answered as its public failure.
#[async_trait]
pub trait Handler: Send + Sync {
    async fn handle(&self, ctx: &Ctx, request: &Request, response: &mut Response) -> Result<Reply>;
}

/// Decides whether a request may go on or its answer be sent; its failure is answered instead.
#[async_trait]
pub trait Check: Send + Sync {
    async fn check(&self, ctx: &Ctx, request: &Request) -> Result<()>;
}

/// The handler that calls an async function with what it needs besides the request:
///
/// ```
/// # use httpapp::{App, Method, Options, Request, Response, handler};
/// # use ctx::Ctx;
/// # let mut app = App::new(Options::default());
/// app.handle(Method::GET, "/health", handler((), async |_: &(), _: &Ctx, _: &Request, _: &mut Response| {
///     Ok(jsjson::obj! { "ready" => true })
/// }));
/// ```
///
/// The state is a parameter, because a closure that lends what it captured to its future is no `Fn`; the parameters'
/// types are stated, because the compiler does not take their lifetimes from the bound.
pub fn handler<S: Send + Sync + 'static>(
    state: S,
    work: impl for<'a> Work<'a, S> + 'static,
) -> impl Handler + 'static {
    Working { state, work }
}

struct Working<S, W> {
    state: S,
    work: W,
}

#[async_trait]
impl<S: Send + Sync, W: for<'a> Work<'a, S>> Handler for Working<S, W> {
    async fn handle(&self, ctx: &Ctx, request: &Request, response: &mut Response) -> Result<Reply> {
        self.work.start(&self.state, ctx, request, response).await
    }
}

/// An async function that serves a route (see [`handler`]). It is implemented for every function of these parameters
/// that answers a [`Reply`] or what becomes one.
pub trait Work<'a, S>: Send + Sync {
    fn start(
        &self,
        state: &'a S,
        ctx: &'a Ctx,
        request: &'a Request,
        response: &'a mut Response,
    ) -> BoxFuture<'a, Result<Reply>>;
}

impl<'a, S, F, Fut, R> Work<'a, S> for F
where
    S: 'a,
    F: Fn(&'a S, &'a Ctx, &'a Request, &'a mut Response) -> Fut + Send + Sync,
    Fut: Future<Output = Result<R>> + Send + 'a,
    R: Into<Reply>,
{
    fn start(
        &self,
        state: &'a S,
        ctx: &'a Ctx,
        request: &'a Request,
        response: &'a mut Response,
    ) -> BoxFuture<'a, Result<Reply>> {
        let work = self(state, ctx, request, response);
        Box::pin(async move { work.await.map(Into::into) })
    }
}
