use std::ffi::{OsStr, OsString};
use std::io::{self, ErrorKind, Read};
use std::os::unix::ffi::OsStrExt;
use std::path::Path;

use base::{Result, ResultExt};
use cap_std::ambient_authority;
use cap_std::fs::{Dir, FileType, MetadataExt};
use cruntime::{
    Action, RuntimeWorkResultUiReportRefused, RuntimeWorkResultUiReportRefusedReason as Reason, UI_TEST_SHOTS_MAX,
    UI_TESTS_MAX, UiTest,
};
use domain::EVALUATION_DIRECTORY;

/// Where the probe writer puts its UI tests, one file per scenario. The files are review evidence the runner reads back
/// and removes before the judge starts; they never decide a scenario.
pub const UI_TEST_DIRECTORY: &str = ".milo-evaluation/ui";

/// The most bytes one UI test file holds.
const FILE_BYTES: usize = 50_000;

/// The most bytes the UI test files read hold together.
const TOTAL_BYTES: usize = 100_000;

/// The most refusals one evaluation reports.
const REFUSALS_MAX: usize = 20;

/// The most UTF-16 code units of a refused file's path.
const REFUSED_FILE_MAX: usize = 100;

/// A UI test file the runner did not take, with the reason the contract names.
pub type UiRefusal = RuntimeWorkResultUiReportRefused;

/// What the UI tests of an evaluation may name.
#[derive(Clone, Copy, Debug)]
pub struct UiTestScope<'a> {
    pub scenarios: &'a [String],
    /// The names of the declared test accounts.
    pub accounts: &'a [String],
    /// Whether a sign-in is declared, without which no test starts signed in.
    pub login: bool,
}

/// The UI tests the probe writer left, and its files the runner did not take.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct WrittenUiTests {
    pub tests: Vec<UiTest>,
    pub refused: Vec<UiRefusal>,
}

/// Reads the UI tests the probe writer left in [`UI_TEST_DIRECTORY`] of the workspace, in file name order, and never
/// fails: whatever it cannot take is a refusal, so a UI test file never makes an evaluation invalid. It reads only
/// regular files directly in the directory and never leaves the workspace; a directory that is not one, or that a
/// symbolic link stands for, is one unsafe-path refusal of the directory.
///
/// A file that is one of `probe_files`, or a directory that holds one, belongs to a probe and is refused unread. A file
/// is an unsafe path when it is not a regular file or its name is not a UI test name; past the first five files read, or
/// over 50,000 bytes alone or 100,000 together, it is over the limit; one that is not a contract UI test is malformed. A
/// test is refused when its scenario is not in scope, when an earlier file already holds a test of the scenario, when it
/// or a fill value names an account outside the scope, when it names an account and no sign-in is declared, or when it
/// takes more than three screenshots. At most twenty refusals are kept, the first in file name order.
pub fn read_ui_tests(workspace: &Path, scope: UiTestScope<'_>, probe_files: &[String]) -> WrittenUiTests {
    let mut written = WrittenUiTests::default();
    let (directory, entries) = match list_ui_tests(workspace) {
        Ok(Some(listed)) => listed,
        Ok(None) => return written,
        Err(_) => {
            written.refuse(UI_TEST_DIRECTORY.as_bytes(), Reason::UnsafePath.into());
            return written;
        }
    };
    let mut reader = Reader { directory, scope, probe_files, files: 0, bytes: 0 };
    for (name, kind) in entries {
        match reader.take(&name, kind, &written.tests) {
            Ok(test) => written.tests.push(test),
            Err(refusal) => written.refuse(&ui_path(&name), refusal),
        }
    }
    written
}

/// Why a file is not taken, with the scenario it tests once that is known.
struct Refusal {
    reason: Reason,
    scenario_id: Option<String>,
}

impl From<Reason> for Refusal {
    fn from(reason: Reason) -> Refusal {
        Refusal { reason, scenario_id: None }
    }
}

impl WrittenUiTests {
    fn refuse(&mut self, file: &[u8], Refusal { reason, scenario_id }: Refusal) {
        if self.refused.len() < REFUSALS_MAX {
            self.refused.push(UiRefusal { file: refused_file(file), reason, scenario_id });
        }
    }
}

