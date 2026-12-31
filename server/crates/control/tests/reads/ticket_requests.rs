//! The analyses of the requests of tickets whose tracker takes seconds, beside a project whose tracker answers at once.

use control_testkit::{assert_holds, number_at, on_paused_clock, text_at};
use jsjson::{Object, Value};
use store::Kind;

use crate::scene::{Scene, numbered};
use crate::trackers::{Answers, filed_title};

const SLOW: &str = "team/slow";

/// How long the slow tracker takes, and the interval at which the recorded test polled the other project.
const CASES: [(i64, i64); 3] = [(3_000, 10_000), (6_000, 10_000), (6_000, 30_000)];

/// The project of the slow tracker.
struct SlowProject {
    scene: Scene,
    id: String,
    /// When the first scheduled pass comes.
    first: i64,
}

impl SlowProject {
    async fn of(test: &str, takes: i64) -> Option<SlowProject> {
        let scene = Scene::at(test, 2).await?;
        scene.trackers.answer(SLOW, Answers::After(takes));
        let id = scene.project_named("Slow").await;
        let options = scene.case.call("dispatchPass", 0).args.as_object().expect("the arguments of a pass");
        let first = number_at(options, "options.scheduledAt");
        Some(SlowProject { scene, id, first })
    }

    async fn passes(&self) {
        self.scene.passes(self.first, 3, Vec::new()).await.assert_handed_over();
    }

    /// The analyses of the requests.
    async fn analyses(&self, requests: &[Object]) -> Vec<Object> {
        let ids: Vec<String> = requests.iter().map(|request| request.text("id")).collect();
        let mut runs = self.scene.of_project(Kind::Runs, &self.id).await;
        runs.retain(|run| text_at(run, "kind") == "analysis" && ids.contains(&text_at(run, "requestId")));
        runs
    }
}

fn is_claimed(run: &Object) -> bool {
    !run.member("conductor").is_nullish() || run.text("status") != "queued"
}

#[test]
fn an_issue_filed_with_a_slow_tracker_is_taken_in_and_its_analysis_starts() {
    on_paused_clock(async || {
        for (takes, other) in CASES {
            let test = format!(
                "starts the analysis of an issue filed with it (answers in {takes} ms, beside a project polled every \
                 {other} ms)"
            );
            let Some(slow) = SlowProject::of(&test, takes).await else { return };
            slow.scene.tracker.set_ticket("900", numbered("Todo", "900"));
            slow.scene.trackers.file(SLOW, "900", numbered("Todo", "900"));
            slow.passes().await;
            let requests = slow.scene.of_project(Kind::Requests, &slow.id).await;
            let titles: Vec<String> = requests.iter().map(|request| request.text("title")).collect();
            assert_eq!(titles, [filed_title(SLOW)]);
            let analyses = slow.analyses(&requests).await;
            assert!(analyses.iter().any(is_claimed), "{analyses:?}");
        }
    });
}

#[test]
fn the_subtasks_of_a_ticket_start_their_analyses_on_reads_of_that_ticket() {
    on_paused_clock(async || {
        for (takes, other) in CASES {
            let test = format!(
                "starts the analyses of the subtasks split from a ticket request's analysis (answers in {takes} ms, beside \
                 a project polled every {other} ms)"
            );
            let Some(slow) = SlowProject::of(&test, takes).await else { return };
            slow.scene.tracker.set_ticket("903", numbered("In Progress", "903"));
            let parent = slow.scene.request_of("903").await;
            assert_holds(&parent, &[("state", "split".into())]);
            slow.passes().await;
            let parent_id = Value::from(parent.text("id"));
            let subtasks =
                slow.scene.matching(Kind::Requests, |request| *request.member("parentId") == parent_id).await;
            assert_eq!(subtasks.len(), 2);
            let analyses = slow.analyses(&subtasks).await;
            assert!(analyses.iter().any(is_claimed), "{analyses:?}");
            // The subtasks have no ticket of their own.
            let reads = slow.scene.trackers.reads();
            assert!(reads.iter().any(|read| read.scope == SLOW && read.answered("903")), "{reads:?}");
        }
    });
}
