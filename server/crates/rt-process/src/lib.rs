//! Processes of the runtime: started, watched and ended with everything they started.
//!
//! [`start`] and [`run`] run a native child process under the runtime's ownership, deadline, output and termination
//! rules. Each process leads its own session and process group, and a result settles only once the process and its
//! whole group are gone, or the termination window passed without proof. Native sandbox launchers also own a PID
//! namespace, so a generated `setsid` cannot outlive the namespace's end. On Linux a process also ends with the one that
//! started it, however that ended. Output is bounded and answered privately; callers never log it on an error path.
//!
//! [`run_executable`] runs the runtime's executables themselves, and [`spawn_apart`] the work in them that may hold its
//! thread.
//!
//! [`watch`] tells how long a model process has written nothing, and [`factory_verification`] why a factory
//! definition's check that did not pass is excluded.

mod descriptors;
mod executable;
mod failure;
mod group;
mod process;

pub mod factory_verification;
pub mod watch;

pub use descriptors::{inherited, own_session, pass};
pub use executable::{run_executable, spawn_apart};
pub use failure::RuntimeFailure;
pub use group::{Pid, group_exists, pause_tree, resume_tree, terminate_group};
pub use process::{
    DEFAULT_MAX_OUTPUT_BYTES, ExitResult, Handle, OnStdout, Options, TERMINATION_GRACE, command_environment, run,
    start,
};
