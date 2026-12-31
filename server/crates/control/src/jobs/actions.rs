//! The operations the jobs run.

use async_trait::async_trait;
use automation::{PolicyRef, ValidationStep};
use base::Result;
use cstore::{ControlAction, ControlJob, User};
use ctx::Ctx;
use domain::Code;
use jsjson::{Value, obj};
use profile::OntologyAdoption;
use services::Services;

/// Runs the operation a job asks for.
#[async_trait]
pub trait JobActions: Send + Sync {
    /// Runs the operation of an authorized job for its actor and answers what the job records as its result. Only a
    /// validation goes by the step: it records its progress there and lets go of its review once the step ends.
    async fn perform(&self, ctx: &Ctx, actor: &User, job: &ControlJob, step: &ValidationStep) -> Result<Value>;
}

#[async_trait]
impl JobActions for Services {
    async fn perform(&self, ctx: &Ctx, actor: &User, job: &ControlJob, step: &ValidationStep) -> Result<Value> {
        let (project_id, id) = (&job.project_id, &job.target_id);
        // The job's authorization refused one without a revision its action needs.
        let revision = || job.expected_revision.ok_or(Code::InvalidInput);
        let result = match job.action {
            ControlAction::BaselineAdopt => {
                self.baselines.adopt(ctx, &actor.id, project_id, id, revision()?).await?.object().clone()
            }
            ControlAction::OntologyAdopt => {
                let adoption = OntologyAdoption::Meaning;
                let adopted =
                    self.baselines.adopt_ontology(ctx, &actor.id, project_id, id, revision()?, adoption).await?;
                adopted.object().clone()
            }
            ControlAction::BaselinePublish => {
                self.delivery.publish_baseline(ctx, actor, project_id, id, revision()?).await?.object().clone()
            }
            ControlAction::PullClassify => {
                self.automation.classify(ctx, actor, project_id, id).await?.object().clone()
            }
            ControlAction::PolicyValidate => {
                let (id, project_id) = (id.clone(), project_id.clone());
                let policy = PolicyRef { id, project_id, revision: revision()? };
                let validated = self.automation.validate(ctx, actor, &policy, &job.example_ids, Some(step)).await?;
                validated.object().clone()
            }
            ControlAction::PullMerge => self.automation.merge(ctx, actor, project_id, id).await?.object().clone(),
            ControlAction::RunPublish => {
                self.delivery.publish_run(ctx, actor, project_id, id).await?.object().clone()
            }
            ControlAction::EventsPoll => {
                let count = self.intake.poll(ctx, &actor.id, id, None, None).await?;
                obj! { "count" => count as f64 }
            }
        };
        Ok(result.into())
    }
}
