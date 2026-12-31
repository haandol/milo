use jsjson::Object;

use crate::ending::{End, ended_batch};

#[test]
fn an_ended_batch_lets_go_of_its_claim_and_leaves_the_given_run_as_it_was() {
    let recording = include_bytes!("../../factory-loop-domain/testdata/typescript-factory-loop.json");
    let recording: Object = jsjson::decode(recording).expect("the recording");
    let run = recording.member("leavable").member("run").as_object().expect("a run");
    let before = run.to_json();

    let by_a_person = End { reason: "Closed by a person.", actor_id: Some("actor-1"), at: 500 };
    let by_milo = End { reason: "Milo ended it.", actor_id: None, at: 501 };
    let ended = [by_a_person, by_milo].map(|end| ended_batch(run, &end).to_json());

    let recorded = recording.array("ended").expect("ended runs");
    assert_eq!(ended, [0, 1].map(|at| recorded[at].to_json()));
    assert_eq!(run.to_json(), before);
}
