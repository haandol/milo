//! The label and the comment that show Milo's review tier on a GitHub pull request.

use base::Result;
use connectors::source::{Authority, TierComment, is_digits};
use connectors::values::{item_child, item_member};
use cstore::RemotePull;
use domain::{Code, ensure};
use http::Method;
use js::encode_uri_component;
use jsjson::{Value, obj};
use reviewtier::{TIER_COMMENT_MARKER, Tier, is_tier_label, tier_label_name};

use crate::api::{Api, id, written};

impl Api<'_> {
    /// Adds the label of the tier when it is missing and removes every other tier label of Milo's; other labels are never
    /// touched. The head and the target must still be those the tier was judged for.
    pub async fn set_tier_label(
        &self,
        pull: &RemotePull,
        tier: Option<Tier>,
        authority: &dyn Authority,
    ) -> Result<()> {
        self.require_github()?;
        let current = self.pull(&pull.remote_id).await?;
        ensure(current.head_sha == pull.head_sha && current.base_sha == pull.base_sha, Code::Conflict)?;
        let wanted = tier.map(tier_label_name);
        let path = format!("{}/issues/{}/labels", self.repository(), pull.remote_id);
        authority.check(self.ctx).await?;
        if let Some(wanted) = wanted.as_ref().filter(|wanted| !current.labels.contains(wanted)) {
            self.write(Method::POST, &path, Some(obj! { "labels" => [wanted] }), authority).await?;
        }
        for label in &current.labels {
            if is_tier_label(label) && Some(label) != wanted.as_ref() {
                let path = format!("{path}/{}", encode_uri_component(label));
                self.write(Method::DELETE, &path, None, authority).await?;
            }
        }
        Ok(())
    }

    /// Changes the tier comment `comment_id` names in place, or posts one on the pull request, and answers its id.
    pub async fn upsert_tier_comment(
        &self,
        pull: &RemotePull,
        comment_id: Option<&str>,
        body: &str,
        authority: &dyn Authority,
    ) -> Result<String> {
        self.require_github()?;
        ensure(body.contains(TIER_COMMENT_MARKER), Code::InvalidInput)?;
        let (issues, body) = (format!("{}/issues", self.repository()), obj! { "body" => body });
        if let Some(comment) = comment_id.filter(|id| !id.is_empty()) {
            ensure(is_digits(comment), Code::InvalidInput)?;
            authority.check(self.ctx).await?;
            self.write(Method::PATCH, &format!("{issues}/comments/{comment}"), Some(body), authority).await?;
            return Ok(comment.into());
        }
        authority.check(self.ctx).await?;
        let path = format!("{issues}/{}/comments", pull.remote_id);
        let created = self.write(Method::POST, &path, Some(body), authority).await?;
        // The comment is posted, whatever the answer looks like.
        let id = created.member("id");
        let is_id = match id {
            Value::Number(_) => true,
            Value::String(id) => id.to_str().is_some_and(is_digits),
            _ => false,
        };
        ensure(is_id, Code::OutcomeUnknown)?;
        Ok(written(id))
    }

    /// Milo's tier comment. Anyone can paste its marker, so only one the connection's own account wrote is Milo's.
    pub async fn tier_comment(&self, pull: &RemotePull) -> Result<Option<TierComment>> {
        self.require_github()?;
        let viewer = self.viewer().await?;
        let path = format!("{}/issues/{}/comments", self.repository(), pull.remote_id);
        for comment in self.pages(&path).await? {
            let Some(body) = item_member(&comment, "body")?.as_js() else { continue };
            if body.contains(TIER_COMMENT_MARKER)
                && id(item_child(&comment, "user")?.member("id")).as_ref() == Some(&viewer)
            {
                let body = body.well_formed().into_owned();
                return Ok(Some(TierComment { id: written(comment.member("id")), body }));
            }
        }
        Ok(None)
    }
}
