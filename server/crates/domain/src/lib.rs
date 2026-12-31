//! Milo's pure domain rules and the constants the server and the work runtime share: the categories of public
//! failures, the bounds and defaults of the factory settings, the rules that judge registered checks, external checks
//! and fixed probes, the classes of repository paths, the run statuses and writes the rules group, the order of the
//! review tiers, how ticket names compare, what a provider reports of a pull request's reviews, and the within-stage
//! workflow a frozen profile permits.
//!
//! Nothing here does I/O. The values the rules read and answer are the contract types.

mod check_kinds;
mod errors;
mod paths;
mod probe_text;
mod probes;
mod pulls;
mod request;
mod rules;
mod settings;
mod ui_accounts;
mod verification_strength;
mod workflow;

pub use check_kinds::*;
pub use errors::*;
pub use paths::*;
pub use probe_text::*;
pub use probes::*;
pub use pulls::*;
pub use request::*;
pub use rules::*;
pub use settings::*;
pub use ui_accounts::*;
pub use verification_strength::*;
pub use workflow::*;
