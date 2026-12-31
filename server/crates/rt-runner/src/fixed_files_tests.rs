use cruntime::{
    CandidateCoverage, ECoverageStatus as Status, EEncoding, RuntimeSnapshotFile, RuntimeSnapshotFileKind,
};

use crate::fixed_files::{cite, cover};

/// Files whose digest names them.
fn files(paths: &[&str]) -> Vec<RuntimeSnapshotFile> {
    let file = |path: &&str| RuntimeSnapshotFile {
        path: path.to_string(),
        digest: format!("digest of {path}"),
        ..RuntimeSnapshotFile::new(EEncoding::Utf8, RuntimeSnapshotFileKind::Text)
    };
    paths.iter().map(file).collect()
}

fn entry(path: &str, status: Status, reason: &str) -> CandidateCoverage {
    CandidateCoverage { path: path.to_owned(), reason: reason.to_owned(), ..CandidateCoverage::new(status) }
}

#[test]
fn every_fixed_file_gets_the_closest_coverage_entry() {
    let given = vec![
        entry("web/**", Status::Analyzed, "Read."),
        entry("web/gen/**", Status::Excluded, "Generated."),
        entry("web/gen/c.ts", Status::Unknown, "Unclear."),
        // It accounts for no file, so it changes nothing.
        entry("gone/**", Status::Analyzed, "Read."),
    ];
    let uncovered = |path| entry(path, Status::Unknown, "The import did not account for this file.");
    let expected = [
        uncovered("README.md"),
        entry("web/a.ts", Status::Analyzed, "Read."),
        entry("web/gen/b.ts", Status::Excluded, "Generated."),
        entry("web/gen/c.ts", Status::Unknown, "Unclear."),
        uncovered("webapp/d.ts"),
    ];
    let fixed = files(&["README.md", "web/a.ts", "web/gen/b.ts", "web/gen/c.ts", "webapp/d.ts"]);
    assert_eq!(cover(given, &fixed), expected);
}

#[test]
fn a_repeated_path_and_an_unknown_file_are_kept_for_the_control_service_to_refuse() {
    let read = entry("README.md", Status::Analyzed, "Read.");
    for wrong in
        [entry("README.md", Status::Excluded, "Generated."), entry("missing.md", Status::Analyzed, "Read.")]
    {
        let covered = cover(vec![read.clone(), wrong.clone()], &files(&["README.md"]));
        assert_eq!(covered, [read.clone(), wrong]);
    }
}

#[test]
fn evidence_of_a_fixed_file_gets_the_file_s_own_digest() {
    let answer = |fixed: &str, wrong: &str| {
        let text = format!(
            r#"{{"list":[{{"path":"a.md","digest":"{fixed}","quote":"<q> & 1.50"}},{{"path":"@request","digest":"kept","quote":"q"}}],
            "nested":{{"evidence":[{{"path":"a.md","digest":"{wrong}","quote":"q"}},{{"path":"b.md","digest":"kept","quote":"q"}}]}},
            "other":{{"path":"a.md","digest":"not evidence"}},"number":1.50}}"#
        );
        jsjson::parse(&text).unwrap()
    };
    let mut cited = answer("anything", "wrong");
    cite(&mut cited, &files(&["a.md"]));
    assert_eq!(cited, answer("digest of a.md", "digest of a.md"));
}
