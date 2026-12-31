//! What `cargo test` says of a crate whose test program declares its modules with the macro.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

/// A root that takes its modules from its directory.
const ROOT: &str = "testmods::dir!(\"tests/it\");\n";

/// The new crate `name` with the test program `tests/it`, whose root is `root`. It is among what cargo builds for this
/// program, and needs no library that would then be built for the machine that compiles the macro, too.
fn package(name: &str, root: &str) -> PathBuf {
    let directory = Path::new(env!("CARGO_TARGET_TMPDIR")).join(name);
    if directory.exists() {
        fs::remove_dir_all(&directory).expect("the crate of an earlier run is removed");
    }
    let manifest = format!(
        "[package]\nname = \"told\"\nedition = \"2024\"\n\n[workspace]\n\n[dev-dependencies]\nmilo-testmods = {{ path = {:?} }}\n",
        env!("CARGO_MANIFEST_DIR")
    );
    write(&directory, "Cargo.toml", &manifest);
    // The declared compiler, wherever cargo builds and however this program was started.
    let toolchain = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../rust-toolchain.toml");
    fs::copy(toolchain, directory.join("rust-toolchain.toml")).expect("the toolchain");
    write(&directory, "src/lib.rs", "");
    write(&directory, "tests/it/main.rs", root);
    directory
}

fn write(package: &Path, file: &str, text: &str) {
    let path = package.join(file);
    fs::create_dir_all(path.parent().expect("a directory")).expect("the directory");
    fs::write(path, text).expect("the file");
}

/// Whether the tests of the package pass, and what cargo and they print.
fn tested(package: &Path) -> (bool, String) {
    let output = Command::new(env!("CARGO"))
        .args(["test", "--offline", "--test", "it"])
        .current_dir(package)
        .env("CARGO_TARGET_DIR", package.join("target"))
        .output()
        .expect("cargo starts");
    (
        output.status.success(),
        [output.stdout, output.stderr].map(|text| String::from_utf8_lossy(&text).into_owned()).concat(),
    )
}

#[test]
fn a_file_added_after_the_build_is_reported_until_it_is_compiled() {
    let package = package("changes", ROOT);
    write(&package, "tests/it/one.rs", "#[test]\nfn passes() {}\n");
    write(&package, "tests/it/notes.txt", "no module");
    let (passed, output) = tested(&package);
    assert!(passed && output.contains("test one::passes ... ok"), "{output}");

    write(&package, "tests/it/two.rs", "#[test]\nfn fails() {\n    panic!(\"it ran\");\n}\n");
    write(&package, "tests/it/no_module/part.rs", "");
    let (passed, output) = tested(&package);
    assert!(!passed && output.contains("[\"two.rs\"]") && output.contains("touch tests/it/main.rs"), "{output}");
    assert!(!output.contains("it ran"), "{output}");

    // The same root with a new time.
    write(&package, "tests/it/main.rs", ROOT);
    let (passed, output) = tested(&package);
    assert!(!passed && output.contains("it ran") && !output.contains("two.rs\"]"), "{output}");
}

#[test]
fn a_module_that_becomes_a_directory_keeps_its_tests() {
    let package = package("directory", ROOT);
    write(&package, "tests/it/one.rs", "#[test]\nfn passes() {}\n");
    let (passed, output) = tested(&package);
    assert!(passed && output.contains("test one::passes ... ok"), "{output}");

    fs::remove_file(package.join("tests/it/one.rs")).expect("the file goes");
    write(&package, "tests/it/one/mod.rs", "mod part;\n");
    write(&package, "tests/it/one/part.rs", "#[test]\nfn passes() {}\n");
    let (passed, output) = tested(&package);
    assert!(passed && output.contains("test one::part::passes ... ok"), "{output}");

    write(&package, "tests/it/later/mod.rs", "#[test]\nfn passes() {}\n");
    let (passed, output) = tested(&package);
    assert!(!passed && output.contains("[\"later\"]"), "{output}");
}

#[test]
fn a_directory_that_is_not_there_or_holds_no_module_does_not_compile() {
    for (name, root, reason) in [
        ("other", "testmods::dir!(\"tests/other\");", "tests/other: "),
        ("empty", "testmods::dir!(\"tests/it\");", "tests/it holds no module"),
        ("unnamed", "testmods::dir!(tests);", "name one directory of the crate, as a string"),
    ] {
        let package = package(name, root);
        let (passed, output) = tested(&package);
        assert!(!passed && output.contains(reason), "{root}: {output}");
    }
}
