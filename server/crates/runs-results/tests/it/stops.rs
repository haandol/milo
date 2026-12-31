//! A stop around the acceptance of a result: a person's, which is serialized with an analysis's and never interleaved, and
//! that of a request's hold, which comes too late for a change that ends.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering::SeqCst};

use base::Result;
use ctx::Ctx;
use domain::{Code, code_of};
use futures::FutureExt;
use jsjson::Object;
use replaytest::{Case, Records};
use store::{Kind, Store, atomic};

use crate::recording::{RECORDING, accepted, is_of_kind, recorded_run};
use crate::scene::{Scene, Watched, make, results_over};

/// What another server writes when a person stops the work.
#[derive(Clone, Copy, Debug)]
enum Stop {
    Run,
    Request,
}

const STOPS: [Stop; 2] = [Stop::Run, Stop::Request];

fn analysis() -> &'static Case {
    accepted("accept", |case| is_of_kind(case, "analysis"))
}

impl Stop {
    fn kind(self) -> Kind {
        match self {
            Stop::Run => Kind::Runs,
            Stop::Request => Kind::Requests,
        }
    }

    fn id(self, case: &Case) -> String {
        match self {
            Stop::Run => case.args.text("id"),
            Stop::Request => recorded_run(case, case.before).expect("the recorded run").text("requestId"),
        }
    }

    fn revision(record: &Object) -> i64 {
        record.number("revision").expect("the record's revision") as i64
    }

    fn stopped(self, record: Object, case: &Case) -> Object {
        match self {
            Stop::Run => record.with("cancelRequested", true).with("cancelRequestedAt", case.now),
            Stop::Request => record.with("state", "cancelled"),
        }
    }

    /// The records of the state once the stop is written over them.
    fn applied(self, state: usize, case: &Case) -> Records {
        let mut records = RECORDING.records(state);
        let id = self.id(case);
        let record = records.object(self.kind(), &id);
        let revision = Stop::revision(&record);
        let stopped = self.stopped(record, case).with("revision", revision + 1);
        records.insert(self.kind(), id, stopped.to_json());
        records
    }

    async fn read(self, ctx: &Ctx, store: &Store, case: &Case) -> Result<Object> {
        records::object(&store.require(ctx, self.kind(), &self.id(case)).await?)
    }

    async fn put(self, ctx: &Ctx, store: &Store, case: &Case, read: Object) -> Result<()> {
        let revision = Stop::revision(&read);
        store.put(ctx, self.kind(), self.stopped(read, case).to_json().into(), revision).await?;
        Ok(())
    }

    /// Writes the stop in a transaction of its own.
    async fn write(self, store: &Store, case: &Case) {
        let ctx = &Ctx::background();
        let written = atomic(store, ctx, |ctx| async move {
            let read = self.read(&ctx, store, case).await?;
            self.put(&ctx, store, case, read).await
        });
        written.await.expect("the written stop");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn an_analysis_of_stopped_work_is_refused() {
    let case = analysis();
    for stop in STOPS {
        let Some(scene) = Scene::start(case).await else { return };
        stop.write(&apitest::store(&scene.world.table), case).await;
        assert_eq!(code_of(&scene.make(case).await.unwrap_err()), Code::Cancelled, "{stop:?}");
        scene.assert_holds(&stop.applied(case.before, case)).await;
    }
}

/// The acceptance loses its writes to the stop as a whole, is made again on the stopped record and refuses the analysis
/// as if the stop had come before it.
#[tokio::test(flavor = "multi_thread")]
async fn a_stop_committed_during_the_acceptance_refuses_the_analysis() {
    let case = analysis();
    for stop in STOPS {
        let Some(scene) = Scene::start(case).await else { return };
        let other = apitest::store(&scene.world.table);
        let is_first = Arc::new(AtomicBool::new(true));
        let before = move |_| {
            let (other, is_first) = (other.clone(), is_first.clone());
            async move {
                if is_first.swap(false, SeqCst) {
                    stop.write(&other, case).await;
                }
                Ok(())
            }
            .boxed()
        };
        let watched = Arc::new(Watched { store: scene.world.store.clone(), before });
        let refused = make(&scene.world.ctx, &results_over(watched, case), case).await;
        assert_eq!(code_of(&refused.unwrap_err()), Code::Cancelled, "{stop:?}");
        scene.assert_holds(&stop.applied(case.before, case)).await;
    }
}

/// The acceptance records the analysis, and the stop, which had read the record before, is made again and lands on top
/// of it.
#[tokio::test(flavor = "multi_thread")]
async fn a_stop_written_during_the_acceptance_follows_it() {
    let case = analysis();
    for stop in STOPS {
        let Some(scene) = Scene::start(case).await else { return };
        let (scene, is_first) = (&scene, &AtomicBool::new(true));
        let other = &*apitest::store(&scene.world.table);
        let stopped = atomic(other, &scene.world.ctx, |ctx| async move {
            let read = stop.read(&ctx, other, case).await?;
            if is_first.swap(false, SeqCst) {
                scene.make(case).await.expect("the accepted analysis");
            }
            stop.put(&ctx, other, case, read).await
        });
        stopped.await.unwrap();
        let expected = stop.applied(case.after, case);
        let differences = scene.records().await.differences(&expected, &RECORDING.kinds);
        assert!(differences.is_empty(), "{stop:?}: {}", differences.join("\n"));
    }
}

/// The hold of a request asks its change to stop as the change's last result is recorded: nothing is left to stop, so the
/// change is delivered, or waits for a person, as any that ended. A person's stop stays, and so does either while the work
/// goes on.
#[tokio::test(flavor = "multi_thread")]
async fn a_hold_does_not_stop_the_change_whose_last_result_is_recorded() {
    let ends = [
        ("acceptPlan", ["running", "failed", "awaiting_user"]),
        ("accept", ["running", "failed", "awaiting_user"]),
        ("acceptEvaluation", ["running", "failed", "completed"]),
    ];
    for (call, status) in ends.iter().flat_map(|(call, statuses)| statuses.map(|status| (*call, status))) {
        let case = accepted(call, |case| {
            let after = recorded_run(case, case.after).expect("the recorded run");
            after.text("kind") == "change" && after.text("status") == status
        });
        for is_held in [true, false] {
            let id = case.args.text("id");
            let stop = |kind, record: &mut Object| {
                if kind == Kind::Runs && record.text("id") == id {
                    record
                        .set("cancelRequested", true)
                        .set("cancelRequestedAt", case.now)
                        .set("stoppedByHold", is_held);
                }
            };
            let Some(scene) = Scene::edited(case, stop).await else { return };
            scene.make(case).await.expect("the recorded result");
            let run = scene.run(case).await;
            assert_eq!(run.text("status"), status, "{call}");
            let is_stopped = status == "running" || !is_held;
            assert_eq!(run.truthy("cancelRequested"), is_stopped, "{call} {status}, held: {is_held}");
        }
    }
}
