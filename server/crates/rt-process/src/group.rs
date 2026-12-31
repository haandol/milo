//! Process groups and trees: ended for certain, and stopped while trusted checks run.

use std::collections::{HashMap, HashSet};
use std::time::Duration;

use rustix::io::Errno;
use rustix::process::{Signal, kill_process, kill_process_group, test_kill_process_group};
use tokio::time::{Instant, sleep};

pub use rustix::process::Pid;

use crate::TERMINATION_GRACE;

/// Whether any process of the group led by `leader` remains; a group it may not signal still exists.
pub fn group_exists(leader: Pid) -> bool {
    test_kill_process_group(leader) != Err(Errno::SRCH)
}

/// Kills the group led by `leader` and waits, at most `timeout` and never past [`TERMINATION_GRACE`], until none of
/// its processes remains. A missing leader alone is no proof that its descendants stopped. Answers whether the group
/// is confirmed gone. The leader is gone only once whoever started it waited for it.
pub async fn terminate_group(leader: Pid, timeout: Duration) -> bool {
    let deadline = Instant::now() + timeout.min(TERMINATION_GRACE);
    // A refusal decides nothing: macOS refuses to signal a group of which only exited processes are left, which are gone
    // a moment later. Only a group that no longer exists is.
    let _ = kill_process_group(leader, Signal::KILL);
    while group_exists(leader) {
        if Instant::now() >= deadline {
            return false;
        }
        sleep(Duration::from_millis(20)).await;
    }
    true
}

/// A process as `/proc/<pid>/stat` states it.
struct Entry {
    parent: i32,
    state: u8,
}

impl Entry {
    /// Reads the text of a process's `stat` file.
    fn read(stat: &[u8]) -> Option<Entry> {
        // The command name is parenthesized and may itself contain spaces or parentheses.
        let end = stat.iter().rposition(|byte| *byte == b')')?;
        let mut fields = std::str::from_utf8(stat.get(end + 2..)?).ok()?.split(' ');
        let state = *fields.next()?.as_bytes().first()?;
        Some(Entry { parent: fields.next()?.parse().ok()?, state })
    }

    /// Whether the process neither runs nor can run before it is continued: it is stopped, traced or dead.
    fn halted(&self) -> bool {
        matches!(self.state, b'T' | b't' | b'Z' | b'X')
    }
}

/// Every visible process by its number; one that ends meanwhile is left out. Empty on a system without `/proc`.
fn processes() -> HashMap<i32, Entry> {
    let Ok(directory) = std::fs::read_dir("/proc") else { return HashMap::new() };
    directory
        .flatten()
        .filter_map(|entry| {
            let pid = entry.file_name().to_str()?.parse().ok()?;
            let stat = std::fs::read(entry.path().join("stat")).ok()?;
            Some((pid, Entry::read(&stat)?))
        })
        .collect()
}

/// `root` and every descendant of it in the table.
fn tree(table: &HashMap<i32, Entry>, root: Pid) -> Vec<Pid> {
    let mut children: HashMap<i32, Vec<i32>> = HashMap::new();
    for (pid, entry) in table {
        children.entry(entry.parent).or_default().push(*pid);
    }
    let mut found = HashSet::new();
    let mut pending = vec![root.as_raw_pid()];
    while let Some(pid) = pending.pop() {
        if table.contains_key(&pid) && found.insert(pid) {
            pending.extend(children.remove(&pid).unwrap_or_default());
        }
    }
    found.into_iter().filter_map(Pid::from_raw).collect()
}

/// How many passes [`pause_tree`] makes before it gives up on a tree that keeps running.
const PASSES: usize = 200;

/// Stops every process of the tree rooted at `root`, so nothing it started can touch the workspace while trusted
/// checks run. A sandbox launcher owns its whole PID namespace through that tree, and orphans are reparented to the
/// namespace's own init inside it. Stopped processes cannot fork, so repeated passes converge. Answers false when the
/// tree did not settle or the root is gone, and always on a system without `/proc`. No cancellation ends it: a tree
/// half stopped is not left behind.
pub async fn pause_tree(root: Pid) -> bool {
    for pass in 0..PASSES {
        if pass > 0 {
            sleep(Duration::from_millis(10)).await;
        }
        let table = processes();
        let tree = tree(&table, root);
        if tree.is_empty() {
            return false;
        }
        let running: Vec<Pid> = tree.into_iter().filter(|pid| !table[&pid.as_raw_pid()].halted()).collect();
        if running.is_empty() {
            return true;
        }
        for pid in running {
            // A process that ended meanwhile needs no stop.
            let _ = kill_process(pid, Signal::STOP);
        }
    }
    false
}

/// Continues every process of the tree that [`pause_tree`] stopped.
pub fn resume_tree(root: Pid) {
    for pid in tree(&processes(), root) {
        // A process that ended meanwhile needs no continuing.
        let _ = kill_process(pid, Signal::CONT);
    }
}
