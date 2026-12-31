//! The rules on source trees and harness documents, answered as recorded.

mod decisions;
mod evaluation;
mod guidance;
mod trees;

use std::collections::HashSet;
use std::sync::LazyLock;

use cruntime::{RuntimeSnapshot, RuntimeSnapshotFile};
use cstore::{BaselineChangeArtifact, DevelopmentCheck, FileChange};
use jsjson::Value;
use serde::{Deserialize, Serialize};
use workscope::baseline::*;

use crate::recorded::{Recording, decode};

static RECORDING: LazyLock<Recording> = LazyLock::new(|| {
    let recording = include_str!("../../../testdata/baseline/typescript-cases.json");
    Recording::new(recording, answer).with_unordered("acceptedDecisionPaths")
});

/// What the rules answer for a baseline candidate's changes: the guidance after them, the checks it leaves
/// undocumented and what each change is for.
#[derive(Serialize, Deserialize)]
struct GuidanceAnswer {
    texts: Vec<Option<String>>,
    undocumented: Vec<DevelopmentCheck>,
    artifacts: Vec<BaselineChangeArtifact>,
}

fn answer(call: &str, args: &Value) -> Value {
    fn json(answer: impl Serialize) -> Value {
        jsjson::to_value(&answer).unwrap()
    }
    let snapshot = |key: &str| decode::<RuntimeSnapshot>(args.member(key));
    let file = |key: &str| decode::<Option<RuntimeSnapshotFile>>(args.member(key));
    let changes = || decode::<Vec<FileChange>>(args.member("changes"));
    let checks = || decode::<Vec<DevelopmentCheck>>(args.member("checks"));
    match call {
        "sameSourceFile" => json(same_source_file(file("prior").as_ref(), file("next").as_ref())),
        "changesBetween" => {
            let leave: HashSet<String> = decode(args.member("leave"));
            json(changes_between(&snapshot("base"), &snapshot("head"), &leave))
        }
        "treeIsSourcePlusChanges" => {
            json(tree_is_source_plus_changes(&snapshot("source"), &changes(), &snapshot("tree")))
        }
        "changeKeepsSource" => {
            let change: FileChange = decode(args.member("change"));
            json(change_keeps_source(&change, file("file").as_ref()))
        }
        "resultingText" => {
            let path: String = decode(args.member("path"));
            json(resulting_text(&snapshot("source"), &changes(), &path))
        }
        "undocumentedChecks" => {
            let guidance: Vec<Option<String>> = decode(args.member("guidance"));
            json(undocumented_checks(&checks(), &borrowed(&guidance)))
        }
        "guidance" => {
            let (snapshot, changes) = (snapshot("snapshot"), changes());
            let texts: Vec<Option<String>> = ["AGENTS.md", "docs/development.md"]
                .map(|path| resulting_text(&snapshot, &changes, path).map(|text| text.into_owned()))
                .into();
            json(GuidanceAnswer {
                undocumented: undocumented_checks(&checks(), &borrowed(&texts)),
                artifacts: changes.iter().map(|change| harness_artifact(&change.path)).collect(),
                texts,
            })
        }
        "acceptedDecisionPaths" => {
            let mut paths: Vec<String> = accepted_decision_paths(&snapshot("snapshot")).into_iter().collect();
            paths.sort();
            json(paths)
        }
        _ => panic!("the recording calls an unknown rule {call:?}"),
    }
}

fn borrowed(texts: &[Option<String>]) -> Vec<Option<&str>> {
    texts.iter().map(Option::as_deref).collect()
}

#[test]
fn every_recorded_rule_call_is_answered_as_recorded() {
    RECORDING.replay_all(80);
}
