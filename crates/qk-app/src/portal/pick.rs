//! Child lifetime and JSON transport. Runs only on a request worker.

use std::io::{self, Read, Write};
use std::os::{fd::AsRawFd, unix::process::CommandExt};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use qk_core::picker::{PickRequest, PickResult};

const MAX_JSON: u64 = 8 * 1024 * 1024;

pub fn result(response: u32) -> PickResult {
    PickResult { response, paths: vec![], choices: vec![], filter: None }
}

struct OwnedChild {
    child: Child,
    reaped: bool,
}

impl Drop for OwnedChild {
    fn drop(&mut self) {
        if !self.reaped {
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
    }
}

fn nonblocking(fd: &impl AsRawFd) -> io::Result<()> {
    // SAFETY: fcntl touches only the live, owned pipe descriptor.
    unsafe {
        let flags = libc::fcntl(fd.as_raw_fd(), libc::F_GETFL);
        if flags == -1 || libc::fcntl(fd.as_raw_fd(), libc::F_SETFL, flags | libc::O_NONBLOCK) == -1 {
            return Err(io::Error::last_os_error());
        }
    }
    Ok(())
}

/// This program's file. A reinstall replaces it while the portal keeps
/// running, and Linux then names the old one "… (deleted)": the picker starts
/// from the new file at the same path.
fn installed_exe() -> io::Result<std::path::PathBuf> {
    let exe = std::env::current_exe()?;
    if exe.exists() {
        return Ok(exe);
    }
    let name = exe.as_os_str().as_encoded_bytes();
    match name.strip_suffix(b" (deleted)") {
        Some(path) => {
            use std::os::unix::ffi::OsStrExt;
            Ok(std::ffi::OsStr::from_bytes(path).into())
        }
        None => Ok(exe),
    }
}

pub fn run(request: &PickRequest, cancel: &AtomicBool, stop: &AtomicBool) -> io::Result<PickResult> {
    let input = serde_json::to_vec(request)?;
    if input.len() as u64 > MAX_JSON { return Err(io::Error::other("Picker request too large")); }
    let mut command = Command::new(installed_exe()?);
    command.arg("--pick").stdin(Stdio::piped()).stdout(Stdio::piped());
    let parent = std::process::id() as libc::pid_t;
    // SAFETY: the fork hook calls only async-signal-safe Linux syscalls. A portal
    // terminated externally cannot leave an orphaned picker on the desktop.
    unsafe {
        command.pre_exec(move || {
            if libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL) == -1 {
                return Err(io::Error::last_os_error());
            }
            if libc::getppid() != parent { return Err(io::Error::from_raw_os_error(libc::ECANCELED)); }
            Ok(())
        });
    }
    let mut owned = OwnedChild { child: command.spawn()?, reaped: false };
    let mut stdin = owned.child.stdin.take();
    let mut stdout = owned.child.stdout.take().expect("piped stdout");
    nonblocking(stdin.as_ref().expect("piped stdin"))?;
    nonblocking(&stdout)?;
    let mut written = 0;
    let mut output = Vec::new();
    loop {
        if cancel.load(Ordering::Relaxed) || stop.load(Ordering::Relaxed) { return Ok(result(1)); }
        if let Some(pipe) = &mut stdin {
            match pipe.write(&input[written..]) {
                Ok(n) => written += n,
                Err(e) if e.kind() == io::ErrorKind::WouldBlock || e.kind() == io::ErrorKind::Interrupted => {},
                Err(e) => return Err(e),
            }
            if written == input.len() { stdin.take(); }
        }
        // Limit each drain so a noisy child cannot starve cancellation.
        for _ in 0..16 {
            let mut buffer = [0; 4096];
            match stdout.read(&mut buffer) {
                Ok(0) => break,
                Ok(n) => output.extend_from_slice(&buffer[..n]),
                Err(e) if e.kind() == io::ErrorKind::WouldBlock || e.kind() == io::ErrorKind::Interrupted => break,
                Err(e) => return Err(e),
            }
            if output.len() as u64 > MAX_JSON { return Err(io::Error::other("Picker reply too large")); }
        }
        if let Some(status) = owned.child.try_wait()? {
            owned.reaped = true;
            if !status.success() { return Err(io::Error::other("Picker exited unsuccessfully")); }
            stdout.take(MAX_JSON + 1 - output.len() as u64).read_to_end(&mut output)?;
            if output.len() as u64 > MAX_JSON { return Err(io::Error::other("Picker reply too large")); }
            return Ok(serde_json::from_slice(&output)?);
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}
