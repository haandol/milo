//! A provider the test plays, for what happens around the recorded calls.

use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use async_trait::async_trait;
use base::Result;
use domain::Code;
use futures::future::BoxFuture;
use jsjson::{Object, Value, arr, obj};
use replaytest::ports::{Bystander, Case, Question, World};
use store::Kind;

use super::support::Shared;

/// Answers what the recording does not. It shows the pull request as the store holds it with what became of it here, sends
/// a write once Milo's authority for it holds, and answers any other read as the recorded provider first did.
pub struct Provider {
    shared: Shared,
    pull_id: String,
    state: Mutex<State>,
}

#[derive(Default)]
struct State {
    /// What the pull request shows otherwise than the store holds.
    shows: Object,
    answers: Object,
    /// Fails everything but reads of the pull request and what is in `answers`.
    is_away: bool,
    failure: Option<(&'static str, Code)>,
    race: Option<Race>,
    asked: Vec<&'static str>,
    sent: Vec<&'static str>,
}

/// Something that happens while the provider or the runner answers.
struct Race {
    during: Box<dyn FnMut(&Question<'_>) -> bool + Send>,
    change: Box<dyn FnOnce() -> BoxFuture<'static, ()> + Send>,
}

impl Provider {
    /// Puts the provider of the pull request before the world's recording.
    pub fn of(world: &World, case: &Case, pull_id: &str) -> Arc<Provider> {
        let mut answers = Object::new();
        for call in case.source.iter().rev() {
            answers.set(call.operation.as_str(), &call.answer);
        }
        let state = State { answers, ..State::default() };
        let (shared, pull_id) = (Shared::of(world), pull_id.to_owned());
        let provider = Arc::new(Provider { shared, pull_id, state: Mutex::new(state) });
        world.recording.watch(provider.clone());
        provider
    }

    /// Shows the member of the pull request so from now on, whatever the store holds.
    pub fn show(&self, member: &str, value: impl Into<Value>) {
        self.state().shows.set(member, value);
    }

    pub fn answer(&self, operation: &str, answer: impl Into<Value>) {
        self.state().answers.set(operation, answer);
    }

    /// Shows the member of the recorded review state so from now on.
    pub fn show_review(&self, member: &str, value: impl Into<Value>) {
        self.state().answers.object_mut("reviewState").expect("a recorded review state").set(member, value);
    }

    /// Fails the next such call before anything is sent.
    pub fn fail_next(&self, operation: &'static str, code: Code) {
        self.state().failure = Some((operation, code));
    }

    /// Fails from now on every call but reads of the pull request and of the repository.
    pub fn go_away(&self) {
        let mut state = self.state();
        state.is_away = true;
        state.answers.retain(|operation, _| operation == "probe");
    }

    /// Makes the change once, before the answer to the first question that `during` accepts.
    pub fn race<F>(
        &self,
        during: impl FnMut(&Question<'_>) -> bool + Send + 'static,
        change: impl FnOnce() -> F + Send + 'static,
    ) where
        F: Future<Output = ()> + Send + 'static,
    {
        self.state().race = Some(Race { during: Box::new(during), change: Box::new(|| Box::pin(change())) });
    }

    pub async fn remote(&self) -> Object {
        let pull = self.shared.object(Kind::Pulls, &self.pull_id).await;
        let mut remote = pull.object("remote").expect("the pull request's remote").clone();
        remote.extend(self.state().shows.iter());
        remote
    }

    /// The writes asked for so far, whether or not Milo's authority for them held.
    pub fn asked(&self) -> Vec<&'static str> {
        self.state().asked.clone()
    }

    /// The writes sent so far.
    pub fn sent(&self) -> Vec<&'static str> {
        self.state().sent.clone()
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn due(&self, question: &Question<'_>) -> Option<Race> {
        self.state().race.take_if(|race| (race.during)(question))
    }

    /// The failure of the operation; None when it goes through.
    fn failure(&self, operation: &str) -> Option<Code> {
        let mut state = self.state();
        if let Some((_, code)) = state.failure.take_if(|(failing, _)| *failing == operation) {
            return Some(code);
        }
        let is_answered = operation == "pull" || state.answers.has(operation);
        (state.is_away && !is_answered).then_some(Code::ProviderUnavailable)
    }

    fn send(&self, operation: &'static str) {
        let mut state = self.state();
        state.sent.push(operation);
        match operation {
            "merge" => state.shows.set("state", "merged"),
            "cancelMerge" => state.shows.set("mergeQueued", false),
            _ => return,
        };
    }
}

#[async_trait]
impl Bystander for Provider {
    async fn asked(&self, question: Question<'_>) -> Option<Result<Value>> {
        if let Some(race) = self.due(&question) {
            (race.change)().await;
        }
        if question.is_recorded {
            return None;
        }
        let Question { ctx, operation, input, authority, .. } = question;
        if authority.is_some() {
            self.state().asked.push(operation);
        }
        if let Some(code) = self.failure(operation) {
            return Some(Err(code.error()));
        }
        if let Some(authority) = authority {
            if let Err(refused) = authority.check(ctx).await {
                return Some(Err(refused));
            }
            self.send(operation);
            return Some(Ok(Value::Null));
        }
        match operation {
            "pull" => Some(Ok(self.remote().await.into())),
            "snapshot" => {
                let sha = input.as_array().and_then(|input| input.first()).expect("the commit");
                Some(Ok(obj! { "sha" => sha, "complete" => true, "files" => arr![] }.into()))
            }
            _ => self.state().answers.get(operation).cloned().map(Ok),
        }
    }
}
