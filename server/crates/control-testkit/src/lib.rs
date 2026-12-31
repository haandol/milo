//! The world the tests of the control plane run in: the composed services over a table of the test's own, external ports
//! that do as the test tells them, and one clock for all of it.
//!
//! # Time
//!
//! - A test runs in [`on_paused_clock`]: `#[test] fn it_does() { on_paused_clock(async || { .. }) }`. The clock of the
//!   services, [`TestClock`] and tokio's timers are the same paused clock. It stands still while a task runs or the test's
//!   table answers, and moves to the next instant something waits for once everything waits.
//! - So a test never polls or sleeps to let something settle: `clock.pass(1).await` ends once everything that needs no
//!   time went as far as it can, `clock.until(at).await` waits for an instant, and the records and the notes of the fakes
//!   say when something happened. What has to wait for the test instead waits at a [`Gate`].
//! - Only calls of a [`storetest::Table`] hold the clock still. A test whose code opens a connection of its own runs on the
//!   real clock, with `#[tokio::test]`.
//!
//! # The world
//!
//! - [`World::at`] begins with the records of a recorded call, at its instant, and [`World::new`] with none. Both answer
//!   None without a local DynamoDB, which skips the test: `let Some(world) = .. else { return }`. Their `configure` changes
//!   what the services are composed with, such as `|all| Dependencies { concurrency: 1, ..all }`, or a store that wraps
//!   `all.store` and observes, delays or refuses its calls.
//! - [`World::rewire`] changes the features the control loop drives, and `Application { runs, ..world.application() }`
//!   what a pass runs on. [`World::another`] is another process over the same records and ports.
//! - [`World::put`], [`World::edit`] and [`World::write`] write records past the control plane, and [`World::replay`] writes
//!   what a recorded test wrote between two of its calls.
//! - [`Dispatch`] is the dispatcher of a recorded test, whose ports answer as they answered that test whenever they are
//!   asked ([`Provider`]). [`Dispatch::schedule`] runs its passes as a deployment does, with what happens beside them, and
//!   answers when each ran.
//! - [`ConductedWork`] is work whose round goes on as passes come, and the conductor that may replace its first.
//!
//! # The ports
//!
//! [`FakeRunner`], [`FakeSource`], [`FakeTracker`], [`FakeConductors`], [`FakeLeases`] and [`RecordingTelemetry`] note what
//! they were asked. Each says what it answers by itself; a [`Hook`] of it answers in its place, at once or once a future of
//! the test ends. [`Repository`] answers a source with one repository, whose pull request a run publishes, and [`Reviews`]
//! answers a runner with the recorded reviews of a validation.
//!
//! # The recording
//!
//! [`recorded()`] is what tests of the control plane did once: every call with the records before and after it, the
//! questions it asked its ports with their answers, and its own answer. [`Recorded::case`] finds a test by a part of its
//! name, [`Case::call`] one of its calls, and [`Recorded::records`] the records a call began with or left.

mod answers;
mod clock;
mod conducted;
mod conductors;
mod dispatch;
mod events;
mod gate;
mod hook;
mod leases;
mod lines;
mod recorded;
mod records;
mod repository;
mod reviews;
mod runner;
mod source;
mod telemetry;
mod tracker;
mod world;

pub use answers::Provider;
pub use clock::{TestClock, on_paused_clock};
pub use conducted::ConductedWork;
pub use conductors::{FakeConductors, Started};
pub use dispatch::{Dispatch, Happening, JudgedRuns, Notice, Ran, Schedule, Scheduled};
pub use events::{MACHINE, execution_arn, execution_change, execution_end};
pub use gate::Gate;
pub use hook::Hook;
pub use leases::FakeLeases;
pub use lines::Lines;
pub use recorded::{Call, Case, PortCall, Recorded, recorded};
pub use records::{assert_holds, at, number_at, text_at};
pub use repository::Repository;
pub use reviews::Reviews;
pub use runner::{Assessment, Cancellation, FakeRunner, Sweep, Work};
pub use source::{FakeSource, SOURCE_OPERATIONS, SourceQuestion, json, read};
pub use telemetry::RecordingTelemetry;
pub use tracker::{FakeTracker, Poll, TicketQuestion, TicketRead, ticket};
pub use world::World;
