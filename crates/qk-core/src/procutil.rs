//! Shared POSIX process helpers.

use std::io;
use std::os::unix::process::CommandExt;
use std::process::Command;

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
