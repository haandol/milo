//! The places for runtime sessions this process has, and what it knows of the executions that hold one.

use std::collections::HashSet;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use cstore::{RuntimeExecution, RuntimeExecutionState};

/// One permit pool covers every kind of work. An execution whose end is unresolved keeps its place until its end is
/// confirmed.
pub struct Places {
    capacity: usize,
    state: Mutex<State>,
}

#[derive(Default)]
struct State {
    /// The places taken by this process's calls.
    active: usize,
    /// The executions this process's calls follow.
    live: HashSet<String>,
    /// The executions whose end this process could not confirm.
    unresolved: HashSet<String>,
    /// The executions whose end was confirmed, whether or not their record says so yet.
    confirmed: HashSet<String>,
}

/// A place for one session, and the execution that holds it. It is free again when this is dropped.
pub struct Place {
    places: Arc<Places>,
    execution: Option<String>,
}

impl Places {
    pub fn new(capacity: usize) -> Arc<Places> {
        Arc::new(Places { capacity, state: Mutex::default() })
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Takes a place when one is free beside the executions of these records, which are all there are. An unresolved
    /// execution whose record another process closed since, by its confirmed or settled end, no longer holds one.
    pub fn take(self: &Arc<Self>, records: &[RuntimeExecution]) -> Option<Place> {
        let mut state = self.state();
        let closed: HashSet<&str> =
            records.iter().filter(|record| record.terminated).map(|record| record.id.as_str()).collect();
        let unresolved = state.unresolved.iter().map(String::as_str).filter(|id| !closed.contains(id));
        let running = records.iter().filter(|record| {
            !record.terminated
                && record.state != RuntimeExecutionState::Prepared
                && !state.live.contains(&record.id)
                && !state.confirmed.contains(&record.id)
        });
        let pending: HashSet<&str> = unresolved.chain(running.map(|record| record.id.as_str())).collect();
        if state.active + pending.len() >= self.capacity {
            return None;
        }
        state.active += 1;
        Some(Place { places: self.clone(), execution: None })
    }

    /// The place of an execution that already holds its session: following it takes no further one, so it is given
    /// whatever the capacity.
    pub fn follow(self: &Arc<Self>, id: &str) -> Place {
        self.state().active += 1;
        let mut place = Place { places: self.clone(), execution: None };
        place.hold(id);
        place
    }

    /// Whether a call of this process follows the execution.
    pub fn is_live(&self, id: &str) -> bool {
        self.state().live.contains(id)
    }

    /// The execution's end is confirmed.
    pub fn confirm(&self, id: &str) {
        self.state().confirmed.insert(id.to_owned());
    }

    /// The execution's end is confirmed and recorded: it no longer counts as unresolved.
    pub fn end(&self, id: &str) {
        let mut state = self.state();
        state.confirmed.insert(id.to_owned());
        state.unresolved.remove(id);
    }

    /// The execution's end could not be confirmed.
    pub fn unresolve(&self, id: &str) {
        self.state().unresolved.insert(id.to_owned());
    }

    /// The execution no longer counts as unresolved.
    pub fn resolve(&self, id: &str) {
        self.state().unresolved.remove(id);
    }
}

impl Place {
    /// The place is this execution's, which this process follows from now on.
    pub fn hold(&mut self, id: &str) {
        self.places.state().live.insert(id.to_owned());
        self.execution = Some(id.to_owned());
    }
}

impl Drop for Place {
    fn drop(&mut self) {
        let mut state = self.places.state();
        state.active -= 1;
        if let Some(id) = &self.execution {
            state.live.remove(id);
        }
    }
}
