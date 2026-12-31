//! The control service's own facts of a pull request, which a tier is synthesized from.

use std::collections::HashSet;

use base::Result;
use cruntime::RuntimeSnapshot;
use cstore::{
    BusinessVerificationScenarioEvidence, FactoryGoal, FileChange, Importance, Operation, OperationKind, Profile,
    Project, Pull, PullReview, RemotePull, Run, RunKind, RunStatus, TierFacts, TierFactsBehaviors, TierRubric,
};
use ctx::Ctx;
use domain::verification_strength;
use factory::read_yaml;
use jsjson::{Object, obj};
use profile_domain::parse_definition;
use projects::may_have_applied;
use records::{Entry, listed, required};
use review_domain::{FactInput, Readers, business_verification_passed, review_facts};

use crate::automation::Automation;

/// Why the perspectives read from the diff stay unknown; the provider's error is not recorded.
const SNAPSHOT_UNREAD: &str = "변경 조회에 실패했습니다.";

/// A change whose facts are read, and what is known of it already.
pub(crate) struct Judged<'a> {
    pub remote: &'a RemotePull,
    pub rubric: Option<&'a TierRubric>,
    /// The run that delivered the change; None for a validation case.
    pub delivered: Option<&'a Run>,
    pub assessment: Option<&'a PullReview>,
    pub behaviors: &'a TierFactsBehaviors,
    /// What the CI repair rounds of the pull request changed on its branch.
    pub repaired: &'a [FileChange],
}

impl Automation {
    /// The control service's facts for one remote state.
    ///
    /// A state whose snapshots cannot be read has facts whose perspectives read from the diff stay unknown, with the failed
    /// read as their reason. The meaning a pending re-evaluation leaves open stays unconfirmed. The facts fix the project's
    /// verification strength for reviewers to see; once a check declares its kind, a missing static check or test keeps the
    /// verification perspective above low.
    pub(crate) async fn facts(&self, ctx: &Ctx, project: &Project, judged: &Judged<'_>) -> Result<TierFacts> {
        let remote = judged.remote;
        let (base, head, unread) = self.snapshots(ctx, project, remote).await?;
        let baseline = self.baseline(ctx, project).await?;
        let profile = required::<Profile>(ctx, &*self.context.store, &project.profile_id).await?.value;
        let state = self.inputs.ontology_state(ctx, project, remote).await?;
        let harness_paths: Vec<String> =
            baseline.into_iter().flat_map(|baseline| baseline.changes).map(|change| change.path).collect();
        let analysis = judged.delivered.and_then(|run| run.analysis_snapshot.get());
        let assessment = judged.assessment;
        let input = FactInput {
            remote,
            base: &base,
            head: &head,
            rubric: judged.rubric,
            harness_paths: &harness_paths,
            ontology: state.ontology.as_ref(),
            work_scope: analysis.and_then(|analysis| analysis.work_scope.as_ref()),
            behaviors: judged.behaviors,
            checks: &profile.checks,
            required_ci: &profile.required_ci,
            similar: assessment.map_or(&[], |assessment| &assessment.similar),
            weakening_evidence: assessment.map_or(&[], |assessment| &assessment.weakening.evidence),
            defects: assessment.map_or(&[], |assessment| &assessment.defects),
            ontology_ready: state.is_ready(),
            delivered: judged.delivered.map_or(&[], |run| &run.changes),
            repaired: judged.repaired,
            unread,
        };
        let readers = Readers {
            yaml: &|text| read_yaml(text),
            definition: &|text| parse_definition(text, FactoryGoal::Product).ok().map(|parsed| parsed.definition),
        };
        let mut facts = review_facts(&input, readers);
        facts.verification_strength = Some(verification_strength(&profile.checks));
        // While the adopted model waits for its re-evaluation, no current meaning establishes importance.
        if state.is_unconfirmed {
            facts.boundaries.importance = Importance::Unknown;
            facts.boundaries.unconfirmed = Some(true);
        }
        Ok(facts)
    }

