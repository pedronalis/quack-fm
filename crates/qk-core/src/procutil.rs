//! Shared POSIX process helpers.

use std::io;
use std::os::unix::process::CommandExt;
use std::process::{Child, Command};
use std::sync::atomic::{AtomicBool, Ordering};

/// Set once in a confined process, which may neither start a group nor signal anyone.
static ONE_GROUP: AtomicBool = AtomicBool::new(false);

/// Sends `SIGKILL` to the child if its spawning parent exits, guarding the
/// `fork` -> `prctl` race by re-checking `getppid()` right after `prctl`.
pub fn die_with_parent(command: &mut Command) {
    // Capture our own PID (the child's parent after fork), not our parent's PID.
    // SAFETY: getpid is async-signal-safe and has no preconditions.
    let parent = unsafe { libc::getpid() };
    // SAFETY: prctl, getppid and _exit are all async-signal-safe.
    unsafe {
        command.pre_exec(move || {
            libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL);
            if libc::getppid() != parent {
                libc::_exit(1);
            }
            Ok(())
        });
    }
}

/// From here on every program stays in this process's group, which whoever
/// started it ends as a whole.
pub fn keep_one_group() {
    ONE_GROUP.store(true, Ordering::Relaxed);
}

/// Gives the program a process group of its own, to be ended with all it started.
pub fn own_group(command: &mut Command) {
    if !ONE_GROUP.load(Ordering::Relaxed) {
        command.process_group(0);
    }
}

/// Ends a program this process started and reaps it. A confined process may
/// not signal it: then it is left behind, and goes with the group or its parent.
pub fn end(child: &mut Child) {
    drop(child.stdout.take());
    if child.kill().is_ok() {
        let _ = child.wait();
    }
}

/// Hands the heap pages nothing uses back to the system. glibc keeps them for
/// the next allocation, and after a big folder that one may never come.
pub fn return_free_memory() {
    // SAFETY: malloc_trim(0) has no pointer preconditions and safely hints glibc to release free heap pages.
    #[cfg(all(target_os = "linux", target_env = "gnu"))]
    unsafe {
        libc::malloc_trim(0);
    }
}

/// Switches a file descriptor owned by this process to non-blocking mode.
pub fn set_nonblocking(fd: i32) -> io::Result<()> {
    // SAFETY: fcntl on an open descriptor owned by the caller.
    let flags = unsafe { libc::fcntl(fd, libc::F_GETFL) };
    // SAFETY: preserves existing flags and only adds O_NONBLOCK.
    if flags == -1 || unsafe { libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK) } == -1 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}
