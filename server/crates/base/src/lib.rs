//! What every layer of the server shares: errors that keep their causes ([`Error`]) and the system clock.

mod error;

pub use error::{Error, Result, ResultExt, Shared};

/// The milliseconds since the epoch of the system clock.
#[expect(clippy::disallowed_methods, reason = "the one clock the servers give their decisions and records")]
pub fn system_now() -> i64 {
    match std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH) {
        Ok(since) => since.as_millis() as i64,
        Err(before) => -(before.duration().as_millis() as i64),
    }
}
