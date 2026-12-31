//! The control steps on records that a later release wrote before a rollback.

use control::sweep;
use control_testkit::on_paused_clock;
use jsjson::{Object, obj};
use store::Kind;
use storetest::Document;

use crate::administrators::left_without_administrator;
use crate::scenario::{Scenario, revision_of};

impl Scenario {
    /// Writes the record as another release did, at the revision it has.
    async fn write_as_later_release(&self, kind: Kind, record: &Object) {
        let revision = revision_of(record) as i64;
        let document =
            Document::new(kind.as_str(), record.text("id"), &self.project_id, revision, record.to_json());
        self.table.write(&[document]).await;
    }

    /// The JSON the table holds of the kind's records.
    async fn stored(&self, kind: Kind) -> Vec<String> {
        let documents = self.table.state().await.documents.into_iter();
        documents.filter(|document| document.kind == kind.as_str()).map(|document| document.body).collect()
    }
}

/// A project and runs with fields that this release does not know, at the top and nested, are still listed, ticked and
/// rewritten; a rewrite carries only the fields of this release.
#[test]
fn the_control_steps_work_on_records_of_a_later_release() {
    on_paused_clock(async || {
        let Some(scenario) = Scenario::at(&left_without_administrator("GitHub")).await else { return };
        let project = scenario.record(Kind::Projects, &scenario.project_id).await;
        let connection = project.object("connection").expect("a connection").clone();
        let connection = connection.with("mirror", obj! { "url" => "https://mirror.example" });
        let later = project.with("archivedBy", "a later release").with("connection", connection);
        scenario.write_as_later_release(Kind::Projects, &later).await;
        let runs = scenario.list(Kind::Runs).await;
        assert!(!runs.is_empty());
        for run in &runs {
            let later = run.clone().with("forecast", obj! { "rounds" => 2 });
            scenario.write_as_later_release(Kind::Runs, &later).await;
        }

        // A project this process never ticked is due at once.
        let (application, context) = (scenario.application(), &scenario.services.context);
        let due = application.project_ticks.due(&scenario.ctx, context, scenario.clock.now() + 1).await;
        assert!(due.expect("an answer").contains(&scenario.project_id));
        Box::pin(sweep(&scenario.ctx, &scenario.services)).await.expect("a sweep");
        scenario.passes(1).await;

        let listed = scenario.list(Kind::Runs).await;
        assert!(listed.len() >= runs.len());
        let now = scenario.clock.now();
        for run in listed {
            scenario.set(Kind::Runs, &run.text("id"), "updatedAt", now).await;
        }
        for run in scenario.stored(Kind::Runs).await {
            assert!(!run.contains("forecast"), "{run}");
        }
        scenario.set(Kind::Projects, &scenario.project_id, "name", "rolled back").await;
        for project in scenario.stored(Kind::Projects).await {
            assert!(!project.contains("archivedBy") && !project.contains("mirror"), "{project}");
            assert!(project.contains(r#""rolled back""#), "{project}");
        }
    });
}
