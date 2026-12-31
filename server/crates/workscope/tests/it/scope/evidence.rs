//! The citation rules every claim of a candidate uses.

use cruntime::{EEncoding, RuntimeSnapshot, RuntimeSnapshotFile, RuntimeSnapshotFileKind};
use workscope::scope::{snapshot_files_by_path, valid_evidence};

use super::RECORDING;

#[test]
fn evidence_binds_claims_to_exact_bytes() {
    for (name, valid) in [
        ("none", false),
        ("one exact", true),
        ("empty quote", false),
        ("absent quote", false),
        ("other digest", false),
        ("missing file", false),
        ("several exact", true),
        ("one of several stale", false),
        ("repeated path keeps the first", true),
        ("repeated path ignores the second", false),
        ("repeated path among several", false),
        ("unreadable file", false),
    ] {
        assert_eq!(RECORDING.answer::<bool>("validEvidence", &format!("evidence/{name}")), valid, "{name}");
    }
}

#[test]
fn only_an_accepted_indexed_decision_is_a_contract() {
    for (name, accepted) in [
        ("one exact", true),
        ("undated accepted", true),
        ("code among contracts", true),
        ("draft", false),
        ("index disagrees with document", false),
        ("other digest", false),
        ("index malformed date", false),
        ("index trailing space", false),
        ("index lowercase", false),
        ("unreadable index", false),
        ("index without categories", false),
        ("category without decisions", false),
        ("null decisions", false),
        ("null record first", false),
        ("empty index", false),
        ("decisions as one record", true),
        ("accepted record beside a proposed one", true),
    ] {
        let answer: bool = RECORDING.answer("hasAcceptedContractEvidence", &format!("evidence/{name}"));
        assert_eq!(answer, accepted, "{name}");
    }
}

#[test]
fn a_citation_of_either_contract_binds_the_same_bytes() {
    let snapshot = RuntimeSnapshot {
        sha: "s".into(),
        complete: true,
        files: vec![RuntimeSnapshotFile {
            path: "a.md".into(),
            content: Some("Only authorized users may read orders.".into()),
            digest: "d".into(),
            encoding: EEncoding::Utf8,
            kind: RuntimeSnapshotFileKind::Text,
            mode: None,
            reason: None,
        }],
    };
    let stored = cstore::Evidence { path: "a.md".into(), digest: "d".into(), quote: "authorized".into() };
    let running = cruntime::Evidence { path: "a.md".into(), digest: "d".into(), quote: "authorized".into() };
    assert!(valid_evidence(&[stored], &snapshot));
    assert!(valid_evidence(&[running], &snapshot));
    let files = snapshot_files_by_path(&snapshot);
    assert_eq!(files.len(), 1);
    assert_eq!(files["a.md"].digest, "d");
}
