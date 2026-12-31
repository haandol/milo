//! A stand-in for the launchers of the isolation, `unshare` and `bwrap`, which records how it was started instead of
//! entering namespaces, and what such a record says.

use std::collections::BTreeMap;
use std::os::unix::fs::symlink;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

/// The file the stand-in appends its records to, beside the link it was started by.
pub const RECORDS: &str = "launches.jsonl";

/// The file whose content the stand-in prints, beside the link it was started by.
pub const ANSWER: &str = "answer";

/// A stand-in in a directory of its own.
pub struct Recorder {
    directory: PathBuf,
}

impl Recorder {
    pub fn new(root: &Path) -> Recorder {
        let recorder = Recorder { directory: root.join("launcher") };
        std::fs::create_dir(&recorder.directory).expect("the launcher's directory is new");
        symlink(crate::program("launch-recorder"), recorder.launcher()).expect("the launcher is linked");
        recorder
    }

    /// The path the stand-in is started by.
    pub fn launcher(&self) -> String {
        self.directory.join("launch").to_str().expect("a test's path is text").to_owned()
    }

    /// Makes each later launch print this.
    pub fn answer(&self, stdout: &str) {
        std::fs::write(self.directory.join(ANSWER), stdout).expect("the answer is written");
    }

    /// The launches so far, in order.
    pub fn launches(&self) -> Vec<Launch> {
        let records = std::fs::read(self.directory.join(RECORDS)).unwrap_or_default();
        let lines = records.split(|byte| *byte == b'\n').filter(|line| !line.is_empty());
        lines.map(|line| jsjson::decode(line).expect("a record is a launch")).collect()
    }
}

/// How the stand-in was started.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Launch {
    pub args: Vec<String>,
    pub env: BTreeMap<String, String>,
    /// What its open descriptors from 3 on referred to, by number; none where `/proc` does not tell it.
    pub descriptors: Vec<(i32, String)>,
}

impl Launch {
    /// Bubblewrap's arguments: what follows it when `unshare` starts it, or all of them.
    pub fn bubblewrap(&self) -> &[String] {
        match self.args.iter().position(|arg| arg == "--") {
            Some(end) if self.args[0] == "--user" => &self.args[end + 2..],
            _ => &self.args,
        }
    }

    /// Bubblewrap's own options and the command it runs.
    fn parts(&self) -> (&[String], &[String]) {
        let bubblewrap = self.bubblewrap();
        let end =
            bubblewrap.iter().position(|arg| arg == "--").expect("bubblewrap is told where its command starts");
        (&bubblewrap[..end], &bubblewrap[end + 1..])
    }

    /// The command that runs in the isolation.
    pub fn command(&self) -> &[String] {
        self.parts().1
    }

    /// How a target is mounted and from where.
    pub fn mount(&self, target: &str) -> Option<(&str, &str)> {
        let mut words = self.parts().0.windows(3);
        let mount = words.find(|words| words[0].ends_with("bind") && words[2] == target)?;
        Some((&mount[0], &mount[1]))
    }

    /// The environment bubblewrap sets for the command.
    pub fn environment(&self) -> BTreeMap<&str, &str> {
        let words = self.parts().0.windows(3).filter(|words| words[0] == "--setenv");
        words.map(|words| (&*words[1], &*words[2])).collect()
    }
}
