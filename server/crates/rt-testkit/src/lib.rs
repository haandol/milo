//! Helper programs for tests of the runtime, and what a test tells them; and a stand-in for the browser, which runs in the
//! test itself ([`browser`]).
//!
//! Each program is one file in `src/bin`, and a test starts it by the path [`program`] answers. What such a program
//! reads from its test is a module here, named after the program, so both sides share its types.

pub mod browser;
pub mod codex_app_server;
pub mod isolation_stand_in;
pub mod launch_recorder;
pub mod worker_stand_in;

use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::LazyLock;

/// The path of the program named `name`.
///
/// Cargo builds only the programs of the package it tests, so they are built here, once per test process, with the
/// cargo that runs the tests and beside their other output. Tests that run without cargo find the programs a build of
/// this package put there.
pub fn program(name: &str) -> PathBuf {
    static DIRECTORY: LazyLock<PathBuf> = LazyLock::new(built);
    let program = DIRECTORY.join(name);
    assert!(program.is_file(), "{} is missing: build milo-rt-testkit", program.display());
    program
}

/// The directory of the programs, built when cargo is there.
fn built() -> PathBuf {
    // <target>[/<triple>]/<profile>/(build|deps)/…/<test>, with the programs in <profile>.
    let test = std::env::current_exe().expect("the test executable has a path");
    let mut above = test.ancestors().skip_while(|path| !path.ends_with("build") && !path.ends_with("deps")).skip(1);
    let directory = above.next().expect("cargo built the test");
    let Some(cargo) = std::env::var_os("CARGO") else { return directory.to_owned() };
    let mut build = Command::new(cargo);
    build.current_dir(env!("CARGO_MANIFEST_DIR")).args(["build", "--quiet", "--bins", "--profile"]);
    build.arg(if directory.ends_with("debug") { OsStr::new("dev") } else { name(directory) });
    let mut target = above.next().expect("a profile has a target directory");
    if name(target).to_string_lossy().starts_with(&format!("{}-", std::env::consts::ARCH)) {
        build.arg("--target").arg(name(target));
        target = above.next().expect("a triple has a target directory");
    }
    let status = build.arg("--target-dir").arg(target).status().expect("cargo starts");
    assert!(status.success(), "the helper programs do not build");
    directory.to_owned()
}

fn name(directory: &Path) -> &OsStr {
    directory.file_name().unwrap_or_default()
}
