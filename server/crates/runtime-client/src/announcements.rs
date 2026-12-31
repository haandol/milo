//! The announcement of a committed change.

use std::fmt;
use std::sync::Arc;

use aws_sdk_eventbridge::Client;
use aws_sdk_eventbridge::types::PutEventsRequestEntry;
use awsconf::SdkConfig;
use base::{Error, Result};
use ctx::Ctx;
use futures::FutureExt;
use futures::future::BoxFuture;
use jsjson::obj;
use ports::{CONTROL_EVENT_SOURCE, CONTROL_EVENT_TYPE};

/// Announces a committed change. Nothing is lost with an announcement: the change is committed, and the scheduled pass
/// finds it.
pub type Announce = Arc<dyn Fn(&Ctx) -> BoxFuture<'_, Result<()>> + Send + Sync>;

/// The event bus did not accept the announcement. What the provider said stays out of it: it may carry the provider's
/// detail.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct NotAnnounced;

impl fmt::Display for NotAnnounced {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("the change announcement was not accepted")
    }
}

impl std::error::Error for NotAnnounced {}

/// Announces the changes of the installation named `namespace` on the default event bus, which that installation's change
/// rule delivers to its dispatcher as a pass of one tick. The announcement names the installation, so that another one in
/// the same account and Region runs no pass for it; it carries nothing else and grants nothing, for the pass reads what
/// to do from the canonical store. An announcement the bus does not accept fails with [`NotAnnounced`].
pub fn change_announcer(config: &SdkConfig, namespace: &str) -> Announce {
    let client = Client::new(config);
    let entry = PutEventsRequestEntry::builder()
        .source(CONTROL_EVENT_SOURCE)
        .detail_type(CONTROL_EVENT_TYPE)
        .detail(obj! { "version" => 1, "namespace" => namespace }.to_json())
        .build();
    Arc::new(move |ctx| {
        let request = client.put_events().entries(entry.clone());
        async move {
            match ctx.run(request.send()).await {
                Ok(Ok(answer)) if answer.failed_entry_count() == 0 => Ok(()),
                _ => Err(Error::new(NotAnnounced)),
            }
        }
        .boxed()
    })
}
