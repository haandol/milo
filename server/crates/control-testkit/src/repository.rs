use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use base::Result;
use domain::{Code, fail};
use jsjson::{Object, Value, arr, obj};

use crate::{SourceQuestion, World, recorded};

/// The repository of the recorded tests, whose pull request a run publishes and whose answers may be lost.
pub struct Repository {
    /// The pull request of the recorded tests' change.
    recorded: Object,
    state: Mutex<State>,
}

#[derive(Default)]
struct State {
    pull: Option<Object>,
    publications: usize,
    loses_answers: bool,
}

impl Repository {
    /// Answers the world's source provider: the versions of the repository, and the pull request once it is published.
    pub fn of(world: &World) -> Arc<Repository> {
        let case = recorded().case("reads back a PR the provider made before the step stopped");
        world.answer_source_of(case);
        let pull = case.asked("source", "findPull").find_map(|asked| asked.answered()?.as_object());
        let recorded = pull.expect("the recorded pull request").clone();
        let repository = Arc::new(Repository { recorded, state: Mutex::default() });
        let answer = |operation, answer: fn(&Repository, &SourceQuestion) -> Result<Value>| {
            let repository = repository.clone();
            world.source.on(operation).set(move |asked| answer(&repository, &asked));
        };
        answer("publish", Repository::publish);
        answer("findPull", |repository, _| Ok(repository.listed().map_or(Value::Null, Value::from)));
        answer("pull", |repository, _| Ok(repository.listed().ok_or(Code::NotFound)?.into()));
        answer("branchPulls", |repository, _| {
            let of_milo = |pull: Object| obj! { "remoteId" => pull.member("remoteId").clone(), "milo" => true };
            Ok(repository.listed().map(of_milo).into_iter().collect::<Vec<_>>().into())
        });
        answer("reviewState", |repository, _| {
            let pull = repository.listed().ok_or(Code::NotFound)?;
            let head = pull.member("headSha").clone();
            let reviewed = obj! {
                "headSha" => head, "reviews" => arr![], "commits" => arr![], "requested" => arr![], "complete" => true,
            };
            Ok(reviewed.into())
        });
        repository
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Loses the answer of a publication and lists no pull request yet, or lets both be read.
    pub fn lose_answers(&self, loses: bool) {
        self.state().loses_answers = loses;
    }

    pub fn publications(&self) -> usize {
        self.state().publications
    }

    fn listed(&self) -> Option<Object> {
        let state = self.state();
        state.pull.clone().filter(|_| !state.loses_answers)
    }

    /// Makes the pull request of the publication.
    pub fn publish(&self, asked: &SourceQuestion) -> Result<Value> {
        let input = asked.input[0].as_object().expect("the publication");
        let pull = self.recorded.clone().with("branch", input.member("branch").clone());
        let mut state = self.state();
        state.publications += 1;
        state.pull = Some(pull.clone());
        if state.loses_answers { fail(Code::OutcomeUnknown) } else { Ok(pull.into()) }
    }
}
