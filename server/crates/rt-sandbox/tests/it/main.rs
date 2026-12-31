testmods::dir!("tests/it");

// The isolation is refused on every other system.

use std::path::{Path, PathBuf};
use std::time::Duration;

use base::Error;
use cruntime::RuntimeError;
use rt_process::RuntimeFailure;
use tempfile::TempDir;

const SECOND: Duration = Duration::from_secs(1);

/// A new directory whose path has no link in it, as the isolation mounts it. The path is short, so a proxy socket inside
/// it stays within the limit of a Unix socket's path.
fn directory() -> TempDir {
    let parent = std::env::temp_dir().canonicalize().unwrap();
    tempfile::Builder::new().prefix("milo-").tempdir_in(parent).unwrap()
}

/// A new directory in `parent`.
fn below(parent: &Path, path: &str) -> PathBuf {
    let path = parent.join(path);
    std::fs::create_dir_all(&path).unwrap();
    path
}

/// The names in a directory, sorted.
fn entries(directory: &Path) -> Vec<String> {
    let entries = std::fs::read_dir(directory).unwrap();
    let mut names: Vec<_> = entries.map(|entry| entry.unwrap().file_name().into_string().unwrap()).collect();
    names.sort();
    names
}

/// Some executable that exists.
fn executable() -> String {
    std::env::current_exe().unwrap().canonicalize().unwrap().into_os_string().into_string().unwrap()
}

/// The bin directory of an installed tool inside the isolation.
fn bin_path(name: &str, version: &str) -> String {
    format!("/opt/milo-tools/installs/{name}/{version}/bin")
}

fn strings<const N: usize>(words: [&str; N]) -> Vec<String> {
    words.map(str::to_owned).into()
}

#[track_caller]
fn assert_code(error: &Error, code: RuntimeError) {
    assert_eq!(RuntimeFailure::code_of(error), Some(code), "{error}");
}

#[test]
fn a_shell_word_is_one_word_whatever_it_holds() {
    assert_eq!(rt_sandbox::shell_word("python@3.13"), "'python@3.13'");
    let word = "it's $HOME `id` \"x\"\n\\";
    let script = format!("printf %s {}", rt_sandbox::shell_word(word));
    let printed = std::process::Command::new("/bin/sh").args(["-c", &script]).output().unwrap();
    assert_eq!(printed.stdout, word.as_bytes());
}
