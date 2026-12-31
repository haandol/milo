//! The trackers Milo ships: GitHub issues, Jira, Linear and CloudWatch alarms, each an adapter of the event connector. A
//! tracker is added by writing its adapter and listing it in [`adapters`].

mod api;
mod cloudwatch;
mod github;
mod jira;
mod linear;
mod recent;
mod tracker;

#[cfg(test)]
mod recent_tests;

use std::sync::Arc;

use base::Result;
use connectors::providerhttp::Client;
use events::{Adapter, Connector};

pub use cloudwatch::Cloudwatch;
pub use github::Github;
pub use jira::Jira;
pub use linear::Linear;

/// The adapters of the shipped trackers. All but CloudWatch's, which goes through the AWS SDK, send their requests with
/// `http`.
pub fn adapters(http: &Arc<Client>) -> Vec<Box<dyn Adapter>> {
    vec![
        Box::new(Github::new(http.clone())),
        Box::new(Jira::new(http.clone())),
        Box::new(Linear::new(http.clone())),
        Box::new(Cloudwatch::default()),
    ]
}

/// The event connector over the shipped trackers, whose origins `http` may reach.
pub fn connector(http: Arc<Client>) -> Result<Connector> {
    let adapters = adapters(&http);
    Connector::new(http, adapters)
}
