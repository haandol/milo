//! How each required scenario can be judged before the merge, or why it cannot.

use cstore::{Evidence, ScenarioVerificationKind, WorkScope};

use super::{Given, RECORDING, decode};

/// The problems of the recorded analysis, which has none, once `edit` changed its scope and what it is judged against.
fn problems(name: &str, edit: impl FnOnce(&mut WorkScope, &mut Given)) -> Vec<String> {
    let args = RECORDING.arguments("analysis", name);
    let mut given: Given = decode(args.member("context"));
    let mut scope: WorkScope = decode(args.member("analysis").member("workScope"));
    assert_eq!(given.problems(Some(&scope)), [""; 0], "{name}");
    edit(&mut scope, &mut given);
    given.problems(Some(&scope))
}

#[test]
fn a_scenario_names_a_check_method_the_repository_shows_or_the_reason_it_has_none() {
    use ScenarioVerificationKind::{NewTest, NotCheckable, RegisteredCheck, RequiredCi};
    let judged = |kind, detail: &str, edit_evidence: fn(&mut Vec<Evidence>)| {
        let mut id = String::new();
        let problems = problems("analysis/ready ontology false", |scope, _| {
            let scenario = &mut scope.scenarios[0];
            scenario.verification.kind = kind;
            scenario.verification.detail = detail.into();
            edit_evidence(&mut scenario.verification.evidence);
            id.clone_from(&scenario.id);
        });
        assert!(problems.iter().all(|problem| problem.contains(&id)), "{kind:?}: {problems:?}");
        problems.is_empty()
    };
    let shown: fn(&mut Vec<Evidence>) = |_| ();
    let none: fn(&mut Vec<Evidence>) = Vec::clear;
    let absent: fn(&mut Vec<Evidence>) = |evidence| evidence[0].quote = "export const neverWritten".into();
    for kind in [RegisteredCheck, NewTest, RequiredCi] {
        assert!(judged(kind, "canRead in src/order.ts", shown), "{kind:?}");
        assert!(!judged(kind, " ", shown), "{kind:?} that names nothing");
        assert!(!judged(kind, "canRead in src/order.ts", none), "{kind:?} without evidence");
        assert!(!judged(kind, "canRead in src/order.ts", absent), "{kind:?} on a quote the source does not have");
    }
    let reason = "Only the carrier's own service answers it.";
    assert!(judged(NotCheckable, reason, none));
    assert!(judged(NotCheckable, reason, shown));
    assert!(!judged(NotCheckable, " ", none), "not checkable for no reason");
    assert!(!judged(NotCheckable, reason, absent));
}

/// The work of a project without registered checks itself creates what its new tests attach to.
#[test]
fn only_the_new_test_of_a_bootstrap_project_rests_on_the_request_statement() {
    use ScenarioVerificationKind::{NewTest, RegisteredCheck, RequiredCi};
    let is_ready = |kind, is_bootstrap| {
        let problems = problems("proposed boundary ontology false/analysis", |scope, given| {
            let scenario = &mut scope.scenarios[0];
            scenario.verification.kind = kind;
            scenario.verification.evidence.clone_from(&scenario.evidence);
            if is_bootstrap {
                given.checks.clear();
                scenario.check_refs.clear();
            }
        });
        problems.is_empty()
    };
    assert!(is_ready(NewTest, true));
    assert!(!is_ready(NewTest, false), "the project has registered checks");
    assert!(!is_ready(RegisteredCheck, true) && !is_ready(RequiredCi, true));
}
