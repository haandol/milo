use jsjson::{Object, Value, arr, obj};

use super::{Job, NEW_FUNCTIONALITY, Scripted, answers};
use crate::candidates::Candidates;
use crate::repository::{BASE, GUIDE_PATH, base_files, snapshot};
use crate::tree::{items, text};

const TICKET: &str = "Expected: The guide's new text.\nWhy: People can't read it.\n";

fn candidates() -> Candidates {
    Candidates::read(&apitest::repository()).unwrap()
}

/// The input of work on a ticket with this body.
fn work(kind: &str, phase: &str, body: &str) -> Object {
    let scenarios = arr![obj! { "id" => "one" }, obj! { "id" => "two" }];
    obj! {
        "run" => obj! { "kind" => kind, "profile" => obj! { "checks" => arr![] } },
        "phase" => phase,
        "request" => obj! { "body" => body },
        "snapshot" => jsjson::to_value(&snapshot(&base_files(), &BASE)).unwrap(),
        "analysis" => obj! { "workScope" => obj! { "scenarios" => scenarios } },
        "ticketReview" => obj! {},
    }
}

/// What the model answers in this job of the work.
fn answer(work: &Object, job: Job) -> Scripted {
    let found = answers(&candidates(), work).into_iter().find(|(answered, _)| *answered == job);
    found.expect("an answer of the job").1
}

#[test]
fn a_change_writes_what_the_ticket_expects_whatever_it_holds() {
    let Scripted { command, last } = answer(&work("change", "build", TICKET), Job::Work);
    assert_eq!(command.unwrap(), format!(r"printf '%s\n' 'The guide'\''s new text.' > {GUIDE_PATH}"));
    let step = answer(&work("change", "build", TICKET), Job::Step).last;
    assert_eq!(step.member("candidate"), &last);
}

#[test]
fn an_evaluation_probes_every_scenario_for_what_the_ticket_expects() {
    let Scripted { command, last } = answer(&work("change", "evaluate", TICKET), Job::Probes);
    assert!(command.unwrap().contains(r#"guide === "The guide'\''s new text.""#));
    let probed: Vec<_> =
        items(last.member("probes")).iter().map(|probe| text(probe.member("scenarioId"))).collect();
    assert_eq!(probed, ["one", "two"]);
}

#[test]
fn a_plan_disputes_every_scenario_of_a_place_the_repository_does_not_have() {
    let plan = |place: &str| answer(&work("change", "plan", &format!("Where: {place}\n{TICKET}")), Job::Plan).last;
    let planned = plan(GUIDE_PATH);
    assert_eq!((items(planned.member("scenarios")).len(), items(planned.member("scenarioProblems")).len()), (2, 0));
    let disputed = plan("docs/none.md");
    assert!(items(disputed.member("scenarios")).is_empty());
    let reasons: Vec<_> =
        items(disputed.member("scenarioProblems")).iter().map(|problem| text(problem.member("reason"))).collect();
    assert_eq!(reasons, ["The repository has no docs/none.md."; 2]);
}

#[test]
fn an_analysis_takes_the_kind_the_expectation_and_the_reason_from_the_ticket() {
    let analysis = |body: &str| {
        let candidate = answer(&work("analysis", "", body), Job::Work).last;
        candidate.member("analysis").clone()
    };
    let bug = analysis(TICKET);
    assert_eq!(text(bug.member("kind")), "bug");
    let expected = |items_of: &Value, member: &str| text(items(items_of)[0].member(member));
    assert_eq!(expected(bug.member("workScope").member("scenarios"), "expectedOutcome"), "The guide's new text.");
    assert_eq!(expected(bug.member("discrepancies"), "expected"), "The guide's new text.");
    let intent = |analysis: &Value| {
        let intent = analysis.member("ticketReview").member("intent");
        (intent.member("present").clone(), text(intent.member("text")))
    };
    assert_eq!(intent(&bug), (true.into(), "People can't read it.".to_owned()));

    let new = analysis(&format!("{NEW_FUNCTIONALITY}\nExpected: More.\n"));
    assert_eq!((text(new.member("kind")), new.member("contractChanges")), ("feature".to_owned(), &true.into()));
    assert_eq!(intent(&new), (false.into(), String::new()), "a reason that is not there is not made up");
    assert!(items(new.member("discrepancies")).is_empty());
}
