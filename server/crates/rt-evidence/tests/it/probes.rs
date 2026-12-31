use std::fs;
use std::time::Duration;

use base::Result;
use cruntime::{EvaluationProbe, EvaluationProbeFile, EvaluationProbesOutputProbe, RuntimeError};
use ctx::Ctx;
use rt_evidence::evaluationfiles::{
    MalformedProbe, PLAN_FILE, PROBE_BYTES, PROBE_OUTPUT_CHARS, PROBE_TIMEOUT, confined, evaluation_document,
    place_probe, plan_snapshot, read_probes, validate_probe,
};
use rt_workspace::{Tree, Workspace, prepare};
use tempfile::TempDir;

use crate::fixture::{Planned, assert_refused, declare, evaluator, link, open_to_others, planned, strings, write};

fn probe(scenario: &str, files: &[(&str, &str)]) -> EvaluationProbe {
    let file =
        |(path, content): &(&str, &str)| EvaluationProbeFile { path: (*path).into(), content: (*content).into() };
    EvaluationProbe {
        scenario_id: scenario.into(),
        files: files.iter().map(file).collect(),
        command: strings(&["node", files[0].0]),
    }
}

#[test]
fn the_declared_probes_are_read_from_the_evaluation_directory() {
    let root = evaluator([
        (".milo-evaluation/balance.cjs", "balance"),
        (".milo-evaluation/lib/shared.cjs", "shared"),
        (".milo-evaluation/notes.cjs", "notes"),
        (".milo-evaluation/unplanned.cjs", "unplanned"),
        (".milo-evaluation/second-take.cjs", "second"),
    ]);
    // The workspace is read through its resolved path.
    let elsewhere = tempfile::tempdir().unwrap();
    link(elsewhere.path(), "link", root.path());
    let declared = [
        declare(
            "balance-after",
            &[".milo-evaluation/balance.cjs", ".milo-evaluation/lib/shared.cjs", ".milo-evaluation/balance.cjs"],
        ),
        declare("unplanned", &[".milo-evaluation/unplanned.cjs"]),
        declare("balance-after", &[".milo-evaluation/second-take.cjs"]),
        declare("notes-kept", &[".milo-evaluation/notes.cjs"]),
    ];
    let scenarios = strings(&["balance-after", "notes-kept"]);
    let probes = read_probes(&elsewhere.path().join("link"), &declared, &scenarios).unwrap();
    let want = [
        probe(
            "balance-after",
            &[(".milo-evaluation/balance.cjs", "balance"), (".milo-evaluation/lib/shared.cjs", "shared")],
        ),
        probe("notes-kept", &[(".milo-evaluation/notes.cjs", "notes")]),
    ];
    assert_eq!(probes, want);
    assert_eq!(read_probes(root.path(), &[], &scenarios).unwrap(), []);
}

#[test]
fn a_probe_file_outside_the_evaluation_directory_is_refused() {
    let elsewhere = evaluator([("secret.txt", "secret"), (".milo-evaluation/secret.cjs", "secret")]);
    let root = evaluator([("ledger.txt", "ledger"), ("PLAN.json", "{}"), (".milo-evaluation/ok.cjs", "ok")]);
    link(root.path(), ".milo-evaluation/escape.cjs", elsewhere.path().join("secret.txt"));
    link(root.path(), ".milo-evaluation/ledger.cjs", root.path().join("ledger.txt"));
    let outside = elsewhere.path().file_name().unwrap().to_str().unwrap();
    let absolute = elsewhere.path().join(".milo-evaluation/secret.cjs");
    for path in [
        "ledger.txt",
        "PLAN.json",
        ".milo-evaluation/escape.cjs",
        ".milo-evaluation/ledger.cjs",
        ".milo-evaluation/missing.cjs",
        ".milo-evaluation/../ledger.txt",
        &format!("../{outside}/secret.txt"),
        &format!("../{outside}/.milo-evaluation/secret.cjs"),
        absolute.to_str().unwrap(),
        ".milo-evaluation/ok.cjs\0",
    ] {
        let declared = [declare("s", &[".milo-evaluation/ok.cjs", path])];
        let result = read_probes(root.path(), &declared, &strings(&["s"]));
        assert!(result.is_err(), "{path}");
        assert_refused(result, RuntimeError::InvalidInput);
    }
}

