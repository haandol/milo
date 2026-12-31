use std::sync::Arc;
use std::time::Duration;
use std::{panic, thread};

use platform::Clock;
use tokio::runtime::Builder;
use tokio::time::Instant;

/// The stack of a thread of the server's programs. A round of the control loop needs more than a test's thread has.
const STACK: usize = 8 << 20;

/// Runs a test with tokio's clock paused, on a runtime of one thread.
///
/// No time passes while anything can go on: a task that runs, or a call of the test's table. Once everything waits, the
/// time moves to the next instant something waits for. So a pass of minutes takes milliseconds, and what answers at once
/// takes no time at all.
pub fn on_paused_clock<F: Future<Output = ()>>(test: impl FnOnce() -> F + Send + 'static) {
    let run = || {
        let runtime = Builder::new_current_thread().enable_all().start_paused(true).build().expect("a runtime");
        runtime.block_on(test());
    };
    let name = thread::current().name().map(str::to_owned).unwrap_or_default();
    let thread = thread::Builder::new().name(name).stack_size(STACK).spawn(run).expect("a thread");
    if let Err(panicked) = thread.join() {
        panic::resume_unwind(panicked);
    }
}

/// The clock of a test: milliseconds since the epoch that pass with tokio's clock, which `on_paused_clock` pauses.
pub struct TestClock {
    first: i64,
    started: Instant,
}

impl TestClock {
    /// A clock that shows `first` now.
    pub fn starting_at(first: i64) -> Arc<TestClock> {
        Arc::new(TestClock { first, started: Instant::now() })
    }

    pub fn now(&self) -> i64 {
        self.first + self.started.elapsed().as_millis() as i64
    }

    /// Waits until the clock shows `at`; not at all when it already does.
    pub async fn until(&self, at: i64) {
        self.pass(at - self.now()).await;
    }

    /// Waits for `ms` milliseconds.
    pub async fn pass(&self, ms: i64) {
        if ms > 0 {
            tokio::time::sleep(Duration::from_millis(ms as u64)).await;
        }
    }

    /// The clock as a context reads it.
    pub fn read(self: &Arc<Self>) -> Clock {
        let clock = self.clone();
        Arc::new(move || clock.now())
    }
}
