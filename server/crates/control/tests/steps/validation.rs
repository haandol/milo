//! The validation of a policy, whose review goes on while a pass ends.

use control::{Admission, Jobs};
use control_testkit::{Reviews, World, assert_holds, on_paused_clock, recorded, text_at};
use cstore::ControlAction;
use jsjson::{Object, Value, arr};
use routes::Deferral;
use store::Kind;

#[test]
fn a_validation_follows_the_review_it_started_in_an_earlier_pass_and_judges_each_example_once() {
    on_paused_clock(async || {
        let case = recorded().case("a rubric validation across dispatcher passes > continues with the review");
        let Some(world) = World::at(case.call("jobs.enqueue", 0), |all| all).await else { return };
        // This test's reviews of the same pull requests are recorded.
        let reviewed =
            recorded().case("detaches at the handoff a validation the last tick of a scheduled pass admits");
        world.answer_source_of(reviewed);
        let reviews = Reviews::of(&world, reviewed);
        let example = async |remote_id| {
            let is_of = |example: &Object| text_at(example, "remote.remoteId") == remote_id;
            text_at(&world.one(Kind::Examples, is_of).await, "id")
        };
        let policy = world.one(Kind::Policies, |_| true).await;
        let policy_id = text_at(&policy, "id");
        let asked = Deferral {
            revision: policy.number("revision"),
            example_ids: vec![example("11").await, example("12").await],
            ..Deferral::new(ControlAction::PolicyValidate, &policy_id)
        };
        let job = world.enqueue("admin", &text_at(&policy, "projectId"), asked).await.unwrap().id;

        // The pass ends while the first review goes on, and leaves the job running with its progress.
        let first = Jobs::new(world.services.clone());
        first.tick(&world.ctx, Admission::All).await.unwrap();
        world.clock.pass(1).await;
        let started = reviews.started();
        assert_eq!(started.len(), 1);
        first.detach().await;
        let running =
            [("state", "running".into()), ("progress.rows", arr![]), ("progress.workId", (&*started[0]).into())];
        assert_holds(&world.record(Kind::ControlJobs, &job).await, &running);

        // The next one follows that review.
        reviews.gate.open();
        let next = Jobs::new(world.another().services);
        next.recover(&world.ctx).await.unwrap();
        next.tick(&world.ctx, Admission::All).await.unwrap();
        next.idle().await.unwrap();
        let completed = [("state", "completed".into()), ("error", Value::Null)];
        assert_holds(&world.record(Kind::ControlJobs, &job).await, &completed);
        assert_eq!((reviews.followed(), reviews.started().len()), (started, 2));
        let policy = world.record(Kind::Policies, &policy_id).await;
        let rows = policy.array("validation").expect("the validation").iter().filter_map(Value::as_object);
        assert_eq!(rows.map(|row| row.text("expected")).collect::<Vec<_>>(), ["medium", "high"]);
    });
}
