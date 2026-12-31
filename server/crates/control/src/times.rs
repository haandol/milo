//! The leases and the times of the control plane.

use std::time::Duration;

/// The lease a tick holds while its own steps run; the resident worker holds the same one as long as it runs.
pub const CONTROLLER_LEASE: &str = control_loop::LEASE_NAME;

/// The lease the work that ticks start beside themselves (control jobs, reads of factory definitions, ticket write-back)
/// holds while it runs, without the controller lease. Only one process runs such work at a time, and only a process that
/// takes this lease recovers the jobs an ended one left, while the ticks of every process go on beside it.
pub const BACKGROUND_LEASE: &str = "controller-background";

/// The lease a scheduled pass holds while it runs, for what the tracker reads beside its ticks land: neither a tick nor
/// the work beside the ticks of another process holds those writes back, and they hold back neither. A pass that cannot
/// take it, and one a notification starts, writes what its reads landed in its next tick instead.
pub const READS_LEASE: &str = "controller-reads";

/// How long each acquisition or renewal of a lease holds it.
pub const LEASE_MS: i64 = 60_000;

/// How often a held lease is renewed.
pub const RENEW_EVERY: Duration = Duration::from_secs(10);

/// How long a tick waits for the controller lease while another tick holds it, such as one an announcement started, which
/// holds it for its own steps only.
pub const LEASE_WAIT_MS: i64 = 30_000;

/// How often a tick asks for the controller lease again while it waits for it.
pub const LEASE_RETRY_MS: i64 = 250;

/// How long, in all, a pass that has no tick left to run lets the work beside its ticks go on, before it detaches what can
/// continue later and waits for the rest to end.
pub const DISPATCH_PASS_MS: i64 = 120_000;

/// The schedule's interval: EventBridge Scheduler starts a pass this often. No project is polled more often, so a
/// scheduled pass runs only the ticks due by its instant and ends.
pub const SCHEDULE_MS: i64 = 60_000;

/// How long before the next scheduled pass a pass ends at the latest, with the reads and the work beside its ticks. Its
/// telemetry and the release of its leases then come before the schedule invokes the dispatcher again, which has a reserved
/// concurrency of one. It is also how late after its instant the next pass's first tick, which judges stops, may come.
pub const HANDOFF_MS: i64 = 5_000;

/// How often, at least, work that has to stop is judged beside a tick that holds the lease for long, and by a pass that
/// waits for the work beside its ticks.
pub const BUSY_JUDGE_MS: i64 = 10_000;

/// How long an execution nothing followed runs before it is ended: its run stopped while the work kept running.
pub const ORPHAN_AGE_MS: i64 = 5 * 60_000;

/// How long work told to stop has before its stop is judged unconfirmed, and how long a process lets its jobs drain as it
/// closes.
pub const TERMINATION_GRACE_MS: i64 = 30_000;

/// How long a pass waits for the event bus to take its announcement.
pub const ANNOUNCE_WAIT: Duration = Duration::from_secs(2);

/// How many steps a conductor takes before it hands its run to a new one: well inside the history limit of a Standard
/// execution, 25,000 events at about nine a step.
pub const HANDOVER_STEPS: i64 = 2_000;

/// How long a pass lets what its tick started and what answers at once land, before it decides how long it waits.
pub const LANDING_WAIT: Duration = Duration::from_millis(50);