#[test]
fn a_linked_file_inside_the_evaluation_directory_is_read() {
    let root = evaluator([(".milo-evaluation/real.cjs", "real")]);
    link(root.path(), ".milo-evaluation/relative.cjs", "real.cjs");
    link(
        root.path(),
        ".milo-evaluation/absolute.cjs",
        root.path().canonicalize().unwrap().join(".milo-evaluation/real.cjs"),
    );
    let files = [(".milo-evaluation/relative.cjs", "real"), (".milo-evaluation/absolute.cjs", "real")];
    let declared = [declare("s", &files.map(|(path, _)| path))];
    assert_eq!(read_probes(root.path(), &declared, &strings(&["s"])).unwrap(), [probe("s", &files)]);
}

#[test]
fn a_probe_of_another_shape_is_malformed() {
    let root = evaluator([(".milo-evaluationX/near.cjs", "near"), (".milo-evaluation/ok.cjs", "ok")]);
    let ok = || declare("s", &[".milo-evaluation/ok.cjs"]);
    let with_command = |command: &[&str]| EvaluationProbesOutputProbe { command: strings(command), ..ok() };
    // A file beside the evaluation directory resolves next to its name, but is not under it.
    let sibling = declare("s", &[".milo-evaluationX/near.cjs"]);
    let no_files = EvaluationProbesOutputProbe { paths: Vec::new(), ..ok() };
    for declared in [sibling, no_files, with_command(&[]), with_command(&[""]), with_command(&[&"😀".repeat(501)])]
    {
        let refused = read_probes(root.path(), std::slice::from_ref(&declared), &strings(&["s"])).unwrap_err();
        assert!(refused.find::<MalformedProbe>().is_some(), "{declared:?}: {refused}");
    }
}

#[test]
fn a_probe_stays_within_the_contracts_lengths_and_paths() {
    let ok = probe("s", &[(".milo-evaluation/ok.cjs", "ok")]);
    assert_eq!(validate_probe(&ok), Ok(()));
    assert_eq!(validate_probe(&EvaluationProbe { scenario_id: "s".repeat(200), ..ok.clone() }), Ok(()));
    assert_eq!(
        validate_probe(&EvaluationProbe { scenario_id: "s".repeat(201), ..ok.clone() }),
        Err(MalformedProbe)
    );
    let deep = |length: usize| format!(".milo-evaluation/{}", "x".repeat(length - 17));
    let at = |path: &str| EvaluationProbe { command: strings(&["node"]), ..probe("s", &[(path, "")]) };
    assert_eq!(validate_probe(&at(&deep(2000))), Ok(()));
    for path in [
        ".milo-evaluation/",
        ".milo-evaluation//x",
        ".milo-evaluation/./x",
        ".milo-evaluation/../x",
        "/.milo-evaluation/x",
        ".milo-evaluation\\x",
        ".milo-evaluation/\u{1}",
        &deep(2001),
    ] {
        assert_eq!(validate_probe(&at(path)), Err(MalformedProbe), "{path:?}");
    }
    let eleven = probe("s", &[(".milo-evaluation/ok.cjs", ""); 11]);
    assert_eq!(validate_probe(&eleven), Err(MalformedProbe));
    let long = "x".repeat(PROBE_BYTES + 1);
    assert_eq!(validate_probe(&probe("s", &[(".milo-evaluation/ok.cjs", &long)])), Err(MalformedProbe));
}

/// The size counts the text as it is decoded, so each invalid byte counts as a replacement character's three.
#[test]
fn the_probe_files_of_an_evaluation_are_limited_together() {
    let root = evaluator([
        (".milo-evaluation/a.cjs", vec![b'a'; 100_000]),
        (".milo-evaluation/b.cjs", vec![b'b'; 100_000]),
        (".milo-evaluation/c.cjs", b"c".to_vec()),
        (".milo-evaluation/broken.bin", vec![0xff; 70_000]),
    ]);
    let [a, b, c] = ["a", "b", "c"].map(|name| declare(name, &[&format!(".milo-evaluation/{name}.cjs")]));
    let broken = declare("broken", &[".milo-evaluation/broken.bin"]);
    let read = |declared: &[EvaluationProbesOutputProbe]| -> Result<_> {
        read_probes(root.path(), declared, &strings(&["a", "b", "c", "broken"]))
    };
    assert_eq!(read(&[a.clone(), b.clone()]).unwrap().len(), 2);
    assert_refused(read(&[a, b, c.clone()]), RuntimeError::InvalidInput);
    assert_refused(read(std::slice::from_ref(&broken)), RuntimeError::InvalidInput);
    // A skipped probe's files are never read or counted.
    assert_eq!(read_probes(root.path(), &[broken, c], &strings(&["c"])).unwrap().len(), 1);
}

