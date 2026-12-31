use std::fmt;
use std::io::{self, Read, Write};
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::time::Duration;

use base::{Result, ResultExt};
use cap_std::ambient_authority;
use cap_std::fs::{Dir, DirBuilder, DirBuilderExt, OpenOptions, OpenOptionsExt};
use cruntime::{EvaluationProbe, EvaluationProbeFile, EvaluationProbesOutputProbe};
use domain::EVALUATION_DIRECTORY;
use rt_workspace::{Tree, Workspace, unchanged_source};

use crate::invalid_input;

/// The longest a probe runs; a probe that runs longer proves nothing.
pub const PROBE_TIMEOUT: Duration = Duration::from_secs(120);

/// How much of the end of a probe's output its receipt keeps, in UTF-16 code units.
pub const PROBE_OUTPUT_CHARS: usize = 2_000;

/// The most UTF-8 bytes the probe files of one evaluation hold together.
pub const PROBE_BYTES: usize = 200_000;

/// A probe that does not have the contract's shape: a scenario identity, one to ten files under the evaluation directory
/// and a command of one to fifty arguments, each within its length limit. It never quotes the probe.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MalformedProbe;

impl fmt::Display for MalformedProbe {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("the probe does not match the contract")
    }
}

impl std::error::Error for MalformedProbe {}

/// Reads the declared probe files from the evaluator's workspace. A probe of a scenario outside `scenarios`, or of a
/// scenario that already has one, is skipped; a probe's repeated paths are read once. A file that does not resolve inside
/// the evaluation directory, or files over [`PROBE_BYTES`] together, are invalid input; a probe of another shape is a
/// [`MalformedProbe`].
pub fn read_probes(
    workspace: &Path,
    declared: &[EvaluationProbesOutputProbe],
    scenarios: &[String],
) -> Result<Vec<EvaluationProbe>> {
    let mut source = ProbeSource::open(workspace).context("resolve the evaluation workspace")?;
    let mut probes: Vec<EvaluationProbe> = Vec::new();
    for probe in declared {
        let taken = probes.iter().any(|taken| taken.scenario_id == probe.scenario_id);
        if taken || !scenarios.contains(&probe.scenario_id) {
            continue;
        }
        let mut files: Vec<EvaluationProbeFile> = Vec::new();
        for path in &probe.paths {
            if files.iter().all(|file| file.path != *path) {
                files.push(EvaluationProbeFile { path: path.clone(), content: source.read(path)? });
            }
        }
        let probe =
            EvaluationProbe { scenario_id: probe.scenario_id.clone(), files, command: probe.command.clone() };
        validate_probe(&probe)?;
        probes.push(probe);
    }
    Ok(probes)
}

/// The evaluator's workspace, with the bytes its probe files may still hold.
struct ProbeSource {
    base: PathBuf,
    root: Dir,
    room: usize,
}

impl ProbeSource {
    fn open(workspace: &Path) -> io::Result<ProbeSource> {
        let base = workspace.canonicalize()?;
        let root = Dir::open_ambient_dir(&base, ambient_authority())?;
        Ok(ProbeSource { base, root, room: PROBE_BYTES })
    }

    fn read(&mut self, path: &str) -> Result<String> {
        let resolved = self.resolve(path).ok_or_else(invalid_input)?;
        let file = self.root.open(resolved).context("read a probe file")?;
        // Decoding never makes the text shorter, so one byte past the room is enough to refuse it.
        let mut raw = Vec::new();
        file.take(self.room as u64 + 1).read_to_end(&mut raw).context("read a probe file")?;
        let content = jsjson::decode_utf8(&raw);
        self.room = self.room.checked_sub(content.len()).ok_or_else(invalid_input)?;
        Ok(content.into_owned())
    }

