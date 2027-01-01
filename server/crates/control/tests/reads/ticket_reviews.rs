//! The review of a ticket whose project understands its business through an ontology, and no model of it is adopted yet.

use std::ops::Deref;
use std::sync::Arc;

use control_testkit::{assert_holds, at, on_paused_clock, recorded, text_at};
use cstore::{RunKind, TaskKind};
use domain::{Code, code_of};
use jsjson::{Object, Value, arr, obj};
use store::Kind;
use tickets::{AWAITING_MODEL_NOTICE, ticket_review_digest, ticket_review_id};
use work_domain::runs::ReviewWork;
use workscope::scope::MODEL_NOT_ADOPTED;

use crate::scene::{REPOSITORY, Scene, numbered};
use crate::two_processes::Board;

/// The project whose tracker just filed ticket 701, with a place for its work.
struct Unmodelled {
    scene: Scene,
    board: Arc<Board>,
    project: String,
}

impl Deref for Unmodelled {
    type Target = Scene;

    fn deref(&self) -> &Scene {
        &self.scene
    }
}

impl Unmodelled {
    async fn new() -> Option<Unmodelled> {
        let scene = Scene::at("starts once its ticket read back is still in the work states", 1).await?;
        scene.runner.hold();
        let board = Board::of(&scene);
        let project = scene.one(Kind::Projects, |_| true).await.text("id");
        scene.tracker.set_ticket("701", numbered("Todo", "701"));
        scene.trackers.file(REPOSITORY, "701", numbered("Todo", "701"));
        let unmodelled = Unmodelled { scene, board, project };
        unmodelled.set_ontology(true).await;
        unmodelled.passes(unmodelled.clock.now(), 1, Vec::new()).await.assert_handed_over();
        unmodelled.announce().await;
        Some(unmodelled)
    }

    async fn set_ontology(&self, is_enabled: bool) {
        let set = |project: &mut Object| {
            project.set("ontologyEnabled", is_enabled);
        };
        self.edit(Kind::Projects, &self.project, set).await;
    }

    /// Adopts a recorded business model of the same source for the project's baseline.
    async fn adopt_model(&self) {
        let case = recorded().case(
            "holds a head whose judged rule needed one approval to two by the next scheduled pass once the active \
             revision is paused",
        );
        let models = recorded().records(case.call("dispatchPass", 0).before).objects(Kind::Ontologies);
        let baseline = self.one(Kind::Baselines, |_| true).await;
        let model = models.into_iter().find(|model| model.text("status") == "adopted").expect("an adopted model");
        assert_eq!(model.text("sourceSha"), baseline.text("adoptedSha"));
        let model = model.with("projectId", &*self.project).with("baselineId", baseline.text("id"));
        let id = model.text("id");
        self.put(Kind::Ontologies, model.with("revision", 0)).await;
        let adopt = |baseline: &mut Object| {
            baseline.set("ontologyId", id);
        };
        self.edit(Kind::Baselines, &baseline.text("id"), adopt).await;
    }

    /// Fails the review of the ticket, which asked these questions and found nothing missing, and answers its request.
    async fn fail_review(&self, questions: &[&str]) -> Object {
        let request = self.request_of("701").await;
        let digest = ticket_review_digest(request.text("title"), request.text("body"));
        let connection = self.one(Kind::EventConnections, |_| true).await;
        let questions: Vec<Value> = questions.iter().map(|question| (*question).into()).collect();
        let review = obj! {
            "id" => ticket_review_id(&request.text("logicalKey"), &digest), "projectId" => &self.project,
            "revision" => 0, "createdAt" => self.clock.now(), "updatedAt" => self.clock.now(),
            "logicalKey" => request.text("logicalKey"), "connectionId" => connection.text("id"), "objectId" => "701",
            "digest" => digest, "status" => "failed",
            "items" => obj! {
                "intent" => Value::Null, "goal" => Value::Null, "kpi" => Value::Null, "tension" => Value::Null,
            },
            "scenarios" => arr![], "missing" => arr![], "questions" => questions, "basis" => "analysis",
            "runId" => "earlier-review", "labelConfirmedAt" => Value::Null, "withdrawnAt" => Value::Null,
        };
        self.put(Kind::TicketReviews, review).await;
        let fail = |request: &mut Object| {
            request.set("state", "needs_clarification");
        };
        self.edit(Kind::Requests, &request.text("id"), fail).await
    }

    async fn analyses(&self) -> Vec<Object> {
        self.matching(Kind::Runs, |run| text_at(run, "kind") == "analysis").await
    }

    /// Fails unless nobody reviewed the ticket or is about to.
    async fn assert_unreviewed(&self) {
        assert_eq!(self.analyses().await, []);
        assert_eq!(self.list(Kind::TicketReviews).await, []);
    }
}

