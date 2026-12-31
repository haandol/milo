//! The changes of integrations, conflict workspaces and repairs.

use cruntime::{EEncoding, RuntimeSnapshot, RuntimeSnapshotFile, RuntimeSnapshotFileKind, RuntimeSnapshotFileMode};
use cstore::{EChangeEncoding, FileChange};
use domain::code_of;

use crate::fixtures::{cases, read};
use crate::trees::{conflict_workspace, integrate_target, repaired_from_tip, snapshot_changes};

const FILES: [(&str, &str); 3] = [
    ("AGENTS.md", "Use node --test. Preserve the approved order lookup contract.\n"),
    ("src/order.ts", "export const message = \"broken\"\n"),
    ("docs/guide.md", "Order lookup guide has a spelling eror.\n"),
];

/// A complete snapshot of [`FILES`] with the changed ones replaced. A file's digest is its text.
fn snapshot(sha: &str, changed: &[(&str, &str)]) -> RuntimeSnapshot {
    let file = |(path, text): (&str, &str)| {
        let text = changed.iter().find(|(changed, _)| *changed == path).map_or(text, |(_, text)| text);
        RuntimeSnapshotFile {
            path: path.to_owned(),
            content: Some(text.to_owned()),
            digest: text.to_owned(),
            ..RuntimeSnapshotFile::new(EEncoding::Utf8, RuntimeSnapshotFileKind::Text)
        }
    };
    RuntimeSnapshot { sha: sha.to_owned(), complete: true, files: FILES.map(file).to_vec() }
}

fn file_mut<'a>(snapshot: &'a mut RuntimeSnapshot, path: &str) -> &'a mut RuntimeSnapshotFile {
    snapshot.files.iter_mut().find(|file| file.path == path).expect("a file at the path")
}

fn paths(changes: &[FileChange]) -> Vec<&str> {
    changes.iter().map(|change| change.path.as_str()).collect()
}

fn text_change(path: &str, content: &str) -> FileChange {
    FileChange {
        path: path.to_owned(),
        content: Some(content.to_owned()),
        ..FileChange::new(EChangeEncoding::Utf8)
    }
}

#[test]
fn an_integration_carries_the_changes_of_the_pull_request() {
    let (base, head) = (snapshot("base", &[]), snapshot("head", &[("docs/guide.md", "fixed\n")]));
    let tip = snapshot("tip", &[("src/order.ts", "moved\n")]);
    let merged = integrate_target(&base, &head, &tip).expect("an integration");
    assert_eq!(merged.changes, [text_change("docs/guide.md", "fixed\n")]);
    assert_eq!((merged.conflicts, merged.binary), (Vec::new(), false));
}

#[test]
fn a_path_both_sides_changed_differently_conflicts() {
    let (base, head) = (snapshot("base", &[]), snapshot("head", &[("docs/guide.md", "fixed\n")]));
    let conflicts = |text| {
        let tip = snapshot("tip", &[("docs/guide.md", text)]);
        integrate_target(&base, &head, &tip).expect("an integration").conflicts
    };
    assert_eq!(paths(&conflicts("rewritten\n")), ["docs/guide.md"]);
    assert_eq!(conflicts("fixed\n"), [], "the same edit on both sides");
}

#[test]
fn nothing_is_integrated_from_trees_that_cannot_be_read() {
    let (base, head) = (snapshot("base", &[]), snapshot("head", &[("docs/guide.md", "fixed\n")]));
    let mut unreadable = head.clone();
    file_mut(&mut unreadable, "docs/guide.md").content = None;
    assert_eq!(integrate_target(&base, &unreadable, &snapshot("tip", &[("src/order.ts", "moved\n")])), None);

    let incomplete = RuntimeSnapshot { complete: false, ..snapshot("tip", &[]) };
    assert_eq!(integrate_target(&base, &head, &incomplete), None);
}

