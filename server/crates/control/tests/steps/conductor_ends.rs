//! The record of a conductor's end that the conductor step receives as an event.

use control::record_conductor_end;
use control_testkit::{MACHINE, assert_holds, execution_change, execution_end, on_paused_clock};
use jsjson::{Object, obj};

use crate::change::step_event;
use crate::lost_work::conducted_work;

#[test]
fn a_conductors_end_is_recorded_once_on_the_run_that_names_it_whatever_the_executions_list() {
    on_paused_clock(async || {
        let Some(work) = conducted_work().await else { return };
        let (dispatch, runs) = (&work.dispatch, &work.dispatch.services.runs);
        let ended = record_conductor_end(&dispatch.ctx, runs, &execution_end(&work.conductor), MACHINE).await;
        assert_eq!(ended.unwrap().as_ref(), Some(&work.conductor));
        let recorded = work.record().await;
        assert_holds(&recorded, &[("conductor.id", (&*work.conductor).into()), ("conductor.ended", true.into())]);
        let again = record_conductor_end(&dispatch.ctx, runs, &execution_end(&work.conductor), MACHINE).await;
        assert_eq!(again.unwrap().as_ref(), Some(&work.conductor));
        assert_eq!(work.record().await, recorded);
    });
}

#[test]
fn nothing_but_the_end_of_a_conductor_that_a_run_names_is_recorded() {
    on_paused_clock(async || {
        let Some(work) = conducted_work().await else { return };
        let (dispatch, runs) = (&work.dispatch, &work.dispatch.services.runs);
        let before = work.record().await;
        let still_running = obj! { "name" => &work.conductor, "status" => "RUNNING" };
        let other_machine = MACHINE.replace("milo-conductor", "other");
        for (event, machine, answer) in [
            (step_event(&work.run, &work.conductor, 0).to_json().into_bytes(), MACHINE, None),
            (br#"{"scheduledAt":"2026-11-26T07:16:00Z"}"#.to_vec(), MACHINE, None),
            (
                br#"{"source":"milo.control","detail-type":"Milo state changed","detail":{}}"#.to_vec(),
                MACHINE,
                None,
            ),
            (execution_change(still_running, Object::new()), MACHINE, None),
            (execution_end(&work.conductor), &*other_machine, None),
            (execution_end("another-conductor"), MACHINE, Some("another-conductor".to_owned())),
        ] {
            let recorded = record_conductor_end(&dispatch.ctx, runs, &event, machine).await;
            assert_eq!(recorded.unwrap(), answer, "{}", String::from_utf8_lossy(&event));
            assert_eq!(work.record().await, before);
        }
    });
}
