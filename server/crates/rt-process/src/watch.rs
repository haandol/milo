//! How long the model process that runs now has written nothing, for the conductor step to judge a stall by.
//!
//! A watched process is a turn in progress or a one-shot model invocation; between turns, while checks run, no process
//! waits. The runtime never times a stall itself: the conductor step that follows the work reads the quiet time and,
//! once it reaches the run's stall time, orders the process stopped as stalled. The order stops only a process that
//! stayed quiet at least as long, so output written just before it arrived keeps the process running.

use std::fmt;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use tokio::time::Instant;

schemaset::text_enum! {
    /// What a watched model process did.
    pub enum Event {
        /// A model process began waiting for output.
        Waiting = "waiting",
        /// The waiting process wrote something.
        Output = "output",
        /// The process stopped waiting: its turn completed or it ended.
        Idle = "idle",
    }
}

type Report = Box<dyn Fn(Event) + Send + Sync>;
type Clock = Box<dyn Fn() -> Duration + Send + Sync>;
type Stop = Arc<dyn Fn(&Wait, Duration) + Send + Sync>;

/// The quiet time of the model process that waits now. Cloning shares it.
#[derive(Clone)]
pub struct Watch(Arc<Shared>);

struct Shared {
    /// Receives each event as it happens, under the lock of `state`.
    report: Option<Report>,
    /// The time since any fixed moment.
    now: Clock,
    state: Mutex<State>,
}

#[derive(Default)]
struct State {
    /// How many waits began, the last of which is the current one unless it ended.
    begun: u64,
    current: Option<Current>,
}

struct Current {
    stop: Stop,
    quiet_since: Duration,
}

/// One process's wait for output. It lasts until it is ended or a later one begins.
#[must_use = "the wait is ended by calling end"]
pub struct Wait {
    watch: Watch,
    number: u64,
}

impl Default for Watch {
    /// A watch on the monotonic clock.
    fn default() -> Watch {
        let start = Instant::now();
        Watch::with_clock(move || start.elapsed())
    }
}

impl Watch {
    /// A watch on a clock of its own, which tells the time since any fixed moment.
    pub fn with_clock(now: impl Fn() -> Duration + Send + Sync + 'static) -> Watch {
        Watch(Arc::new(Shared { report: None, now: Box::new(now), state: Mutex::default() }))
    }

    /// The watch of a child process that a parent mirrors: events go to `send` as they happen, but output at most once
    /// per interval and the last output of each interval always, so the parent's quiet time trails the child's by under
    /// an interval and never runs ahead of it. `send` must not call back into the watch. The watch is used inside a
    /// Tokio runtime.
    pub fn reported(send: impl Fn(Event) + Send + Sync + 'static, interval: Duration) -> Watch {
        let mirror = Arc::new(Mirror { send: Box::new(send), interval, window: Mutex::default() });
        let start = Instant::now();
        Watch(Arc::new(Shared {
            report: Some(Box::new(move |event| mirror.report(event))),
            now: Box::new(move || start.elapsed()),
            state: Mutex::default(),
        }))
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.0.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn emit(&self, event: Event) {
        if let Some(report) = &self.0.report {
            report(event);
        }
    }

    /// Records that a model process began waiting for output. `stop` ends the process as stalled; it is given the wait,
    /// to end it at once, and the order's minimum quiet time, and may be called again until the wait ended.
    pub fn begin(&self, stop: impl Fn(&Wait, Duration) + Send + Sync + 'static) -> Wait {
        let mut state = self.state();
        state.begun += 1;
        state.current = Some(Current { stop: Arc::new(stop), quiet_since: (self.0.now)() });
        self.emit(Event::Waiting);
        Wait { watch: self.clone(), number: state.begun }
    }

    /// Records that the waiting process wrote something; it does nothing while no process waits.
    pub fn output(&self) {
        if let Some(current) = &mut self.state().current {
            current.quiet_since = (self.0.now)();
            self.emit(Event::Output);
        }
    }

    /// How long the waiting process has written nothing, in whole milliseconds; None while no process waits.
    pub fn quiet(&self) -> Option<Duration> {
        self.state().current.as_ref().map(|current| self.quiet_time(current))
    }

    fn quiet_time(&self, current: &Current) -> Duration {
        let quiet = (self.0.now)().saturating_sub(current.quiet_since);
        Duration::from_millis(quiet.as_millis() as u64)
    }

    /// Stops the waiting process as stalled if it wrote nothing for at least `minimum`, and answers whether it did.
    pub fn stall(&self, minimum: Duration) -> bool {
        // The process's stop runs outside the lock, as it may end the wait.
        let (stop, wait) = {
            let state = self.state();
            let Some(current) = &state.current else { return false };
            if self.quiet_time(current) < minimum {
                return false;
            }
            (current.stop.clone(), Wait { watch: self.clone(), number: state.begun })
        };
        stop(&wait, minimum);
        true
    }
}

impl fmt::Debug for Watch {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Watch").field("quiet", &self.quiet()).finish()
    }
}

impl Wait {
    /// Ends the wait: the turn completed or the process ended. It does nothing once a later wait began or this one
    /// already ended.
    pub fn end(&self) {
        let mut state = self.watch.state();
        if state.begun == self.number && state.current.take().is_some() {
            self.watch.emit(Event::Idle);
        }
    }
}

/// Passes a watch's events on, output at most once per interval.
struct Mirror {
    send: Report,
    interval: Duration,
    window: Mutex<Window>,
}

/// The interval after an output that was sent.
#[derive(Default)]
struct Window {
    /// Tells the task of an interval that something else ended meanwhile to do nothing.
    number: u64,
    open: bool,
    /// Whether an output waits for the interval's end.
    held: bool,
}

impl Mirror {
    fn window(&self) -> MutexGuard<'_, Window> {
        self.window.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn report(self: &Arc<Self>, event: Event) {
        let mut window = self.window();
        if event != Event::Output {
            *window = Window { number: window.number + 1, open: false, held: false };
            (self.send)(event);
        } else if window.open {
            window.held = true;
        } else {
            window.open = true;
            (self.send)(event);
            tokio::spawn(self.clone().close_window(window.number));
        }
    }

    /// Sends the output an interval held back at its end and begins the next one, until one held none back.
    async fn close_window(self: Arc<Self>, number: u64) {
        loop {
            tokio::time::sleep(self.interval).await;
            let mut window = self.window();
            if window.number != number {
                return;
            }
            window.open = window.held;
            if !window.held {
                return;
            }
            window.held = false;
            (self.send)(Event::Output);
        }
    }
}
