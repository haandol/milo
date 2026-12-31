use cruntime::RuntimeObservationPhase;
use cstore::Limits;

/// The range and default of a factory setting; an integer setting is valid only inside it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Bounds {
    pub default: i64,
    pub min: i64,
    pub max: i64,
}

impl Bounds {
    /// Whether the value lies inside the bounds, both ends included.
    pub const fn within(self, value: i64) -> bool {
        self.min <= value && value <= self.max
    }
}

/// How long a model process may write nothing before it is stalled and its round stops.
pub const STALL_MS: i64 = 5 * 60 * 1000;

/// The most active minutes a definition may set: the service capacity, never an unbounded allowance.
pub const FACTORY_MAX_ACTIVE_MINUTES: i64 = 480;

/// How many turns one round of a factory definition may take.
pub const FACTORY_TURNS: Bounds = Bounds { default: 20, min: 1, max: 50 };

/// The stall time a factory definition may set (see [`STALL_MS`]).
pub const FACTORY_STALL_MS: Bounds = Bounds { default: STALL_MS, min: 60_000, max: 1_800_000 };

/// The time a factory definition gives Codex to answer a request of the runner.
pub const FACTORY_READ_TIMEOUT_MS: Bounds = Bounds { default: 5_000, min: 1_000, max: 60_000 };

/// The time limit a factory definition may set for each of its hooks.
pub const FACTORY_HOOK_TIMEOUT_MS: Bounds = Bounds { default: 60_000, min: 1_000, max: 600_000 };

/// The longest wait between retries a factory definition may set.
pub const FACTORY_RETRY_BACKOFF_MS: Bounds = Bounds { default: 300_000, min: 10_000, max: 3_600_000 };

/// A registered check's own time limit, Milo's key `timeoutMs` of a check: 1 second to 60 minutes, and 15 minutes for a
/// check that declares none, the time the baseline verification gives each check. The limit a check runs with is never
/// more than what remains of its round or run.
pub const CHECK_TIMEOUT_MS: Bounds = Bounds { default: 900_000, min: 1_000, max: 3_600_000 };

/// The time limit of a UI test's seed command, Milo's key `uiTest.seedSeconds`: 1 second to 5 minutes, and 1 minute for
/// a UI test that declares none.
pub const UI_TEST_SEED_SECONDS: Bounds = Bounds { default: 60, min: 1, max: 300 };

/// The most test accounts a UI test declares.
pub const UI_TEST_ACCOUNTS_MAX: usize = 5;

/// The longest username or password of a UI test's account, in code points. The accounts are local fixture values,
/// never secrets.
pub const UI_TEST_FIXTURE_MAX: usize = 200;

/// The grace a stopped execution has to end after it is told to stop.
pub const TERMINATION_GRACE_MS: i64 = 30_000;

/// How many re-plans a change run may make after its first plan.
pub const REPLAN_LIMIT: i64 = 3;

/// The directory of an evaluation workspace that holds the probe files; it never appears in a candidate change.
pub const EVALUATION_DIRECTORY: &str = ".milo-evaluation/";

/// The steps a running execution reports, in order: planning, modifying code, running the registered checks, and
/// evaluating independently.
pub const RUNTIME_PHASES: [RuntimeObservationPhase; 4] = [
    RuntimeObservationPhase::Planning,
    RuntimeObservationPhase::Modifying,
    RuntimeObservationPhase::Checking,
    RuntimeObservationPhase::Evaluating,
];

/// Where a project defines its Milo factory: its prompt template, checks and required CI.
pub const FACTORY_PATH: &str = "MILO.md";

/// The product's limits, which a limit written empty returns to. Their token limit is [`DEFAULT_TOKEN_LIMIT`], which a
/// limits record without one also has.
pub const DEFAULT_LIMITS: Limits = Limits { active_ms: 240.0 * 60.0 * 1000.0, rounds: 20.0, tokens: None };

/// The total tokens an allowance without a token limit of its own may record.
pub const DEFAULT_TOKEN_LIMIT: i64 = 40_000_000;

/// The most tokens a limit may allow: the service capacity, never an unbounded allowance.
pub const MAX_TOKEN_LIMIT: i64 = 200_000_000;

/// The wait before the first retry after an infrastructure failure.
pub const RETRY_BASE_MS: i64 = 10_000;
