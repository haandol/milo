use std::sync::Arc;

use bytes::Bytes;
use connectors::providerhttp::Client;
use cstore::EventProvider;
use events::{Capabilities, Connector, Port};
use http::Request;
use trackers::Github;

fn client() -> Arc<Client> {
    let http = |_: Request<Bytes>| std::future::ready(Err(httpc::Error::unsent(base::err!("no provider"))));
    Arc::new(Client::new(Arc::new(http), vec!["https://api.github.com".into()], false))
}

#[test]
fn each_shipped_tracker_is_served_with_its_own_capabilities() {
    let github = Capabilities {
        creatable: true,
        intake: true,
        poll: true,
        tickets: true,
        reread: true,
        write_back: true,
        label_progress: true,
        ticket_review_section: true,
        ticket_review_label: true,
    };
    // The other ticket trackers show progress by their own states.
    let by_state = Capabilities { label_progress: false, ..github };
    // An alarm is no ticket: it is taken in and never read again, written or reviewed.
    let alarms = Capabilities { creatable: true, intake: true, poll: true, ..Capabilities::default() };
    let shipped = [
        (EventProvider::Github, github),
        (EventProvider::Jira, by_state),
        (EventProvider::Linear, by_state),
        (EventProvider::Cloudwatch, alarms),
    ];

    let connector = trackers::connector(client()).unwrap();
    for (provider, capabilities) in shipped {
        assert_eq!(connector.capabilities(provider), capabilities, "{provider:?}");
    }
    let served: Vec<EventProvider> =
        trackers::adapters(&client()).iter().map(|adapter| adapter.provider()).collect();
    assert_eq!(served, shipped.map(|(provider, _)| provider));
}

#[test]
fn a_second_adapter_for_github_is_refused() {
    let github = || Box::new(Github::new(client())) as _;
    assert!(Connector::new(client(), vec![github()]).is_ok());
    assert!(Connector::new(client(), vec![github(), github()]).is_err());
}
