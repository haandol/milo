//! The rules between the server's crates, and tests that each check finds what breaks its rule.

testmods::dir!("tests/it");

use std::collections::BTreeSet;
use std::fs;

use crate::graph::{WORKSPACE, example, libraries, workspace_directory};
use crate::layers::{Layer, layers};

/// Fails, naming each finding and what to do instead, unless there is none.
fn refuse(found: &[String], instead: &str) {
    assert!(found.is_empty(), "\n  {}\n{instead}\n", found.join("\n  "));
}

#[test]
fn every_crate_is_in_exactly_one_layer() {
    let (layers, twice) = layers();
    refuse(&twice, "The table of layers names these more than once (crates/architecture/tests/it/layers.rs).");
    refuse(
        &checks::unlisted(&WORKSPACE, &layers),
        "These crates are in no layer, so no rule holds for them. Add each to the layer it belongs to in \
         crates/architecture/tests/it/layers.rs.",
    );
}

#[test]
fn the_table_names_only_crates_of_the_workspace() {
    refuse(
        &checks::absent(&WORKSPACE, &layers().0),
        "The table of layers names these, and the workspace has no such crate. Remove their lines, or correct the name.",
    );
}

#[test]
fn crates_use_only_the_layers_and_libraries_their_layer_may() {
    let (layers, _) = layers();
    let mut broken = String::new();
    for layer in layers.values().copied().collect::<BTreeSet<_>>() {
        let found = checks::beyond_its_layer(&WORKSPACE, &layers, layer);
        if !found.is_empty() {
            broken += &format!("\n{layer:?}:\n  {}\n{}\n", found.join("\n  "), layer.rule().instead);
        }
    }
    assert!(broken.is_empty(), "{broken}");
}

#[test]
fn pure_crates_name_only_libraries_judged_to_be_pure() {
    refuse(
        &checks::unjudged_libraries(&WORKSPACE, &layers().0),
        "These crates do no I/O. Use such a library in the caller and pass its result, or, when it opens no file, socket \
         or process and reads no clock, add it to PURE_LIBRARIES in crates/architecture/tests/it/layers.rs.",
    );
}

#[test]
fn no_program_holds_test_support() {
    refuse(
        &checks::test_support(&WORKSPACE, &layers().0),
        "Test doubles and fixtures never reach a program. Move what the program needs out of the test support crate.",
    );
    // An empty set of programs would pass by checking nothing.
    let api = WORKSPACE.members().any(|package| package.name == "milo-api" && package.programs == ["api"]);
    assert!(api, "the program api is not among the packages read");
}

#[test]
fn time_zones_come_from_the_tz_crate() {
    refuse(
        &checks::other_time_zones(&WORKSPACE, &layers().0),
        "These read time zones that differ between a developer's machine, Lambda and the images. Read a named zone with \
         crates/tz, which embeds the one database, and keep jiff without its default features.",
    );
}

#[test]
fn cargo_runs_the_tests_of_the_targets_that_hold_some_and_of_no_other() {
    let found: Vec<_> = WORKSPACE.members().flat_map(targets::untrue).collect();
    refuse(
        &found,
        "A test in a target with `test = false` never runs, and one without tests is linked and started for nothing after \
         every change below it. Set `test` in the target's section of the crate's Cargo.toml, `[lib]` or `[[bin]]`, to \
         whether its sources hold tests, and `doctest` of `[lib]` to whether their documentation holds an example that \
         is Rust and not marked `ignore`; the default of both is true. A test program always runs.",
    );
    // Sources that are not found would pass by holding nothing.
    let base = WORKSPACE.members().find(|package| package.name == "milo-architecture").expect("this crate");
    assert!(
        base.targets.iter().any(|target| target.src_path.is_file()),
        "the sources of the targets are not there"
    );
}

#[test]
fn the_shared_features_are_those_of_the_whole_workspace() {
    let whole = libraries(&["--workspace"]);
    let shared = libraries(&["--package", "milo-shared-features"]);
    assert!(whole.iter().any(|library| library.starts_with("tokio v")), "the libraries read are not the server's");
    refuse(
        &whole.difference(&shared).cloned().collect::<Vec<_>>(),
        "`cargo test-crate` would compile these libraries again with other features than the whole workspace gives them. \
         Name in crates/shared-features/Cargo.toml every library a crate of the workspace names, with every feature one \
         of them asks for.",
    );
}

#[test]
fn clippy_refuses_io_and_clocks_in_every_domain_crate() {
    let workspace = workspace_directory();
    let read =
        |file: &str| fs::read_to_string(workspace.join(file)).unwrap_or_else(|error| panic!("{file}: {error}"));
    let (layers, _) = layers();
    let files: Vec<_> = WORKSPACE
        .members()
        .filter(|package| layers.get(&package.name).is_some_and(|layer| layer.is_domain()))
        .map(|package| (package.name.as_str(), fs::read_to_string(package.directory.join("clippy.toml")).ok()))
        .collect();
    refuse(
        &clippy::differences(&read("clippy.toml"), &read("crates/domain/clippy.toml"), &files),
        "Clippy reads the clippy.toml of a crate's directory instead of the workspace's. Repeat every entry of \
         server/clippy.toml in crates/domain/clippy.toml, and copy that file into each crate named here.",
    );
}