#[test]
fn a_ticket_waits_for_its_review_until_a_model_is_adopted_or_the_ontology_is_turned_off() {
    on_paused_clock(async || {
        for is_adopted in [true, false] {
            let Some(unmodelled) = Unmodelled::new().await else { return };
            let request = unmodelled.request_of("701").await;
            assert_holds(&request, &[("state", "received".into())]);
            unmodelled.assert_unreviewed().await;
            let comment = unmodelled.board.comment();
            assert!(comment.contains("티켓 리뷰 대기") && comment.contains(AWAITING_MODEL_NOTICE), "{comment}");

            // A person starts it no more than the dispatcher.
            let (runs, request_id) = (&unmodelled.services.runs, request.text("id"));
            let (ctx, project, review) = (&unmodelled.ctx, &unmodelled.project, ReviewWork::default());
            let started = runs.enqueue(ctx, "admin", project, TaskKind::Analysis, Some(&request_id), review);
            assert_eq!(started.await.map(drop).map_err(|refusal| code_of(&refusal)), Err(Code::NotReady));
            unmodelled.assert_unreviewed().await;

            if is_adopted {
                unmodelled.adopt_model().await;
            } else {
                unmodelled.set_ontology(false).await;
            }
            unmodelled.announce().await;
            let reviewed = unmodelled.request_of("701").await;
            let review = unmodelled.run_of(RunKind::Analysis, &reviewed).await;
            unmodelled.assert_started(&review.text("id")).await;
            let content = ["id", "title", "body", "source.revision"];
            assert_holds(&reviewed, &content.map(|path| (path, at(&request, path).clone())));
            let comment = unmodelled.board.comment();
            assert!(!comment.contains(AWAITING_MODEL_NOTICE), "{comment}");
        }
    });
}

/// Whether the model is adopted before the verdict is withdrawn or after; until then no review starts.
#[test]
fn a_ticket_whose_review_failed_only_for_want_of_a_model_is_reviewed_again_without_an_edit() {
    on_paused_clock(async || {
        for is_adopted_before in [true, false] {
            let Some(unmodelled) = Unmodelled::new().await else { return };
            let request = unmodelled.fail_review(&[MODEL_NOT_ADOPTED]).await;
            if is_adopted_before {
                unmodelled.adopt_model().await;
            }
            unmodelled.announce().await;
            assert_holds(&unmodelled.request_of("701").await, &[("state", "received".into())]);
            if !is_adopted_before {
                assert_eq!(unmodelled.analyses().await, []);
                unmodelled.announce().await;
                assert_eq!(unmodelled.analyses().await, []);
                unmodelled.adopt_model().await;
            }
            unmodelled.announce().await;
            let received = unmodelled.request_of("701").await;
            let content = ["id", "title", "body", "source.revision"];
            assert_holds(&received, &content.map(|path| (path, at(&request, path).clone())));
            let review = unmodelled.run_of(RunKind::Analysis, &received).await;
            unmodelled.assert_started(&review.text("id")).await;
        }
    });
}

/// With the model adopted, so that nothing else keeps the review from starting.
#[test]
fn a_failed_review_stays_while_it_asks_the_requester_or_its_revision_is_held_or_replaced() {
    on_paused_clock(async || {
        for why in ["asks the requester", "held", "replaced"] {
            let Some(unmodelled) = Unmodelled::new().await else { return };
            let intent = "Which delivery window allows a refund?";
            let is_asking = why == "asks the requester";
            let asked: &[&str] = if is_asking { &[MODEL_NOT_ADOPTED, intent] } else { &[MODEL_NOT_ADOPTED] };
            let request = unmodelled.fail_review(asked).await;
            let id = request.text("id");
            match why {
                "held" => {
                    unmodelled.tracker.set_ticket("701", numbered("Backlog", "701"));
                    let hold = |request: &mut Object| {
                        request
                            .set("hold", obj! { "reason" => "inactive", "since" => request.member("updatedAt") });
                    };
                    unmodelled.edit(Kind::Requests, &id, hold).await;
                }
                "replaced" => {
                    let next = request.clone().with("id", "next-revision").with("predecessorId", &*id);
                    let next = next.with("body", "Fix the wording.").with("revision", 0);
                    unmodelled.put(Kind::Requests, next).await;
                }
                _ => {}
            }
            unmodelled.adopt_model().await;
            for _ in 0..2 {
                unmodelled.announce().await;
            }
            assert_holds(&unmodelled.record(Kind::Requests, &id).await, &[("state", "needs_clarification".into())]);
            let review = unmodelled.one(Kind::TicketReviews, |_| true).await;
            assert_holds(&review, &[("status", "failed".into()), ("withdrawnAt", Value::Null)]);
            assert!(unmodelled.analyses().await.iter().all(|run| run.text("requestId") != id), "{why}");
            if is_asking {
                // Its next poll finds the edit.
                unmodelled.trackers.edit(REPOSITORY, "701", "Refund within three days.");
                unmodelled.clock.pass(10 * 60_000).await;
                unmodelled.passes(unmodelled.clock.now(), 1, Vec::new()).await.assert_handed_over();
                let edited = unmodelled
                    .matching(Kind::Requests, |request| text_at(request, "body") == "Refund within three days.");
                let review = unmodelled.run_of(RunKind::Analysis, &edited.await[0]).await;
                unmodelled.assert_started(&review.text("id")).await;
            }
        }
    });
}
