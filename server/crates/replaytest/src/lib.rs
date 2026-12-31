//! Makes recorded calls of a service again and compares what comes of them. Only tests depend on it.
//!
//! A [`Fixture`] holds calls that were once recorded: each names the records it started from, the time, the project
//! credentials, what the source provider answered, and then its answer or failure, the records it left and the audit
//! entries it wrote. [`replay()`] makes them again, each on a store that holds those records, and answers how the outcome
//! differs. The ids that a call draws at random are other ones than the recorded, so they are matched first
//! ([`RenamedIds`]); everything else must be the same byte for byte.
//!
//! ```ignore
//! static FIXTURE: LazyLock<Fixture> = LazyLock::new(|| Fixture::read(include_bytes!("../../testdata/recorded.json.gz")));
//!
//! #[tokio::test(flavor = "multi_thread")]
//! async fn every_call_answers_and_writes_as_recorded() {
//!     let every = |_: &Case| true;
//!     let with_basis = |all| Dependencies { decision_basis: Some(Arc::new(relevant_decision_basis)), ..all };
//!     let differences = replay(&FIXTURE, every, with_basis, call).await;
//!     assert!(differences.is_empty(), "{}", differences.join("\n"));
//! }
//!
//! async fn call(case: &Case, world: &World) -> Result<Answer> {
//!     let projects = projects_of(world);
//!     match &*case.call {
//!         "revise" => Ok(Answer::given(projects.revise(&world.ctx, case.actor_id(), ..).await?.raw())),
//!         ..
//!     }
//! }
//! ```
//!
//! A test of its own, such as a race, starts from one recorded call: [`Fixture::find`] it, change its copy where the
//! test differs, [`World::start`] there, and let [`RecordedSource::during`] run what happens while the provider answers.
//! A suite whose calls have more ports than these compares with the same parts: [`on_threads`], [`World::on`],
//! [`World::records`], [`RenamedIds::between`], [`Records::differences`] and [`World::audits`]. The services that publish,
//! merge and run work are recorded with all of their ports: [`ports`] makes those calls again.

mod fixture;
pub mod ports;
mod records;
mod renamed_ids;
mod replay;
mod source;
mod world;

pub use fixture::{Case, Fixture, KINDS, RecordedAudit, RecordedHook, RecordedSecret, SourceCall, unzipped};
pub use records::Records;
pub use renamed_ids::RenamedIds;
pub use replay::{Answer, failure, on_threads, replay};
pub use source::{RecordedSource, probe_result};
pub use world::{HookCalls, Time, World};
