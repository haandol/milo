//! A stand-in for the launchers of the isolation, `unshare` and `bwrap`, that answers as the command it was asked to run
//! would, instead of entering namespaces. A readiness probe passes on it.

use std::os::unix::fs::symlink;
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::codex_app_server;

/// The file the stand-in appends the arguments of each launch to, beside the link it was started by.
pub const LAUNCHES: &str = "launches.jsonl";

/// The file that states the [`Answers`], beside the link the stand-in was started by.
pub const ANSWERS: &str = "answers.json";

/// The plan of the app-server the stand-in becomes for a launch of one, beside the link it was started by.
pub const APP_SERVER: &str = "app-server.json";

/// An argument of a launch that writes its process's number to the file [`HELD`], beside the link it was started by, and
/// then runs until it is ended.
pub const HOLD: &str = "milo-stand-in-hold";

/// See [`HOLD`].
pub const HELD: &str = "held";

/// What the stand-in prints.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Answers {
    /// The answer to a launch with this argument, the first that applies.
    pub given: Vec<(String, String)>,
    /// The answer to every other launch.
    pub otherwise: String,
}

/// A stand-in in a directory of its own.
pub struct StandIn {
    directory: PathBuf,
}

impl StandIn {
    pub fn new(root: &Path, answers: &Answers) -> StandIn {
        let stand_in = StandIn { directory: root.join("launcher") };
        let directory = &stand_in.directory;
        std::fs::create_dir(directory).expect("the launcher's directory is new");
        symlink(crate::program("isolation-stand-in"), stand_in.launcher()).expect("the launcher is linked");
        let answers = jsjson::encode(answers).expect("answers are written as JSON");
        std::fs::write(directory.join(ANSWERS), answers).expect("the answers are written");
        let plan = codex_app_server::Plan { log: directory.join("app-server.jsonl"), ..Default::default() };
        let plan = jsjson::encode(&plan).expect("a plan is written as JSON");
        std::fs::write(directory.join(APP_SERVER), plan).expect("the plan is written");
        stand_in
    }

    /// The path the stand-in is started by.
    pub fn launcher(&self) -> String {
        self.directory.join("launch").to_str().expect("a test's path is text").to_owned()
    }

    /// The arguments of the launches so far, in order.
    pub fn launches(&self) -> Vec<Vec<String>> {
        let launches = std::fs::read(self.directory.join(LAUNCHES)).unwrap_or_default();
        let lines = launches.split(|byte| *byte == b'\n').filter(|line| !line.is_empty());
        lines.map(|line| jsjson::decode(line).expect("a launch is a list of arguments")).collect()
    }

    /// Whether a launch had this argument.
    pub fn launched_with(&self, argument: &str) -> bool {
        self.launches().iter().flatten().any(|given| given == argument)
    }

    /// Waits until a launch that holds runs and answers its process's number.
    pub async fn held(&self) -> i32 {
        for _ in 0..3_000 {
            let number = std::fs::read_to_string(self.directory.join(HELD)).unwrap_or_default();
            if let Ok(number) = number.parse() {
                return number;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        panic!("no launch holds");
    }
}
