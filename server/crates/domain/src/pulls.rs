schemaset::text_enum! {
    /// Where a provider identity's latest review of a pull request stands.
    pub enum ReviewStatus {
        Approved = "approved",
        ChangesRequested = "changes_requested",
        Dismissed = "dismissed",
    }
}

/// The latest review of one provider identity.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PullReview {
    pub identity: String,
    pub state: ReviewStatus,
    /// The commit the review was left on; None when the provider does not say.
    pub sha: Option<String>,
    pub bot: bool,
}

/// One commit of a pull request between its target and head.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PullCommit {
    pub sha: String,
    /// The provider account of the commit's author; None when the provider knows none.
    pub author_identity: Option<String>,
    pub author_email: Option<String>,
    pub bot: bool,
    /// The commit's parents in order; None when the provider names none.
    pub parents: Option<Vec<String>>,
}

/// Milo's CodeCommit approval rule as the provider holds it.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ApprovalRule {
    /// The approvals the rule needs: a whole number, as the rule's JSON states it.
    pub required: f64,
    pub members: Vec<String>,
    pub overridden: bool,
}

/// The reviews and commits of one pull request as the provider reports them: untrusted provider data used only to count
/// qualified approvals; none of it is an approval by itself.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct PullReviewState {
    pub head_sha: String,
    pub reviews: Vec<PullReview>,
    pub commits: Vec<PullCommit>,
    /// The identities the provider lists as requested reviewers or approval rule members.
    pub requested: Vec<String>,
    /// Milo's CodeCommit approval rule; None when there is none, as on every other provider.
    pub rule: Option<ApprovalRule>,
    /// Whether every list was read completely; otherwise the count cannot satisfy a merge.
    pub complete: bool,
}
