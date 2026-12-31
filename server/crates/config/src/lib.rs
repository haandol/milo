//! Assembles the API's platform from a component's environment: the canonical store and the job artifacts (see
//! [`persistence`]), the source providers and the trackers over the provider origins, the Code Runtime's transport and
//! runner, the operator telemetry and the operational log, and the services composed over them. Production has no local
//! fallback: a missing or invalid setting is `not_ready`.
//!
//! | Variable | What it sets |
//! | --- | --- |
//! | `MILO_PROVIDER_ORIGINS` | the provider origins Milo may reach, separated by commas ([`DEFAULT_PROVIDER_ORIGINS`]) |
//! | `MILO_CONCURRENCY` | the installation's concurrent work, which also bounds the runtime sessions that serve it |
//! | `MILO_DAILY_TOKEN_LIMIT` | the installation's rolling 24-hour token cap, past which no new work is assigned |
//! | `MILO_PUBLIC_URL`, or the record `MILO_PUBLIC_URL_PARAMETER` names | the installation's address, https in production |
//! | `MILO_CANARY_PROJECT` | the project of the factory canary; empty for none |
//! | `MILO_INPUT_TOKEN_PRICE`, `MILO_CACHED_INPUT_TOKEN_PRICE`, `MILO_OUTPUT_TOKEN_PRICE` | USD per million tokens |
//! | `MILO_RUNTIME_HOUR_PRICE` | USD per hour of the Code Runtime's active time |
//! | `MILO_NAMESPACE` | the deployment's namespace, which its alarms and its telemetry are named after |
//! | `MILO_TELEMETRY` | `off` keeps production from exporting to CloudWatch; a local installation never does |
//!
//! A run's cost is estimated at the prices when it ends. They have no defaults, and an empty one is not set.
//!
//! Production calls the Code Runtime `MILO_RUNTIME_ARN`, or the one the record `MILO_RUNTIME_ARN_PARAMETER` names, at
//! `MILO_RUNTIME_QUALIFIER`, running `MILO_RUNTIME_REVISION`. Elsewhere it is the development host at `MILO_RUNTIME_URL`
//! (`http://127.0.0.1:8086` by default), whose control token is `MILO_RUNTIME_CONTROL_TOKEN`, in the file that
//! `MILO_RUNTIME_CONTROL_TOKEN_FILE` names, or in `runtime-token` in the data directory.

mod component;
mod operations;
mod providers;
mod settings;
mod transport;

#[doc(hidden)]
pub use component::assemble;
pub use component::{Options, Platform, load};
pub use operations::Output;
pub use settings::DEFAULT_PROVIDER_ORIGINS;

#[cfg(test)]
mod component_tests;
#[cfg(test)]
mod settings_tests;
