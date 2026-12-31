use std::collections::HashSet;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use async_trait::async_trait;
use base::{Error, Result};
use ctx::Ctx;
use ports::ConductorPort;

use crate::TestClock;

/// What the running executions answer instead of the conductors that run, given those.
type Live = Arc<dyn Fn(HashSet<String>) -> Result<Option<HashSet<String>>> + Send + Sync>;

/// A conductor that was started.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Started {
    pub run_id: String,
    pub conductor: String,
}

/// Conductors as the state machine service keeps them: started once by name, and running until the test ends them. The
/// first step of a new one comes two seconds after it was recorded.
pub struct FakeConductors {
    clock: Arc<TestClock>,
    state: Mutex<State>,
}

#[derive(Default)]
struct State {
    started: Vec<Started>,
    /// When a start was first asked for, by run.
    asked: Vec<(String, i64)>,
    running: HashSet<String>,
    loses_starts: bool,
    live: Option<Live>,
}

impl FakeConductors {
    pub fn new(clock: Arc<TestClock>) -> FakeConductors {
        FakeConductors { clock, state: Mutex::default() }
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Lets every start fail from now on, or no more.
    pub fn lose_starts(&self, is_lost: bool) {
        self.state().loses_starts = is_lost;
    }

    /// Sets what the running executions answer: `|_| Ok(None)` when they cannot be told.
    pub fn answer_live(
        &self,
        live: impl Fn(HashSet<String>) -> Result<Option<HashSet<String>>> + Send + Sync + 'static,
    ) {
        self.state().live = Some(Arc::new(live));
    }

    /// Lets no read of the running executions succeed from now on.
    pub fn refuse_lists(&self) {
        self.answer_live(|_| Err(Error::msg("the running executions could not be listed")));
    }

    /// Ends the conductor's execution.
    pub fn end(&self, conductor: &str) {
        self.state().running.remove(conductor);
    }

    /// Lets the run's conductor run as one that an earlier process started.
    pub fn keep(&self, run_id: &str, conductor: &str) {
        self.state().start(run_id, conductor);
    }

    /// The conductors started, in order.
    pub fn started(&self) -> Vec<Started> {
        self.state().started.clone()
    }

    /// The runs of the conductors started, in order.
    pub fn started_runs(&self) -> Vec<String> {
        self.started().into_iter().map(|started| started.run_id).collect()
    }

    /// When a conductor for the run was first asked for.
    pub fn first_started(&self, run_id: &str) -> Option<i64> {
        self.state().asked.iter().find(|(asked, _)| asked == run_id).map(|(_, at)| *at)
    }
}

impl State {
    fn start(&mut self, run_id: &str, conductor: &str) {
        if self.running.insert(conductor.to_owned()) {
            self.started.push(Started { run_id: run_id.to_owned(), conductor: conductor.to_owned() });
        }
    }
}

#[async_trait]
impl ConductorPort for FakeConductors {
    async fn start(&self, _: &Ctx, run_id: &str, conductor: &str) -> Result<()> {
        let now = self.clock.now();
        let mut state = self.state();
        state.asked.push((run_id.to_owned(), now));
        if state.loses_starts {
            return Err(Error::msg("the start answer was lost"));
        }
        state.start(run_id, conductor);
        Ok(())
    }

    async fn live(&self, _: &Ctx) -> Result<Option<HashSet<String>>> {
        let (running, live) = {
            let state = self.state();
            (state.running.clone(), state.live.clone())
        };
        live.map_or_else(|| Ok(Some(running.clone())), |live| live(running.clone()))
    }

    fn first_step_ms(&self) -> i64 {
        2_000
    }
}