    /// The declared path without its links, relative to the workspace; None when it names no file there or one beside the
    /// evaluation directory.
    fn resolve(&self, path: &str) -> Option<PathBuf> {
        let target = self.base.join(inside(path)?).canonicalize().ok()?;
        let relative = target.strip_prefix(&self.base).ok()?;
        let directory = EVALUATION_DIRECTORY.trim_end_matches('/');
        relative.as_os_str().as_bytes().starts_with(directory.as_bytes()).then(|| relative.into())
    }
}

/// The path without empty, `.` and `..` segments; None when it leaves the directory it starts in.
fn inside(path: &str) -> Option<PathBuf> {
    let mut parts = Vec::new();
    for part in path.split('/') {
        match part {
            "" | "." => {}
            ".." => {
                parts.pop()?;
            }
            _ => parts.push(part),
        }
    }
    Some(parts.iter().collect())
}

/// Checks a probe against the contract, including the rules its schema states only in words: each file is a repository
/// path under the evaluation directory, and every length counts UTF-16 code units.
pub fn validate_probe(probe: &EvaluationProbe) -> Result<(), MalformedProbe> {
    let value = jsjson::to_value(probe).map_err(|_| MalformedProbe)?;
    let shaped = cruntime::check("evaluationProbe", &value).is_ok();
    let named = (1..=200).contains(&utf16_length(&probe.scenario_id));
    let mut files = probe.files.iter();
    let placed = files.all(|file| is_probe_path(&file.path) && utf16_length(&file.content) <= PROBE_BYTES);
    let runnable = probe.command.iter().all(|argument| (1..=1000).contains(&utf16_length(argument)));
    if shaped && named && placed && runnable { Ok(()) } else { Err(MalformedProbe) }
}

fn utf16_length(text: &str) -> usize {
    text.encode_utf16().count()
}

/// Whether the path is a relative repository path inside the evaluation directory: at most 2000 UTF-16 code units, not
/// absolute, without a backslash, an empty, `.` or `..` segment or a control character, and longer than the directory's
/// own name.
fn is_probe_path(path: &str) -> bool {
    let inside_directory = path.strip_prefix(EVALUATION_DIRECTORY).is_some_and(|rest| !rest.is_empty());
    inside_directory
        && utf16_length(path) <= 2000
        && !path.contains(|character: char| character == '\\' || character < ' ')
        && path.split('/').all(|part| !matches!(part, "" | "." | ".."))
}

/// Writes a probe's files into the workspace, creating their directories; a file whose path is not one of a probe, so
/// also one that leaves the workspace, is invalid input, and a symbolic link never leads out of the workspace.
/// Directories are created private to the runtime and new files readable only by it.
pub fn place_probe(workspace: &Path, probe: &EvaluationProbe) -> Result<()> {
    if !probe.files.iter().all(|file| is_probe_path(&file.path)) {
        return Err(invalid_input());
    }
    let root = Dir::open_ambient_dir(workspace, ambient_authority()).context("place a probe file")?;
    probe.files.iter().try_for_each(|file| write_private(&root, file)).context("place a probe file")
}

fn write_private(root: &Dir, file: &EvaluationProbeFile) -> io::Result<()> {
    if let Some(directory) = Path::new(&file.path).parent() {
        root.create_dir_with(directory, DirBuilder::new().recursive(true).mode(0o700))?;
    }
    let mut options = OpenOptions::new();
    options.write(true).create(true).truncate(true).mode(0o600);
    root.open_with(&file.path, &options)?.write_all(file.content.as_bytes())
}

/// Whether the probe writer changed nothing but its evaluation directory: every file it started with is as it was, and
/// every new file is under the directory. A tree that can no longer be read was not confined either.
pub fn confined(workspace: &Workspace, before: &Tree) -> bool {
    let Ok(after) = workspace.tree() else { return false };
    let own = |path: &String| before.contains_key(path) || path.starts_with(EVALUATION_DIRECTORY);
    unchanged_source(before, &after) && after.keys().all(own)
}
