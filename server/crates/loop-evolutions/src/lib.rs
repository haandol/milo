//! How a project's software factory improves itself: what its reviews keep finding, the bundles of changes they propose,
//! and the comparisons an execution-method change is activated by.
//!
//! - [`Evolutions`] runs session, workflow and pattern reviews, prepares their proposals as bundles, records the owners'
//!   confirmations and adopts a bundle as a whole.
//! - [`Benchmarks`] compares an improvement batch's profile candidate with the active profile, and says why it is not
//!   activated yet.
//! - What recurs: [`PatternFindings`] counts causes across requests, [`activated_batches`] and [`check_required_causes`]
//!   tell what an activated batch did not stop.
//! - What other features give it: [`ReviewRules`], [`ImprovementDelivery`] and the ports of [`EvolutionPorts`].

mod activated_candidates;
mod activation;
mod activation_problems;
mod analysis_preview;
mod benchmark_cases;
mod benchmark_results;
mod benchmarks;
mod confirmations;
mod enforcement;
mod evolutions;
mod pattern_reviews;
mod patterns;
mod ports;
mod preparation;

pub use benchmarks::{Benchmarks, ComparisonObserver, StartOptions};
pub use enforcement::{ActivatedBatch, activated_batches, check_required_causes};
pub use evolutions::Evolutions;
pub use pattern_reviews::PATTERN_MINUTES_MAX;
pub use patterns::{PatternFindings, PatternGroup, excluded_finding_object, pattern_review_id};
pub use ports::{EvolutionPorts, ImprovementDelivery, NewId, ReviewRules};
