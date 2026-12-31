//! What a child process has of its own: its session, the descriptors passed to it, and its end with its owner.
#![allow(unsafe_code)]

use std::io;
use std::os::fd::{BorrowedFd, FromRawFd, OwnedFd, RawFd};
use std::sync::{Mutex, PoisonError};

use command_fds::{CommandFdExt, FdMapping};
use rustix::io::{FdFlags, fcntl_getfd, fcntl_setfd};
use tokio::process::Command;

/// The first descriptor after the standard streams.
const FIRST: RawFd = 3;

/// Makes the child lead a session and a process group of its own, so a signal to its group reaches everything it
/// started and nothing else.
pub fn own_session(command: &mut Command) {
    let lead = || rustix::process::setsid().map(drop).map_err(io::Error::from);
    // SAFETY: the closure runs in the child between fork and exec, where only async-signal-safe calls are allowed.
    // setsid is one, and the closure neither allocates nor takes a lock.
    unsafe {
        command.pre_exec(lead);
    }
}

/// Has the kernel kill the child once the thread that starts it ended. So it never outlives this process, not even when
/// that is killed and can end nothing itself. A sandbox launcher does the same for what it starts. Only Linux knows such
/// a signal.
///
/// A thread of a Tokio runtime ends with the runtime, as long as nothing in it blocks in place, and the thread of work that
/// runs apart ends after that work (see [`spawn_apart`](crate::spawn_apart)), which settles what it started first.
pub(crate) fn end_with_owner(command: &mut Command) {
    #[cfg(target_os = "linux")]
    {
        let owner = rustix::process::getpid();
        let bind = move || {
            rustix::process::set_parent_process_death_signal(Some(rustix::process::Signal::KILL))?;
            // The owner may have ended before the child asked for the signal.
            let is_owned = rustix::process::getppid() == Some(owner);
            if is_owned { Ok(()) } else { Err(rustix::io::Errno::SRCH.into()) }
        };
        // SAFETY: the closure runs in the child between fork and exec, where only async-signal-safe calls are allowed.
        // prctl and getppid are plain system calls, and the closure neither allocates nor takes a lock.
        unsafe {
            command.pre_exec(bind);
        }
    }
    #[cfg(not(target_os = "linux"))]
    let _ = command;
}

/// Passes the files to the child as its descriptors 3, 4, … in order. The command owns this process's copies: they
/// are closed when it is dropped, started or not.
pub fn pass(command: &mut Command, files: Vec<OwnedFd>) {
    let mappings = (FIRST..).zip(files).map(|(child_fd, parent_fd)| FdMapping { parent_fd, child_fd }).collect();
    command.fd_mappings(mappings).expect("each file has a number of its own");
}

/// Takes over the descriptor that the program which started this one passed under this number. None when it passed
/// none, for a standard stream, and when it was taken already.
pub fn inherited(number: RawFd) -> Option<OwnedFd> {
    static TAKING: Mutex<()> = Mutex::new(());
    let _taking = TAKING.lock().unwrap_or_else(PoisonError::into_inner);
    if number < FIRST {
        return None;
    }
    // SAFETY: it is borrowed for the two calls below only, which refuse a number that is no open descriptor.
    let passed = unsafe { BorrowedFd::borrow_raw(number) };
    if fcntl_getfd(passed).ok()?.contains(FdFlags::CLOEXEC) {
        return None;
    }
    fcntl_setfd(passed, FdFlags::CLOEXEC).ok()?;
    // SAFETY: every descriptor this program opens is close-on-exec, so an open one that was not is inherited, and
    // nothing here owns it. It is close-on-exec from now on, so it is never taken twice.
    Some(unsafe { OwnedFd::from_raw_fd(number) })
}
