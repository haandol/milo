//! What a definition file's text becomes in the record of the candidate it yields.

use cstore::{FactoryGoal, FactoryLoopDefinition, FactorySource};
use factory::LOOP_PATH;
use jsjson::{Object, obj};
use profile_domain::parse_definition;
use records::Entry;

use crate::definition_candidate::candidate_record;

fn candidate(active: Option<&Entry<FactoryLoopDefinition>>, text: &str) -> Object {
    let parsed = parse_definition(text, FactoryGoal::Factory).expect("a valid definition");
    let source = FactorySource {
        path: LOOP_PATH.to_owned(),
        commit: "0123456789".to_owned(),
        digest: "digest".to_owned(),
        content_digest: None,
    };
    candidate_record(active, &parsed, source)
}

/// The candidate as an administrator activated it.
fn activated(candidate: Object) -> Entry<FactoryLoopDefinition> {
    let mut record =
        obj! { "id" => "active", "projectId" => "p", "revision" => 1, "createdAt" => 1, "updatedAt" => 1 };
    record.extend(candidate.iter());
    Entry::read(record.to_json().into()).expect("a definition")
}

#[test]
fn a_candidate_keeps_what_each_check_declares() {
    let candidate = candidate(
        None,
        "---
checks:
  - { name: guide, command: [npm, run, lint], kind: lint, timeoutMs: 300000 }
  - { name: plain, command: [node, check.mjs] }
---
",
    );
    let checks = [
        obj! {
            "name" => "guide", "command" => ["npm", "run", "lint"], "kind" => "lint", "timeoutMs" => 300_000,
        },
        obj! { "name" => "plain", "command" => ["node", "check.mjs"] },
    ];
    assert_eq!(*candidate.member("checks"), checks.into());
}

#[test]
fn a_candidate_holds_what_its_file_leaves_out_exactly_as_the_active_definition_does() {
    // Another writer's order of members, which this one would not choose.
    let limits = obj! { "tokens" => 1_000_000, "activeMs" => 60_000, "rounds" => 2 };
    let active = activated(
        candidate(
            None,
            "---
schedule: { unit: week, weekday: 1, time: \"09:30\", timezone: UTC }
hooks: { before_run: make deps, timeout_ms: 90000 }
tools: { python: \"3.12\", node: \"24\" }
---
Improve the factory.
",
        )
        .with("limits", limits),
    );
    let later =
        candidate(Some(&active), "---\nmetrics: { goal: ci_first_pass }\nhooks: { after_run: make clean }\n---\n");
    for member in ["schedule", "limits", "checks", "tools", "instructions"] {
        assert_eq!(later.member(member).to_json(), active.object().member(member).to_json(), "{member}");
    }
    assert_eq!(later.text("parentId"), "active");
    let hooks = obj! { "beforeRun" => "make deps", "afterRun" => "make clean", "timeoutMs" => 90_000 };
    assert_eq!(*later.member("hooks"), hooks.into());
}
