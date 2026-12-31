//! A repository for tests, served by git on loopback.

use std::net::{TcpListener, TcpStream};
use std::os::fd::OwnedFd;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;

use tempfile::TempDir;

/// Runs git in `dir` and answers its trimmed output.
#[track_caller]
pub fn git(dir: &Path, args: &[&str]) -> String {
    try_git(dir, args).unwrap_or_else(|| panic!("git {args:?} failed"))
}

/// Runs git in `dir` and answers its trimmed output; None when it fails.
pub fn try_git(dir: &Path, args: &[&str]) -> Option<String> {
    let output = Command::new("git").args(args).current_dir(dir).output().expect("git starts");
    output.status.success().then(|| String::from_utf8_lossy(&output.stdout).trim().to_owned())
}

/// A loopback port nothing listens on, for a remote that cannot be reached.
pub fn closed_port() -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").expect("a loopback port");
    listener.local_addr().expect("the port that was bound").port()
}

/// A bare repository seeded with files on `main`. It is served until it is dropped.
pub struct Remote {
    _daemon: Daemon,
    root: TempDir,
    /// The repository the seed was committed in.
    pub seed: PathBuf,
    /// The bare repository that is served.
    pub path: PathBuf,
    /// The seed commit on `main`.
    pub base: String,
    /// The `git://` address it is served at.
    pub url: String,
}

impl Remote {
    pub fn new(files: &[(&str, &str)]) -> Remote {
        Remote::prepared(files, |_| {})
    }

    /// `prepare` may add more to what is committed, in the seed's repository.
    pub fn prepared(files: &[(&str, &str)], prepare: impl FnOnce(&Path)) -> Remote {
        let root = tempfile::tempdir().expect("a directory");
        let (seed, path) = (root.path().join("seed"), root.path().join("remote.git"));
        std::fs::create_dir(&seed).expect("the seed's directory");
        git(&seed, &["init", "-b", "main"]);
        git(&seed, &["config", "user.name", "Local fixture"]);
        git(&seed, &["config", "user.email", "fixture@localhost"]);
        for (path, content) in files {
            write(&seed, path, content.as_bytes());
        }
        git(&seed, &["add", "--all"]);
        prepare(&seed);
        git(&seed, &["commit", "-m", "Local test fixture"]);
        let base = git(&seed, &["rev-parse", "HEAD"]);
        git(root.path(), &["clone", "--bare", "seed", "remote.git"]);
        let daemon = Daemon::start(root.path());
        let url = format!("git://127.0.0.1:{}/remote.git", daemon.port);
        Remote { _daemon: daemon, root, seed, path, base, url }
    }

    /// The directory above the bare repository, which a server of repositories is given.
    pub fn root(&self) -> &Path {
        self.root.path()
    }

    /// Commits another change to the remote's `main`, as one merged elsewhere, and answers the new base commit.
    pub fn land(&self, path: &str, content: &str) -> String {
        write(&self.seed, path, content.as_bytes());
        git(&self.seed, &["add", "--all"]);
        git(&self.seed, &["commit", "-m", &format!("Change merged elsewhere: {path}")]);
        git(&self.seed, &["push", "../remote.git", "HEAD:main"]);
        git(&self.seed, &["rev-parse", "HEAD"])
    }

    /// Makes a commit of the same tree on top of `parent`, as a person adds one, and answers it. No branch points to it yet.
    pub fn human_commit(&self, parent: &str, message: &str) -> String {
        let tree = format!("{parent}^{{tree}}");
        let human = ["-c", "user.name=Human fixture", "-c", "user.email=human@localhost"];
        git(&self.path, &[&human[..], &["commit-tree", &tree, "-p", parent, "-m", message]].concat())
    }

    /// The commit the remote's branch points to; None when it has none.
    pub fn head(&self, branch: &str) -> Option<String> {
        try_git(&self.path, &["rev-parse", "--verify", &format!("refs/heads/{branch}")])
    }
}

/// Writes a file of the repository in `dir`, with the directories it is in.
pub fn write(dir: &Path, path: &str, content: &[u8]) {
    let file = dir.join(path);
    std::fs::create_dir_all(file.parent().expect("a path in the directory")).expect("the file's directory");
    std::fs::write(file, content).expect("the file");
}

/// Serves the repositories of a directory: each connection to a port of its own gets a `git daemon`.
struct Daemon {
    port: u16,
    stopped: Arc<AtomicBool>,
}

impl Daemon {
    fn start(root: &Path) -> Daemon {
        let listener = TcpListener::bind("127.0.0.1:0").expect("a loopback port");
        let port = listener.local_addr().expect("the port that was bound").port();
        let stopped = Arc::new(AtomicBool::new(false));
        let (root, stop) = (root.to_owned(), stopped.clone());
        thread::spawn(move || {
            for connection in listener.incoming().map_while(Result::ok) {
                if stop.load(Ordering::Acquire) {
                    return;
                }
                let root = root.clone();
                thread::spawn(move || serve(&root, connection));
            }
        });
        Daemon { port, stopped }
    }
}

impl Drop for Daemon {
    fn drop(&mut self) {
        self.stopped.store(true, Ordering::Release);
        // The listener waits for a connection.
        let _ = TcpStream::connect(("127.0.0.1", self.port));
    }
}

fn serve(root: &Path, connection: TcpStream) {
    let output = OwnedFd::from(connection.try_clone().expect("a copy of the connection"));
    let base_path = format!("--base-path={}", root.display());
    let _ = Command::new("git")
        .args(["daemon", "--inetd", "--log-destination=none", "--export-all", "--enable=receive-pack"])
        .args([base_path.as_str(), root.to_str().expect("a directory whose name is text")])
        .stdin(OwnedFd::from(connection))
        .stdout(output)
        .stderr(Stdio::null())
        .status();
}