/// The UI test directory with its entries in name order, or None when there is none. One that is no directory, or that a
/// symbolic link stands for, is an error.
fn list_ui_tests(workspace: &Path) -> io::Result<Option<(Dir, Vec<(OsString, FileType)>)>> {
    let root = Dir::open_ambient_dir(workspace, ambient_authority())?;
    for path in [evaluation_directory(), UI_TEST_DIRECTORY] {
        match file_type(&root, path)? {
            None => return Ok(None),
            Some(kind) if kind.is_dir() => {}
            Some(_) => return Err(ErrorKind::NotADirectory.into()),
        }
    }
    let directory = root.open_dir(UI_TEST_DIRECTORY)?;
    let entries = entries(&directory)?;
    Ok(Some((directory, entries)))
}

fn evaluation_directory() -> &'static str {
    EVALUATION_DIRECTORY.trim_end_matches('/')
}

/// What the path itself is, without following a link; None when nothing is there.
fn file_type(root: &Dir, path: &str) -> io::Result<Option<FileType>> {
    match root.symlink_metadata(path) {
        Ok(metadata) => Ok(Some(metadata.file_type())),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

fn entries(directory: &Dir) -> io::Result<Vec<(OsString, FileType)>> {
    let mut entries = Vec::new();
    for entry in directory.entries()? {
        let entry = entry?;
        entries.push((entry.file_name(), entry.file_type()?));
    }
    entries.sort_by(|(a, _), (b, _)| a.cmp(b));
    Ok(entries)
}

/// The path from the workspace of an entry of the UI test directory. A name on disk need not be text.
fn ui_path(name: &OsStr) -> Vec<u8> {
    [UI_TEST_DIRECTORY.as_bytes(), b"/", name.as_bytes()].concat()
}

/// Takes UI test files one after another within the evaluation's limits.
struct Reader<'a> {
    directory: Dir,
    scope: UiTestScope<'a>,
    probe_files: &'a [String],
    /// The files read so far.
    files: usize,
    bytes: usize,
}

impl Reader<'_> {
    fn take(&mut self, name: &OsStr, kind: FileType, taken: &[UiTest]) -> Result<UiTest, Refusal> {
        if owns_probe_file(&ui_path(name), self.probe_files) {
            return Err(Reason::ProbeFile.into());
        }
        if !kind.is_file() || !is_ui_test_name(name.as_bytes()) {
            return Err(Reason::UnsafePath.into());
        }
        if self.files == UI_TESTS_MAX {
            return Err(Reason::OverLimit.into());
        }
        self.files += 1;
        let raw = read_ui_test(&self.directory, name).map_err(|_| Reason::UnsafePath)?;
        if raw.len() > FILE_BYTES || self.bytes + raw.len() > TOTAL_BYTES {
            return Err(Reason::OverLimit.into());
        }
        self.bytes += raw.len();
        let test: UiTest = cruntime::decode(jsjson::decode_utf8(&raw).as_bytes()).map_err(|_| Reason::Malformed)?;
        match self.refusal_of(&test, taken) {
            None => Ok(test),
            Some(reason) => Err(Refusal { reason, scenario_id: Some(test.scenario_id) }),
        }
    }

    /// Why a contract UI test is refused, if it is.
    fn refusal_of(&self, test: &UiTest, taken: &[UiTest]) -> Option<Reason> {
        if !self.scope.scenarios.contains(&test.scenario_id) {
            return Some(Reason::UnknownScenario);
        }
        if taken.iter().any(|earlier| earlier.scenario_id == test.scenario_id) {
            return Some(Reason::Duplicate);
        }
        if !accounts_of(test).all(|account| self.scope.accounts.contains(account)) {
            return Some(Reason::UnknownAccount);
        }
        if test.account.is_some() && !self.scope.login {
            return Some(Reason::NoLogin);
        }
        let shots = test.steps.iter().filter(|step| step.action == Action::Screenshot).count();
        (shots > UI_TEST_SHOTS_MAX).then_some(Reason::TooManyScreenshots)
    }
}

/// The accounts a test names: the one it starts signed in as and those its fill values come from.
fn accounts_of(test: &UiTest) -> impl Iterator<Item = &String> {
    let values = test.steps.iter().filter_map(|step| step.value.as_ref());
    let filled =
        values.filter(|value| value.from == cruntime::From::Account).filter_map(|value| value.account.as_ref());
    test.account.iter().chain(filled)
}

