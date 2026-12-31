//! The recording, and the world a recorded call began in.

use control_testkit::{World, on_paused_clock, recorded, text_at};

#[test]
fn a_world_holds_what_a_recorded_call_began_with() {
    on_paused_clock(async || {
        let recorded = recorded();
        for file in ["control-steps.test.ts", "dispatch-ticks.test.ts", "control-jobs.test.ts"] {
            assert!(recorded.cases.iter().any(|case| case.file == file), "{file}");
        }
        let calls = recorded.cases.iter().flat_map(|case| &case.calls);
        let size = |state| recorded.documents(state).documents.len();
        let largest = calls.max_by_key(|call| size(call.before)).expect("a recorded call");
        let Some(world) = World::at(largest, |all| all).await else { return };
        assert_eq!(world.clock.now(), largest.now);
        let expected = recorded.records(largest.before);
        for kind in store::Kind::ALL.iter().copied() {
            let mut held = world.list(kind).await;
            held.sort_by_key(|record| text_at(record, "id"));
            let mut records = expected.objects(kind);
            records.sort_by_key(|record| text_at(record, "id"));
            assert_eq!(held, records, "{kind:?}");
        }
        for secret in &largest.secrets {
            let held = world.store.secret(&world.ctx, &secret.project_id, &secret.id).await.unwrap();
            assert_eq!(held.token, secret.credential.token);
        }
        let case = &recorded.cases[0];
        assert!(std::ptr::eq(recorded.case(&case.name).call(&case.calls[0].call, 0), &case.calls[0]));
    });
}