/// A conflict-resolution round starts from the tip with the pull request's clean changes and each conflicting file marked
/// with both versions, the pull request's first.
#[test]
fn a_conflict_workspace_marks_both_versions() {
    let base = snapshot("base", &[]);
    let changed = [("docs/guide.md", "fixed\n"), ("AGENTS.md", "ours\n"), ("src/order.ts", "clean\n")];
    let mut tip = snapshot("tip", &[("docs/guide.md", "rewritten\n")]);
    tip.files.retain(|file| file.path != "AGENTS.md");
    let workspace = conflict_workspace(&snapshot("head", &changed), &tip, &base).expect("a workspace");
    let agents = "<<<<<<< Milo PR\nours\n\n=======\n(이 쪽에서 파일이 삭제되었습니다)\n>>>>>>> 대상 브랜치\n";
    let guide = "<<<<<<< Milo PR\nfixed\n\n=======\nrewritten\n\n>>>>>>> 대상 브랜치\n";
    assert_eq!(
        workspace,
        [
            text_change("AGENTS.md", agents),
            text_change("src/order.ts", "clean\n"),
            text_change("docs/guide.md", guide)
        ]
    );
}

#[test]
fn a_binary_conflict_gets_no_workspace() {
    let (base, head) = (snapshot("base", &[]), snapshot("head", &[("docs/guide.md", "fixed\n")]));
    let mut tip = snapshot("tip", &[("docs/guide.md", "cmV3cml0dGVu")]);
    let guide = file_mut(&mut tip, "docs/guide.md");
    (guide.encoding, guide.kind) = (EEncoding::Base64, RuntimeSnapshotFileKind::Binary);
    assert!(integrate_target(&base, &head, &tip).expect("an integration").binary);
    assert_eq!(conflict_workspace(&head, &tip, &base), None);
}

/// The snapshot with an image, whose content it keeps or leaves out for the snapshot limit.
fn with_image(mut snapshot: RuntimeSnapshot, digest: &str, is_kept: bool) -> RuntimeSnapshot {
    let reason = if is_kept {
        "바이너리 의미는 별도로 검토합니다."
    } else {
        "스냅샷 전체 분석 한도를 초과합니다."
    };
    snapshot.files.push(RuntimeSnapshotFile {
        path: "site-images/hero.png".to_owned(),
        digest: digest.to_owned(),
        mode: Some(RuntimeSnapshotFileMode::The100644),
        content: is_kept.then(|| "AAECAw==".to_owned()),
        reason: Some(reason.to_owned()),
        ..RuntimeSnapshotFile::new(EEncoding::Base64, RuntimeSnapshotFileKind::Binary)
    });
    snapshot
}

/// A binary file a snapshot left out for the snapshot limit keeps its digest, kind and mode, so integrating the target
/// never reads it as changed or deleted, whichever of the three snapshots kept its content.
#[test]
fn an_integration_never_carries_a_binary_a_snapshot_left_out() {
    for kept in [[true, false, false], [false, true, false], [false, false, true], [true, false, true]] {
        let base = with_image(snapshot("base", &[]), "hero", kept[0]);
        let head = with_image(snapshot("head", &[("docs/guide.md", "fixed\n")]), "hero", kept[1]);
        let tip = with_image(snapshot("tip", &[("src/order.ts", "moved\n")]), "hero", kept[2]);
        let merged = integrate_target(&base, &head, &tip).expect("an integration");
        assert_eq!(paths(&merged.changes), ["docs/guide.md"], "kept {kept:?}");
        assert_eq!(merged.conflicts, [], "kept {kept:?}");
        let moved = snapshot_changes(&base, &tip).expect("the target's changes");
        assert_eq!(paths(&moved), ["src/order.ts"], "kept {kept:?}");
    }
}

#[test]
fn a_changed_binary_without_its_content_is_not_carried_over() {
    let base = with_image(snapshot("base", &[]), "hero", true);
    let moved = with_image(snapshot("tip", &[]), "another hero", false);
    assert_eq!(snapshot_changes(&base, &moved), None);
}

#[test]
fn a_repair_turns_the_tip_into_the_repaired_head() {
    for case in cases("repairs") {
        let repair: Vec<FileChange> = read(case.member("repair"));
        let repaired = repaired_from_tip(&read(case.member("tip")), &read(case.member("head")), &repair);
        let failure = repaired.as_ref().err().map(|error| code_of(error).as_str().to_owned());
        assert_eq!(failure, case.string("failure").map(|code| code.lossy().into_owned()), "{}", case.text("name"));
        if let Ok(changes) = repaired {
            assert_eq!(changes, read::<Vec<FileChange>>(case.member("changes")), "{}", case.text("name"));
        }
    }
}
