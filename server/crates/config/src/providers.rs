//! The providers of repositories that connections reach.

use std::sync::Arc;

use base::Result;
use connectors::providerhttp::Client;
use connectors::source::{Port, Providers};
use cstore::Provider;
use domain::Code;
use persistence::Settings;

/// GitHub connections go through `http` and clone from github.com and the hosts of the origins; CodeCommit connections go
/// to the AWS origins with the component's own credentials, which only assume the roles of the connections.
pub(crate) async fn source_providers(
    http: Arc<Client>,
    origins: &[String],
    settings: &Settings,
) -> Result<Providers> {
    let mut hosts = vec!["github.com".to_owned()];
    for origin in origins.iter().filter_map(|origin| uri::parse(origin).ok()) {
        let host = origin.hostname().into_owned();
        if !hosts.contains(&host) {
            hosts.push(host);
        }
    }
    let aws = match settings.aws() {
        Some(aws) => aws.clone(),
        None => awsconf::load(None).await,
    };
    let (Some(credentials), Some(http_client)) = (aws.credentials_provider(), aws.http_client()) else {
        return Err(Code::NotReady)?;
    };
    let github = forge::Connector::new(http, git::Repository::new(hosts));
    let codecommit = codecommit::Source::new(origins.to_vec(), credentials, http_client);
    let adapters: [(Provider, Arc<dyn Port>); 2] =
        [(Provider::Github, Arc::new(github)), (Provider::Codecommit, Arc::new(codecommit))];
    Ok(Providers::new(adapters))
}