    /// The trees of the target and the head, and why they are empty when one of them could not be read.
    async fn snapshots(
        &self,
        ctx: &Ctx,
        project: &Project,
        remote: &RemotePull,
    ) -> Result<(RuntimeSnapshot, RuntimeSnapshot, Option<&'static str>)> {
        let credential = self.credential(ctx, project).await?;
        let source = self.source()?;
        let base = source.snapshot(ctx, &project.connection, &credential, &remote.base_sha).await;
        let head = source.snapshot(ctx, &project.connection, &credential, &remote.head_sha).await;
        Ok(match (base, head) {
            (Ok(base), Ok(head)) => (base, head, None),
            _ => {
                let unread = |sha: &str| RuntimeSnapshot { sha: sha.to_owned(), ..RuntimeSnapshot::default() };
                (unread(&remote.base_sha), unread(&remote.head_sha), Some(SNAPSHOT_UNREAD))
            }
        })
    }

    /// What the CI repair rounds of the pull request changed on its branch; their CI and test changes stay weakening. A round
    /// whose result never went there, such as one whose checks failed, changed nothing of the pull request; one whose commit
    /// may be there counts until a read shows otherwise.
    pub(crate) async fn repaired_changes(&self, ctx: &Ctx, pull: &Pull) -> Result<Vec<FileChange>> {
        let store = &*self.context.store;
        let mut rounds = Vec::new();
        for run in listed::<Run>(ctx, store, Some(&pull.project_id)).await? {
            let Run { kind, status, pull_task, changes, .. } = run.value;
            let task = pull_task.filter(|task| kind == RunKind::PullRepair && task.pull_id == pull.id);
            rounds.extend(task.filter(|_| status == RunStatus::Completed).map(|task| (task.head_sha, changes)));
        }
        if rounds.is_empty() {
            return Ok(Vec::new());
        }
        let commits = listed::<Operation>(ctx, store, Some(&pull.project_id)).await?;
        let commits = commits.iter().map(|commit| &commit.value).filter(|commit| {
            commit.kind == OperationKind::CiRepair && commit.target_id == pull.id && may_have_applied(commit)
        });
        let repaired: HashSet<&str> = commits.filter_map(|commit| commit.intent.get()?.head.as_deref()).collect();
        rounds.retain(|(head, _)| repaired.contains(head.as_str()));
        Ok(rounds.into_iter().flat_map(|(_, changes)| changes).collect())
    }
}

/// How far the request's scenarios were executed on the pull request's head.
///
/// Scenario results cover only the change the delivered run's probes ran on: a head Milo integrated or repaired
/// afterwards, like a person's commit, is a different change until probes run on it. A scenario the evaluation accepted
/// without a fixed probe's receipts proving it keeps the verification perspective above low.
pub(crate) fn executed_behaviors(pull: &Pull, delivered: &Entry<Run>) -> TierFactsBehaviors {
    let run = &delivered.value;
    let scope = run.analysis_snapshot.get().and_then(|analysis| analysis.work_scope.as_ref());
    let scenarios = scope.map_or(&[][..], |scope| &scope.scenarios);
    let proved = pull.proved_head_sha.get().filter(|proved| !proved.is_empty());
    let is_proved_head = proved == Some(&pull.remote.head_sha);
    let covered = !scenarios.is_empty() && is_proved_head && business_verification_passed(delivered.object());
    let verified = run.business_verification.iter().filter(|_| covered).flat_map(|proof| &proof.scenarios);
    let unexecuted =
        verified.filter(|scenario| scenario.evidence != Some(BusinessVerificationScenarioEvidence::Executed));
    TierFactsBehaviors {
        assumed: None,
        covered,
        scenario_ids: scenarios.iter().map(|scenario| scenario.id.clone()).collect(),
        unexecuted: Some(unexecuted.map(|scenario| scenario.id.clone()).collect()),
    }
}

pub(crate) fn behaviors_object(behaviors: &TierFactsBehaviors) -> Object {
    obj! {
        "scenarioIds" => &behaviors.scenario_ids[..],
        "covered" => behaviors.covered,
        "unexecuted" => behaviors.unexecuted.as_deref().unwrap_or_default(),
    }
}
