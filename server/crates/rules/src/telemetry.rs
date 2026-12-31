//! The names of the OpenTelemetry metrics and traces Milo exports about its own work, and the CloudWatch alarm metrics
//! its operational alarms watch, which it writes as Embedded Metric Format lines. Every attribute of them is a fixed
//! identifier or a value from a closed set: no request text, person, repository content, secret, model output or
//! provider error ever becomes one. Export is evidence for operators only and never gates work.

mod alarms;

use sha2::{Digest, Sha256};

pub use alarms::{AlarmMetric, AlarmMetrics, alarm_metrics_document};

schemaset::text_enum! {
    /// A metric Milo exports about its own work.
    pub enum Metric {
        /// Gauge: runs queued, running or awaiting an external result now.
        InFlight = "milo.factory.in_flight",
        /// Gauge: runs awaiting a user's confirmation, requests awaiting a decision or clarification, and open pull
        /// requests awaiting review, short of reviewers, or whose current head's failing required CI or target-branch
        /// integration Milo left to people.
        AwaitingHuman = "milo.factory.awaiting_human",
        /// Delta sum: Milo pull requests observed as merged.
        Merged = "milo.pulls.merged",
        /// Delta sum: code-modification runs, once each when their first round ended, by whether it passed every check.
        FirstRound = "milo.runs.first_round",
        /// Delta sum: run ends by kind and outcome, each counted once by the write that records it, whichever path ends
        /// the run; a resumed run that ends again counts again.
        Finished = "milo.runs.finished",
        /// Delta sum: required CI Milo recorded flaky on a pull request's head, once per record.
        FlakyCi = "milo.ci.flaky",
        /// Delta sum: run spans Milo exported.
        Spans = "milo.spans.exported",
    }
}

/// A run's trace, 32 lowercase hex digits: its execution spans and its rounds' agent traces share it, and its
/// operational log lines name it, so a run's logs and traces find each other.
pub fn run_trace_id(run_id: &str) -> String {
    let id = Sha256::digest(jsjson::obj! { "trace" => run_id }.to_json());
    hex::encode(&id[..16])
}

/// The span of a run's root, 16 lowercase hex digits of the run's id alone, so every process names the same root: its
/// execution segments' spans and its rounds' agent spans are its children.
pub fn run_root_span_id(run_id: &str) -> String {
    let id = Sha256::digest(jsjson::obj! { "root" => run_id }.to_json());
    hex::encode(&id[..8])
}
