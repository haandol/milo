use cstore::{Goal, ProfileFactoryMetrics, Tension};
use domain::Bounds;

/// The definition of the loop that improves the factory itself: the format and the adoption rules of `MILO.md`
/// ([`domain::FACTORY_PATH`]).
pub const LOOP_PATH: &str = ".milo/factory/MILO.md";

/// How often a project's tracker is polled.
pub const POLL_MS: Bounds = Bounds { default: 60_000, min: 60_000, max: 600_000 };

/// How long one turn of Codex may take.
pub const TURN_TIMEOUT_MS: Bounds = Bounds { default: 3_600_000, min: 60_000, max: 3_600_000 };

/// The days over which a loop's metrics are measured.
pub const METRIC_WINDOW_DAYS: Bounds = Bounds { default: 7, min: 1, max: 90 };

/// The most work the service runs at once for a project, and the cap of every concurrency setting.
pub const MAX_CONCURRENCY: i64 = 50;

/// The most rounds a definition may set: the service capacity, never an unbounded allowance.
pub const MAX_ROUNDS: i64 = 100;

/// The most language tools a definition declares.
pub const TOOLS_MAX: usize = 10;

/// How many problems a refused definition reports at most.
pub const PROBLEMS_MAX: usize = 20;

/// The longest body of a definition, in UTF-16 code units.
pub const BODY_MAX: usize = 100_000;

/// The goal and the tension both loops measure when a definition names none.
pub const DEFAULT_METRICS: ProfileFactoryMetrics = ProfileFactoryMetrics {
    goal: Goal::CompletionRate,
    tension: Tension::Cost,
    window_days: METRIC_WINDOW_DAYS.default as f64,
};

pub(crate) const CONCURRENCY: Bounds = Bounds { default: MAX_CONCURRENCY, min: 1, max: MAX_CONCURRENCY };

/// The key of the concurrency limits by ticket state in the section `agent`.
pub(crate) const BY_STATE: &str = "max_concurrent_agents_by_state";
