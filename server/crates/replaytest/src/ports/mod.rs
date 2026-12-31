//! Recorded calls of the services that work through a source provider, a runner and trackers.
//!
//! These recordings hold more than the others: whom the provider let write and what it changed meanwhile, the runner's
//! answers with what it told the step, and what the trackers can do. And their services ask several things at once, so a
//! question is answered by the first recorded answer to the same question that was not given yet, instead of by the next
//! one. Everything else is compared as [`replay`](crate::replay()) does.
//!
//! ```ignore
//! static FIXTURE: LazyLock<Fixture> = LazyLock::new(|| Fixture::read(include_bytes!("../../testdata/recorded.json.gz"), RULES));
//!
//! let differences = ports::replay(&FIXTURE, |case| FIXTURE.is_canonical(case), call).await;
//! assert!(differences.is_empty(), "{}", differences.join("\n"));
//!
//! async fn call(case: &Case, world: &World) -> Result<Answer> { .. }
//! ```
//!
//! A test of its own starts from one recorded call: [`World::start`] there, [`World::edit`] the records it began with,
//! add answers with [`Recording::expect`], and put a [`Bystander`] before the recording for what happens while the
//! provider answers or for a provider the test plays itself.

mod fixture;
mod recording;
mod runner;
mod source;
mod trackers;
mod world;

pub use fixture::{Call, Case, Fixture, Rules};
pub use recording::{Bystander, Question, Recording};
pub use trackers::Trackers;
pub use world::{Answer, Hooks, World, replay, without_provider_order};

use jsjson::{Object, Value};

/// The value's JSON with the members of every object in the order of their names, so that two values which differ in the
/// order of members only read the same.
pub fn sorted_json(value: &Value) -> String {
    sorted(value).to_json()
}

fn sorted(value: &Value) -> Value {
    match value {
        Value::Array(items) => items.iter().map(sorted).collect(),
        Value::Object(object) => {
            let mut members: Vec<_> = object.iter().collect();
            members.sort_unstable_by_key(|(name, _)| *name);
            members.into_iter().map(|(name, value)| (name, sorted(value))).collect::<Object>().into()
        }
        value => value.clone(),
    }
}
