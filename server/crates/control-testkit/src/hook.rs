use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use base::Result;
use futures::FutureExt;
use futures::future::BoxFuture;

type Answer<Q, A> = Arc<dyn Fn(Q) -> BoxFuture<'static, Result<A>> + Send + Sync>;

/// What a fake port answers a question with: nothing of the test's until it is set, and then what the test made last.
pub struct Hook<Q, A>(Mutex<Option<Answer<Q, A>>>);

impl<Q, A> Default for Hook<Q, A> {
    fn default() -> Hook<Q, A> {
        Hook(Mutex::new(None))
    }
}

impl<Q: 'static, A: Send + 'static> Hook<Q, A> {
    fn answer(&self) -> MutexGuard<'_, Option<Answer<Q, A>>> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Answers each question at once.
    pub fn set(&self, answer: impl Fn(Q) -> Result<A> + Send + Sync + 'static) {
        self.wait(move |question| futures::future::ready(answer(question)));
    }

    /// Answers each question once the future of it ends, which may wait on the test's clock.
    pub fn wait<F>(&self, answer: impl Fn(Q) -> F + Send + Sync + 'static)
    where
        F: Future<Output = Result<A>> + Send + 'static,
    {
        *self.answer() = Some(Arc::new(move |question| answer(question).boxed()));
    }

    /// Lets the test see each question before what it set last answers.
    pub fn watch(&self, see: impl Fn(&Q) + Send + Sync + 'static) {
        let answer = self.answer().take().expect("an answer to watch");
        *self.answer() = Some(Arc::new(move |question| {
            see(&question);
            answer(question)
        }));
    }

    pub fn clear(&self) {
        *self.answer() = None;
    }

    /// The test's answer; None while it set none, and the port then answers as it does by itself.
    pub fn asked(&self, question: impl FnOnce() -> Q) -> Option<BoxFuture<'static, Result<A>>> {
        let answer = self.answer().clone();
        answer.map(|answer| answer(question()))
    }
}