#[test]
fn a_probe_is_placed_private_to_the_runtime() {
    let root = tempfile::tempdir().unwrap();
    let files = [(".milo-evaluation/deep/probe.cjs", "probe 😀"), (".milo-evaluation/other.cjs", "")];
    place_probe(root.path(), &probe("s", &files)).unwrap();
    for (path, content) in files {
        assert_eq!(fs::read_to_string(root.path().join(path)).unwrap(), content);
        assert_eq!(open_to_others(&root.path().join(path)), 0);
    }
    assert_eq!(open_to_others(&root.path().join(".milo-evaluation/deep")), 0);
    place_probe(root.path(), &probe("s", &[(files[0].0, "again")])).unwrap();
    assert_eq!(fs::read_to_string(root.path().join(files[0].0)).unwrap(), "again");
}

#[test]
fn a_probe_is_never_placed_outside_its_workspace() {
    let root = evaluator([("workspace/README.md", ""), ("elsewhere/README.md", "")]);
    let workspace = root.path().join("workspace");
    let good = (".milo-evaluation/ok.cjs", "ok");
    for path in ["../outside.cjs", "/outside.cjs", ".milo-evaluation/../../outside.cjs"] {
        assert_refused(place_probe(&workspace, &probe("s", &[good, (path, "x")])), RuntimeError::InvalidInput);
    }
    assert!(!root.path().join("outside.cjs").exists());
    // Nothing of a refused probe is placed, and a link does not lead out of the workspace.
    assert!(!workspace.join(good.0).exists());
    link(&workspace, ".milo-evaluation", "../elsewhere");
    assert!(place_probe(&workspace, &probe("s", &[good])).is_err());
    assert!(!root.path().join("elsewhere/ok.cjs").exists());
}

/// The evaluator's workspace, which holds only the plan file, and its tree.
async fn prepared() -> (TempDir, Workspace, Tree) {
    let Planned { plan, approved, .. } = planned();
    let snapshot = plan_snapshot(&evaluation_document(&plan, &approved).unwrap()).unwrap();
    let root = tempfile::tempdir().unwrap();
    let workspace = prepare(&Ctx::background(), root.path(), &snapshot, &[]).await.unwrap();
    let before = workspace.tree().unwrap();
    assert!(before.keys().eq([PLAN_FILE]));
    (root, workspace, before)
}

#[tokio::test]
async fn the_probe_writer_is_confined_to_its_evaluation_directory() {
    let (_root, workspace, before) = prepared().await;
    write(&workspace.path, ".milo-evaluation/balance.cjs", "probe");
    assert!(confined(&workspace, &before));

    let changes: [(&str, fn(&Workspace)); 5] = [
        ("a file beside the plan", |workspace| write(&workspace.path, "ledger.txt", "outside")),
        ("the plan file", |workspace| write(&workspace.path, PLAN_FILE, "outside")),
        ("a removed plan file", |workspace| fs::remove_file(workspace.path.join(PLAN_FILE)).unwrap()),
        ("a sibling directory", |workspace| write(&workspace.path, ".milo-evaluationX/near.cjs", "near")),
        // A tree with a link can no longer be read.
        ("a symbolic link", |workspace| {
            write(&workspace.path, ".milo-evaluation/a.cjs", "a");
            link(&workspace.path, ".milo-evaluation/link.cjs", "a.cjs");
        }),
    ];
    for (name, change) in changes {
        let (_root, workspace, before) = prepared().await;
        change(&workspace);
        assert!(!confined(&workspace, &before), "{name}");
    }
}

#[test]
fn a_probes_run_and_its_kept_output_are_bounded() {
    assert_eq!((PROBE_TIMEOUT, PROBE_OUTPUT_CHARS, PROBE_BYTES), (Duration::from_secs(120), 2_000, 200_000));
}
