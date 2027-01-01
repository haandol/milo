//! Which business models a finished generation makes reviewable.

use cstore::{Ontology, OntologyStatus, SourceVerdict};
use jsjson::{Object, Value};

use crate::recording::{accepted, is_of_kind, with_argument};
use crate::scene::Scene;

/// Accepts a recorded complete model as `edit` leaves it and answers what is stored. None skips the test.
async fn stored_model(edit: impl FnOnce(&mut Object)) -> Option<Ontology> {
    let complete = accepted("accept", |case| is_of_kind(case, "ontology") && !case.args.truthy("partial"));
    let case = with_argument(complete, "candidate", edit);
    let scene = Scene::start(&case).await?;
    scene.make(&case).await.expect("the acceptance");
    let recorded = scene.run(&case).await.text("resultId");
    let models: Vec<Ontology> = scene.listed().await;
    Some(models.into_iter().find(|model| model.id == recorded).expect("the run's model"))
}

fn first<'a>(of: &'a mut Object, list: &str) -> &'a mut Object {
    let items = of.get_mut(list).and_then(Value::as_array_mut).expect("a list");
    items.first_mut().and_then(Value::as_object_mut).expect("an item")
}

#[tokio::test(flavor = "multi_thread")]
async fn a_finished_model_with_a_part_without_evidence_is_incomplete() {
    let misquoted = stored_model(|candidate| {
        first(first(candidate, "concepts"), "evidence").set("quote", "Anyone may read orders.");
    });
    let Some(misquoted) = misquoted.await else { return };
    assert_eq!(misquoted.status, OntologyStatus::Incomplete);
    let concept = &*misquoted.concepts[0].id;
    assert!(
        matches!(&*misquoted.uncertainties, [part] if part.contains(concept)),
        "{concept}: {:?}",
        misquoted.uncertainties
    );

    let unconfirmed = stored_model(|candidate| {
        first(candidate, "concepts").set("sourceVerdict", "unconfirmed");
    });
    let Some(unconfirmed) = unconfirmed.await else { return };
    assert_eq!(unconfirmed.status, OntologyStatus::Incomplete);
    assert_eq!(unconfirmed.concepts[0].source_verdict, SourceVerdict::Unconfirmed);
}

/// The concepts alone are complete in both.
#[tokio::test(flavor = "multi_thread")]
async fn a_finished_model_without_its_whole_business_scope_is_incomplete() {
    let concepts_only = stored_model(|candidate| {
        candidate.delete("businessModel");
    });
    let Some(concepts_only) = concepts_only.await else { return };
    assert_eq!(concepts_only.status, OntologyStatus::Incomplete);
    assert_eq!(concepts_only.concepts.len(), 1);
    assert!(!concepts_only.uncertainties.is_empty());

    let without_flows = stored_model(|candidate| {
        let coverage = candidate.object_mut("businessModel").and_then(|model| model.object_mut("coverage"));
        let flows = coverage.and_then(|coverage| coverage.object_mut("flows")).expect("the coverage of flows");
        flows.set("status", "unknown");
    });
    let Some(without_flows) = without_flows.await else { return };
    assert_eq!(without_flows.status, OntologyStatus::Incomplete);
    assert!(
        matches!(&*without_flows.uncertainties, [area] if area.contains("flows")),
        "{:?}",
        without_flows.uncertainties
    );
}
