//! The business model that a ticket request's review waits for.

use cstore::{Baseline, Ontology, OntologyChangeKind, OntologyStatus, Project, Run, RunKind, RunStatus};
use jsjson::{Object, Value, obj};
use records::Entry;
use requests::{Reevaluation, latest_adoption, model_ready, renewable_relocation};

use crate::support::{Harness, record};

/// A recorded state with an adopted business model.
const ADOPTED: usize = 7;

#[tokio::test]
async fn a_ticket_review_waits_for_the_adopted_model_of_the_baseline() {
    let Some(harness) = Harness::of(ADOPTED, "").await else { return };
    let baselines = harness.list::<Baseline>().await;
    let baseline =
        baselines.into_iter().map(|baseline| baseline.value).find(|baseline| baseline.ontology_id.is_some());
    let baseline = &baseline.expect("a baseline with an adopted model");
    let project = &harness.record::<Project>(&baseline.project_id).await.value;
    let sha = baseline.adopted_sha.as_deref().expect("an adopted version");
    let ready = async |project: &Project, baseline: Option<&Baseline>, sha: &str| {
        model_ready(&harness.ctx, &*harness.store, project, baseline, sha).await.expect("an answer")
    };
    assert!(project.ontology_enabled);
    assert!(ready(project, Some(baseline), sha).await);
    assert!(!ready(project, Some(baseline), "another-source-version").await);
    let without_model = &Baseline { ontology_id: None, ..baseline.clone() };
    assert!(!ready(project, Some(without_model), sha).await);
    assert!(!ready(project, None, sha).await);
    let off = &Project { ontology_enabled: false, ..project.clone() };
    assert!(ready(off, Some(without_model), sha).await);

    let model_id = baseline.ontology_id.as_deref().expect("a model");
    let model = harness.record::<Ontology>(model_id).await;
    let put = async |record: Object| {
        let current = harness.record::<Ontology>(model_id).await;
        harness.put::<Ontology>(&record.with("revision", current.value.revision)).await;
    };
    let candidate = model.object().clone().with("status", OntologyStatus::Candidate.as_str());
    put(candidate.with("adoptedBy", Value::Null)).await;
    assert!(!ready(project, Some(baseline), sha).await, "no owner adopted the candidate");
    put(model.object().clone().with("adoptedBy", "")).await;
    assert!(!ready(project, Some(baseline), sha).await, "nobody is named as the one who adopted it");
    put(model.object().clone()).await;
    assert!(ready(project, Some(baseline), sha).await);
}

/// Only a finished re-evaluation whose candidate moves exactly the earlier adoption, without a question, renews it.
#[tokio::test]
async fn a_relocation_of_the_earlier_adoption_renews_it() {
    let Some(harness) = Harness::of(ADOPTED, "").await else { return };
    let (ctx, store) = (&harness.ctx, &*harness.store);
    let previous = latest_adoption(ctx, store, &harness.project_id().await).await.expect("an answer");
    let previous = previous.expect("an adopted model");
    let relocation = previous
        .object()
        .clone()
        .with("id", "candidate")
        .with("revision", 0)
        .with("status", OntologyStatus::Candidate.as_str())
        .with("adoptedBy", Value::Null)
        .with("changeKind", OntologyChangeKind::Relocation.as_str())
        .with("previousId", &previous.value.id);
    let generation = |status: RunStatus| -> Entry<Run> {
        let run: Run = record(obj! {
            "kind" => RunKind::Ontology.as_str(), "status" => status.as_str(), "resultId" => "candidate",
        });
        let body = jsjson::to_value(&run).expect("a run").to_json();
        Entry::read(body.into()).expect("a run")
    };
    let renews = async |status: RunStatus| {
        let reevaluation = Reevaluation { previous: previous.clone(), run: Some(generation(status)) };
        let renewed = renewable_relocation(ctx, store, &reevaluation).await.expect("an answer");
        renewed.is_some_and(|candidate| candidate.value.id == "candidate")
    };
    assert!(!renews(RunStatus::Completed).await, "no candidate is stored");
    let mut stored = harness.put::<Ontology>(&relocation).await;
    assert!(renews(RunStatus::Completed).await);
    assert!(!renews(RunStatus::Running).await);
    for (key, value) in [
        ("previousId", Value::from("another-model")),
        ("changeKind", OntologyChangeKind::Meaning.as_str().into()),
        ("uncertainties", [Value::from("Which one?")].into_iter().collect()),
    ] {
        let changed = relocation.clone().with(key, value).with("revision", stored.value.revision);
        stored = harness.put(&changed).await;
        assert!(!renews(RunStatus::Completed).await, "{key}");
    }
}
