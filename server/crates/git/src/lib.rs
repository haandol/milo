//! Reads and publishes repositories with the git command, only in bare repositories of the server's own.
//!
//! Git reads neither the system's nor the user's configuration, runs no hook, refuses the file protocol and follows no
//! redirect, so nothing a repository or a candidate configures is ever run. A connection's credential is in the
//! environment of the commands that talk to its remote and nowhere else.

mod command;
mod publication;
mod repository;
mod session;
mod snapshot;

#[doc(hidden)]
pub mod gittest;

#[cfg(test)]
mod command_tests;
#[cfg(test)]
mod session_tests;

pub use repository::Repository;
pub use snapshot::MAX_FILE_BYTES;