/// Whether the name is one of a UI test file: up to 64 lowercase letters, digits, `.`, `_` and `-`, the first a letter
/// or digit, then `.json`.
fn is_ui_test_name(name: &[u8]) -> bool {
    let Some(stem @ [first, ..]) = name.strip_suffix(b".json") else { return false };
    let plain = |byte: &u8| byte.is_ascii_lowercase() || byte.is_ascii_digit();
    stem.len() <= 64 && plain(first) && stem.iter().all(|byte| plain(byte) || b"._-".contains(byte))
}

/// Whether the file is one of the probe files, or a directory that holds one.
fn owns_probe_file(file: &[u8], probe_files: &[String]) -> bool {
    probe_files.iter().any(|probe| {
        let rest = probe.as_bytes().strip_prefix(file);
        rest.is_some_and(|rest| rest.is_empty() || rest.starts_with(b"/"))
    })
}

/// Reads a regular file of the directory, at most one byte past its size limit; a file that is no longer the regular
/// file the directory listed is an error.
fn read_ui_test(directory: &Dir, name: &OsStr) -> io::Result<Vec<u8>> {
    let listed = directory.symlink_metadata(name)?;
    if !listed.is_file() {
        return Err(ErrorKind::InvalidInput.into());
    }
    let file = directory.open(name)?;
    let opened = file.metadata()?;
    if (listed.dev(), listed.ino()) != (opened.dev(), opened.ino()) {
        return Err(ErrorKind::InvalidInput.into());
    }
    let mut raw = Vec::new();
    file.take(FILE_BYTES as u64 + 1).read_to_end(&mut raw)?;
    Ok(raw)
}

/// A refused file's path as a report carries it, since its name is the writer's own text: with each control character
/// replaced and cut to the contract's length.
fn refused_file(path: &[u8]) -> String {
    let mut shown = String::new();
    let mut units = 0;
    for character in js::valid_utf8(path).chars() {
        let character = if character.is_ascii_control() { char::REPLACEMENT_CHARACTER } else { character };
        units += character.len_utf16();
        if units > REFUSED_FILE_MAX {
            break;
        }
        shown.push(character);
    }
    shown
}

/// Removes the UI test files from the workspace before the judge sees it: every file or symbolic link directly in
/// [`UI_TEST_DIRECTORY`] that `keep` does not name, and the directory itself once it is empty. A symbolic link that
/// stands for the directory is removed itself, never what it names, unless it holds a kept file. Subdirectories, the
/// probe files in `keep`, and everything outside the directory stay; nothing outside the workspace is reached. A
/// workspace without the directory has nothing to remove.
pub fn remove_ui_tests(workspace: &Path, keep: &[String]) -> Result<()> {
    remove(workspace, keep).context("remove the UI test files")
}

fn remove(workspace: &Path, keep: &[String]) -> io::Result<()> {
    let root = Dir::open_ambient_dir(workspace, ambient_authority())?;
    // What a link or file stands in for is not the evaluation directory, so nothing in it is a UI test file.
    if !file_type(&root, evaluation_directory())?.is_some_and(|kind| kind.is_dir()) {
        return Ok(());
    }
    match file_type(&root, UI_TEST_DIRECTORY)? {
        Some(kind) if kind.is_dir() => {}
        Some(kind) if kind.is_symlink() && !owns_probe_file(UI_TEST_DIRECTORY.as_bytes(), keep) => {
            return root.remove_file(UI_TEST_DIRECTORY);
        }
        _ => return Ok(()),
    }
    let directory = root.open_dir(UI_TEST_DIRECTORY)?;
    let mut empty = true;
    for (name, kind) in entries(&directory)? {
        if kind.is_dir() || keep.iter().any(|path| path.as_bytes() == ui_path(&name)) {
            empty = false;
        } else {
            gone(directory.remove_file(&name))?;
        }
    }
    if empty { gone(root.remove_dir(UI_TEST_DIRECTORY)) } else { Ok(()) }
}

/// A removal that found nothing is one.
fn gone(removed: io::Result<()>) -> io::Result<()> {
    match removed {
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(()),
        other => other,
    }
}
