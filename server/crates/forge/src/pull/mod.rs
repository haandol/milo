//! A pull request as the provider reports it.

mod github;
mod gitlab;

use base::Result;
use connectors::source::is_digits;
use cstore::RemotePull;
use domain::{Code, ensure};

use crate::api::Api;

impl Api<'_> {
    /// The pull request (merge request) with this number, with its files, checks, approvals and what a merge depends on.
    pub async fn pull(&self, id: &str) -> Result<RemotePull> {
        ensure(is_digits(id), Code::InvalidInput)?;
        if self.is_github() { self.github_pull(id).await } else { self.gitlab_pull(id).await }
    }
}
