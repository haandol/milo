//! The approval rules of a pull request. Milo owns one of them and leaves every other as it is.

use aws_sdk_codecommit::types::{ApprovalRule, Evaluation, PullRequest};
use base::Result;
use ctx::Ctx;
use jsjson::{Object, Value};

use crate::calls::read;
use crate::session::{Session, stated};

/// The name of Milo's own rule.
pub const TIER_RULE: &str = "milo-review-tier";

/// What a rule of the form Milo writes requires.
#[derive(Clone, Debug, PartialEq)]
pub struct Approvers {
    /// How many approvals: a whole number, as the rule's JSON states it.
    pub required: f64,
    /// Who may give them; nobody in particular when empty.
    pub members: Vec<String>,
}

impl Approvers {
    /// Reads the content of a rule; None for any other form.
    pub fn parse(content: &str) -> Option<Approvers> {
        let content = jsjson::parse(content).ok()?;
        let [statement] = content.member("Statements").as_array()? else { return None };
        let statement = statement.as_object()?;
        let required = statement.number("NumberOfApprovalsNeeded")?;
        if statement.string("Type")? != "Approvers" || required.fract() != 0.0 {
            return None;
        }
        let members = match statement.member("ApprovalPoolMembers") {
            Value::Undefined | Value::Null => Vec::new(),
            members => members.as_array()?.iter().map(|m| js::string(m).well_formed().into_owned()).collect(),
        };
        Some(Approvers { required, members })
    }

    /// The content of the rule that requires this.
    pub fn to_content(&self) -> String {
        let statement = Object::new().with("Type", "Approvers").with("NumberOfApprovalsNeeded", self.required);
        let statement = if self.members.is_empty() {
            statement
        } else {
            statement.with("ApprovalPoolMembers", self.members.as_slice())
        };
        Object::new().with("Version", "2018-11-08").with("Statements", [statement]).to_json()
    }

    /// Whether this is the same number of approvals by the same people, in whatever order they are listed.
    pub fn same(&self, other: &Approvers) -> bool {
        self.required == other.required
            && self.members.len() == other.members.len()
            && other.members.iter().all(|member| self.members.contains(member))
    }
}

/// Milo's own rule among those of a pull request.
pub fn tier_rule(rules: &[ApprovalRule]) -> Option<&ApprovalRule> {
    rules.iter().find(|rule| rule.approval_rule_name() == Some(TIER_RULE))
}

/// How many approvals the repository's own protection requires: every rule but Milo's, those of templates included. None
/// when one of them cannot be read.
pub fn protected_approvals(rules: &[ApprovalRule]) -> Option<f64> {
    let others = rules.iter().filter(|rule| rule.approval_rule_name() != Some(TIER_RULE));
    let mut required = others.map(|rule| Some(Approvers::parse(rule.approval_rule_content()?)?.required));
    required.try_fold(0.0, |most, required| Some(f64::max(most, required?)))
}

impl Session<'_> {
    /// Whether the rules of the pull request's current revision are met, or overridden; None when CodeCommit does not say,
    /// or does not say which revision that is.
    pub async fn evaluation(&self, ctx: &Ctx, id: &str, pull: &PullRequest) -> Result<Option<Evaluation>> {
        let Some(revision) = pull.revision_id() else { return Ok(None) };
        let call = self.codecommit.evaluate_pull_request_approval_rules().pull_request_id(id).revision_id(revision);
        let answer = read(ctx, || call.clone().send()).await?;
        Ok(stated(answer.evaluation, Evaluation::builder().build()))
    }
}
