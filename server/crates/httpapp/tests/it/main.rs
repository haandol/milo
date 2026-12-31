//! The HTTP application, its local server and its gateway, through their public interface.

testmods::dir!("tests/it");

use async_trait::async_trait;

use httpapp::{App, Handler, Headers, Method, Options, Reply, Request, Response};

use base::Result;
use ctx::Ctx;

/// The headers of these names and values.
fn headers<const N: usize>(pairs: [(&str, &str); N]) -> Headers {
    pairs.into_iter().map(|(name, value)| (name.to_owned(), value.to_owned())).collect()
}

/// A request without headers and body.
fn request(method: Method, url: &str) -> Request {
    Request::new(method, url, Headers::new(), "")
}

/// The handler a plain function makes.
struct Answering<F>(F);

#[async_trait]
impl<F: Fn(&Request, &mut Response) -> Result<Reply> + Send + Sync> Handler for Answering<F> {
    async fn handle(&self, _: &Ctx, request: &Request, response: &mut Response) -> Result<Reply> {
        (self.0)(request, response)
    }
}

/// States the type of the function, which a closure has to be told where it is written.
fn answering(answer: impl Fn(&Request, &mut Response) -> Result<Reply> + Send + Sync + 'static) -> impl Handler {
    Answering(answer)
}

/// An application of one route.
fn app_of(method: Method, pattern: &str, handler: impl Handler + 'static) -> App {
    let mut app = App::new(Options::default());
    app.handle(method, pattern, handler);
    app
}