#[test]
fn a_crate_outside_the_table_and_a_line_without_its_crate_are_found() {
    let (layers, _) = layers();
    let graph = example(&["milo-rules:", "milo-new-rules:", "serde:"]);
    assert_eq!(checks::unlisted(&graph, &layers), ["milo-new-rules"]);
    let absent = checks::absent(&graph, &layers);
    assert_eq!(absent.len(), layers.len() - 1);
    assert!(absent.contains(&"milo-store".to_owned()) && !absent.contains(&"milo-rules".to_owned()));
}

#[test]
fn a_crate_of_a_layer_above_is_found() {
    let (layers, _) = layers();
    let graph = example(&[
        "milo-base:",
        "milo-domain: milo-base",
        "milo-ctx: milo-base",
        "milo-rules: milo-domain milo-ctx",
        "milo-work-domain: milo-rules milo-records",
        "milo-store: milo-domain milo-records",
        "milo-git: milo-store",
        "milo-rt-task: milo-git milo-rt-process milo-store",
        "milo-rt-process: milo-domain",
        "milo-records: milo-store milo-git milo-rt-process",
        "milo-control: milo-records milo-worker",
        "milo-worker!: milo-control milo-deploystep",
        "milo-deploystep!: milo-ctx",
    ]);
    let found = |layer| checks::beyond_its_layer(&graph, &layers, layer);
    assert_eq!(found(Layer::Foundation), [""; 0]);
    assert_eq!(found(Layer::Domain), ["milo-rules → milo-ctx"]);
    assert_eq!(found(Layer::FeatureDomain), ["milo-work-domain → milo-records"]);
    assert_eq!(found(Layer::Store), ["milo-store → milo-records"]);
    assert_eq!(found(Layer::Connectors), ["milo-git → milo-store"]);
    assert_eq!(found(Layer::Runtime), ["milo-rt-task → milo-git", "milo-rt-task → milo-store"]);
    assert_eq!(found(Layer::Api), [""; 0]);
    assert_eq!(found(Layer::Control), ["milo-control → milo-worker"]);
    assert_eq!(found(Layer::Programs), ["milo-worker → milo-deploystep"]);
}

#[test]
fn a_refused_library_is_found_where_it_enters_a_layer() {
    let (layers, _) = layers();
    let graph = example(&[
        "mio:",
        "tokio: mio",
        "quiet: tokio-util",
        "tokio-util: tokio",
        "aws-sdk-s3:",
        "serde:",
        "milo-domain: serde quiet",
        "milo-rules: milo-domain",
        "milo-ctx: tokio",
        "milo-rt-grants: milo-ctx",
        "milo-rt-task: milo-rt-grants aws-sdk-s3",
    ]);
    let found = |layer| checks::beyond_its_layer(&graph, &layers, layer);
    assert_eq!(found(Layer::Domain), ["milo-domain → quiet → tokio-util"]);
    assert_eq!(found(Layer::Runtime), ["milo-rt-task → aws-sdk-s3"]);
    assert_eq!(checks::unjudged_libraries(&graph, &layers), ["milo-domain → quiet"]);
}

#[test]
fn test_support_in_a_program_is_found_with_its_way_there() {
    let (layers, _) = layers();
    let graph = example(&[
        "milo-api!: serde milo-services",
        "serde:",
        "milo-services: milo-apitest",
        "milo-apitest: milo-storetest",
        "milo-storetest:",
        "milo-fixtureserver!: milo-apitest",
        "milo-rt-worker!: serde",
    ]);
    assert_eq!(checks::test_support(&graph, &layers), ["milo-api → milo-services → milo-apitest"]);
}

#[test]
fn another_source_of_time_zones_is_found() {
    let mut graph = example(&[
        "jiff:",
        "jiff-tzdb:",
        "iana-time-zone:",
        "milo-tz: jiff jiff-tzdb",
        "milo-rules: jiff jiff-tzdb",
        "milo-logging: jiff iana-time-zone",
    ]);
    graph.0[0].features = ["alloc", "std", "tz-system", "tzdb-zoneinfo"].map(str::to_owned).to_vec();
    assert_eq!(
        checks::other_time_zones(&graph, &layers().0),
        ["jiff's feature tz-system", "jiff's feature tzdb-zoneinfo", "iana-time-zone", "milo-rules → jiff-tzdb"]
    );
}

#[test]
fn a_domain_crate_whose_clippy_file_lacks_or_loses_an_entry_is_found() {
    let workspace = "disallowed-methods = [\n  { path = \"a::now\" },\n  { path = \"b\" },\n]\nmsrv = \"1\"\n";
    let shared = "# Says why.\ndisallowed-methods = [\n  { path = \"b\" },\n  { path = \"c\" },\n]\n";
    let files = [("same", Some(shared.to_owned())), ("other", Some(workspace.to_owned())), ("none", None)];
    let found = clippy::differences(workspace, shared, &files);
    assert_eq!(
        found,
        [
            "other has another clippy.toml",
            "none has no clippy.toml",
            "the domain crates' clippy.toml lacks disallowed-methods: { path = \"a::now\" }",
            "the domain crates' clippy.toml lacks msrv: \"1\"",
        ]
    );
}
