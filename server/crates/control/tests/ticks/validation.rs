//! The validation of a policy, a job that continues in later passes.

use control::SCHEDULE_MS;
use control_testkit::{Happening, Reviews, Schedule, assert_holds, on_paused_clock, text_at};
use cstore::ControlAction;
use jsjson::{Object, Value};
use routes::Deferral;
use store::Kind;

use crate::longest_gap;
use crate::ticket_work::TicketWork;

#[test]
fn a_validation_is_detached_at_the_handoff_and_the_next_pass_continues_it() {
    on_paused_clock(async || {
        let test = "detaches at the handoff a validation the last tick of a scheduled pass admits, so each pass hands over \
                    in time and the next continues it";
        let Some(work) = TicketWork::new(test).await else { return };
        let dispatch = &work.dispatch;
        // Pull request 10 is an example for training, 11 and 12 are examples for validation, and a policy is drafted from
        // the first.
        let case = dispatch.case;
        dispatch.replay(case.call("runs.advance", 0), case.call("dispatchPass", 1)).await;
        let example = async |remote_id| {
            let is_of = |example: &Object| text_at(example, "remote.remoteId") == remote_id;
            text_at(&dispatch.one(Kind::Examples, is_of).await, "id")
        };
        let examples = vec![example("11").await, example("12").await];
        let policy = dispatch.one(Kind::Policies, |_| true).await;
        let policy_id = text_at(&policy, "id");
        let reviews = Reviews::of(dispatch, case);

        // The announcement of the validation is lost, and its first review goes on for three minutes.
        let queued_at = work.first + SCHEDULE_MS + 10_000;
        let queues = {
            let (work, policy_id) = (work.clone(), policy_id.clone());
            Happening::new(queued_at, async move {
                let asked = Deferral {
                    revision: policy.number("revision"),
                    example_ids: examples,
                    ..Deferral::new(ControlAction::PolicyValidate, &policy_id)
                };
                work.dispatch.enqueue("admin", &work.project, asked).await.expect("the queued validation");
            })
        };
        let gate = reviews.gate.clone();
        let answers = Happening::new(queued_at + 3 * SCHEDULE_MS, async move { gate.open() });
        let schedule = Schedule { happenings: vec![queues, answers], ..Schedule::default() };
        let scheduled = work.passes(1, 5, schedule).await;
        scheduled.assert_handed_over();
        assert_eq!(scheduled.ran.len(), 5);
        let read_at = work.read_instants();
        assert!(longest_gap(&read_at) <= work.poll_interval().await, "{read_at:?}");
        let job = dispatch.one(Kind::ControlJobs, |_| true).await;
        assert_holds(&job, &[("state", "completed".into()), ("error", Value::Null)]);

        // Each case was reviewed once, and later passes followed the first review.
        let (started, followed) = (reviews.started(), reviews.followed());
        assert_eq!(started.len(), 2);
        assert!(!followed.is_empty() && followed.iter().all(|execution| *execution == started[0]), "{followed:?}");
        let policy = dispatch.record(Kind::Policies, &policy_id).await;
        let rows = policy.array("validation").expect("the validation").iter().filter_map(Value::as_object);
        assert_eq!(rows.map(|row| row.text("expected")).collect::<Vec<_>>(), ["medium", "high"]);
    });
}
