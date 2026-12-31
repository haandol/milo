//! The redraft of a returned decision candidate, over the real admission of runs.

use std::collections::HashSet;

use control_loop::PassOptions;
use cstore::{Decision, Document, Run, RunKind, RunStatus, WorkRequest, WorkRequestState};
use jsjson::{Object, obj};
use records::{listed, required};
use replaytest::Records;
use runs::Runs;
use store::{Kind, atomic};

use crate::recording::RECORDING;
use crate::world::{World, edit};

impl World {
    /// A loop whose one request waits with a returned candidate, with its branch where the baseline read it.
    async fn returned(change: impl FnOnce(&mut Records)) -> Option<World> {
        let waiting = RECORDING.find("shows a moved branch to a request whose decisions wait for review", "pass");
        let unmoved =
            RECORDING.find("surface a request still waiting for its decision draft on an earlier model", "pass");
        let mut call = waiting.clone();
        call.ports = vec![unmoved.ports[0].clone(); 12];
        let returned = |records: &mut Records| {
            edit(records, Kind::Decisions, |decision| {
                let revision = decision.number("revision").expect("a revision");
                let opinion = obj! {
                    "action" => "request_changes", "body" => "Name the roles.", "actorId" => "admin", "at" => 1,
                    "revision" => revision,
                };
                decision.set("status", "changes_requested").set("opinion", opinion).set("revision", revision + 1.0);
            });
            change(records);
        };
        World::with(&call, returned, |context, services| {
            services.runs = Runs::new(context.clone(), services.approvals.clone());
        })
        .await
    }

    /// Makes the loop's passes, each as a later one finds the records, without any other work.
    async fn passes(&self, count: usize) {
        let options = PassOptions { skip_tickets: true, skip_polls: true, skip_remote: true, skip_beside: true };
        for _ in 0..count {
            self.control.pass(&self.ctx, None, options).await.expect("a pass");
        }
    }

    async fn every<T: Document>(&self) -> Vec<T> {
        let entries = listed::<T>(&self.ctx, &*self.store, None).await.expect("the records");
        entries.into_iter().map(|entry| entry.value).collect()
    }

    async fn redrafts(&self) -> Vec<Run> {
        self.every::<Run>().await.into_iter().filter(|run| run.redraft.is_some()).collect()
    }

    /// Ends a stored run as another process would.
    async fn end_run(&self, id: &str, status: &str) {
        let store = &*self.store;
        let ended = atomic(store, &self.ctx, |ctx| async move {
            let run = required::<Run>(&ctx, store, id).await?;
            let record = run.object().clone().with("status", status).with("stage", status);
            store.put(&ctx, Kind::Runs, record.to_json().into(), run.value.revision as i64).await
        });
        ended.await.expect("the ended run");
    }
}

/// The only decision of the store, and what must stay of a returned one.
async fn returned_decision(world: &World) -> Decision {
    world.every::<Decision>().await.pop().expect("a decision")
}

/// One decision run for the same request, which continues the request's allowance, and no other after it ended, however
/// it ended.
#[tokio::test]
async fn a_returned_candidate_is_redrafted_once() {
    for ended in [None, Some("failed"), Some("cancelled")] {
        let Some(world) = World::returned(|_| {}).await else { return };
        let decision = returned_decision(&world).await;
        world.passes(1).await;
        let redrafts = world.redrafts().await;
        let [run] = redrafts.as_slice() else { panic!("{} redrafts: {:?}", redrafts.len(), world.differences()) };
        let redraft = run.redraft.as_ref().expect("a redraft");
        assert_eq!((run.kind, run.request_id.as_ref()), (RunKind::Decision, Some(&decision.request_id)));
        assert_eq!((&redraft.decision_id, redraft.revision), (&decision.id, decision.revision));
        let runs = world.every::<Run>().await;
        let of_requests = runs.iter().filter(|run| run.request_id.is_some());
        let allowances: HashSet<&str> =
            of_requests.filter_map(|run| run.budget.as_ref()).map(|budget| budget.id.as_str()).collect();
        assert_eq!(allowances.len(), 1, "the allowances of the request's runs");

        if let Some(status) = ended {
            world.end_run(&run.id, status).await;
        }
        world.passes(2).await;
        assert_eq!(world.redrafts().await.len(), 1, "redrafts after {ended:?}");
        assert_eq!(returned_decision(&world).await, decision);
    }
}

/// One returned without an opinion, and one that was proposed again.
#[tokio::test]
async fn a_candidate_no_one_asked_changes_of_starts_no_redraft() {
    let without_opinion = |decision: &mut Object| {
        decision.delete("opinion");
    };
    let proposed_again = |decision: &mut Object| {
        decision.set("status", "proposed");
    };
    for change in [without_opinion, proposed_again] {
        let Some(world) = World::returned(|records| edit(records, Kind::Decisions, change)).await else { return };
        let before = world.every::<Run>().await.len();
        world.passes(2).await;
        assert_eq!(world.every::<Run>().await.len(), before);
    }
}

/// The request keeps waiting with the returned candidate and its opinion. The redraft is not tried again, and an
/// administrator's new profile gives it no new allowance.
#[tokio::test]
async fn a_redraft_that_the_limit_refuses_is_shown_on_the_request() {
    for profile in [None, Some("an-earlier-profile")] {
        let world = World::returned(|records| {
            edit(records, Kind::Runs, |run| {
                if !run.has("requestId") {
                    return;
                }
                run.set("activeMs", 1e12);
                if let (Some(profile), Some(recorded)) = (profile, run.object_mut("profile")) {
                    recorded.set("id", profile);
                }
            });
        });
        let Some(world) = world.await else { return };
        let decision = returned_decision(&world).await;
        world.passes(1).await;
        let request = world.every::<WorkRequest>().await.pop().expect("the request");
        let refused = request.redraft_refused.as_ref();
        let refused = refused.unwrap_or_else(|| panic!("no refusal: {:?}", world.differences()));
        assert_eq!((&refused.decision_id, refused.revision), (&decision.id, decision.revision));

        world.passes(2).await;
        let after = world.every::<WorkRequest>().await.pop().expect("the request");
        assert_eq!((after.revision, after.state), (request.revision, WorkRequestState::NeedsDecision));
        assert_eq!(world.redrafts().await.len(), 0);
        assert_eq!(returned_decision(&world).await, decision);
    }
}

/// One after the other, for the same request.
#[tokio::test]
async fn each_candidate_of_a_returned_group_is_redrafted_once() {
    const ANOTHER: &str = "another-decision";
    let world = World::returned(|records| {
        let decision = records.objects(Kind::Decisions).pop().expect("a decision");
        records.insert(Kind::Decisions, ANOTHER.to_owned(), decision.clone().with("id", ANOTHER).to_json());
        edit(records, Kind::Requests, |request| {
            request.set("decisionIds", vec![decision.member("id").clone(), ANOTHER.into()]);
        });
    });
    let Some(world) = world.await else { return };
    let mut redrafted = Vec::new();
    for _ in 0..4 {
        world.passes(1).await;
        for run in world.redrafts().await.into_iter().filter(|run| run.status == RunStatus::Queued) {
            redrafted.push(run.redraft.expect("a redraft").decision_id);
            world.end_run(&run.id, "failed").await;
        }
    }
    let decisions: HashSet<String> =
        world.every::<Decision>().await.into_iter().map(|decision| decision.id).collect();
    assert_eq!((redrafted.len(), decisions.len()), (2, 2), "{redrafted:?}");
    assert_eq!(redrafted.into_iter().collect::<HashSet<String>>(), decisions);
    assert_eq!(world.redrafts().await.len(), 2);
}
