//! What each phase's round is given.

use cstore::RunPhase;
use jsjson::{Object, Value, obj};

use crate::round_input::set_phase;

/// Only an evaluation is given the run's fixed probes and UI tests, each when the run has any.
#[test]
fn only_an_evaluation_receives_the_fixed_probes_and_ui_tests() {
    use RunPhase::{Building, Evaluating, Planning};
    let probes = || -> Value {
        vec![obj! { "scenarioId" => "s", "files" => Vec::<Value>::new(), "command" => ["node", "p.mjs"] }].into()
    };
    let tests = || -> Value {
        let steps = vec![obj! { "action" => "goto", "route" => "/orders" }];
        vec![obj! { "scenarioId" => "s", "steps" => steps }].into()
    };
    let none = || Value::from(Vec::<Value>::new());
    let cases: [(RunPhase, Value, Value, &[&str]); 5] = [
        (Evaluating, probes(), tests(), &["evaluationProbes", "evaluationUiTests"]),
        (Evaluating, probes(), none(), &["evaluationProbes"]),
        (Evaluating, none(), tests(), &["evaluationUiTests"]),
        (Building, probes(), tests(), &[]),
        (Planning, probes(), tests(), &[]),
    ];
    for (phase, probes, tests, given) in cases {
        let run = obj! { "id" => "run-1", "evaluationProbes" => probes, "evaluationUiTests" => tests };
        let mut input = Object::new();
        set_phase(&mut input, &run, phase);
        for name in ["evaluationProbes", "evaluationUiTests"] {
            let received = given.contains(&name).then(|| run.member(name).to_json());
            assert_eq!(input.get(name).map(Value::to_json), received, "{phase}: {name}");
        }
    }
}
