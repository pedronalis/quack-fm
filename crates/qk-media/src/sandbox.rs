//! One confined process for each file a preview decodes.
//!
//! A decoder that a hostile file takes over should find nothing to steal and
//! nowhere to send it. The app starts itself again (`--preview-worker`) for
//! one file; that process gives up everything but that file before opening it
//! (Landlock for files, seccomp for the network and other processes), decodes,
//! and answers through its standard output. The app only ever sees sizes,
//! text and raw pixels of what it previews. Playing a video or a song in
//! Quick Look is another matter: that file is still opened by the app.
//!
//! Kernels without Landlock (older than 5.13) and other architectures keep
//! decoding inside the app. That is settled by [`available`], before any file
//! is involved: a worker that fails never sends its file back to the app.

use std::ffi::{OsStr, OsString};
use std::fs::{File, OpenOptions};
use std::io::{self, Read, Write};
use std::os::fd::{AsFd, AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::fs::OpenOptionsExt;
use std::os::unix::process::{CommandExt, ExitStatusExt};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use crate::thumb::ScratchDir;

/// First argument of a worker process; `main` hands it over before anything else.
pub const WORKER_ARG: &str = "--preview-worker";
/// The one job that opens no file, and so runs unconfined: see [`refresh_plugins`].
pub const PLUGINS_JOB: &str = "plugins";
/// What a worker says first, once confined. Without it, nothing was opened.
const CONFINED: u8 = 1;

static EXE: OnceLock<PathBuf> = OnceLock::new();

/// Names the program that answers [`WORKER_ARG`]. Unit tests never call this,
/// so everything there runs in the same process.
pub fn enable(exe: impl Into<PathBuf>) {
    let _ = EXE.set(exe.into());
}

/// Whether this kernel can confine a preview. Where it can, a worker that
/// fails for whatever reason means no preview, never a decoder in the app.
pub fn available() -> bool {
    static KERNEL: OnceLock<bool> = OnceLock::new();
    EXE.get().is_some()
        && *KERNEL.get_or_init(|| cfg!(any(target_arch = "x86_64", target_arch = "aarch64")) && landlock_version().is_ok())
}

/// Brings GStreamer's list of plugins on disk up to date. Workers read it but
/// cannot write it, and without it each one would look at every plugin. Done in
/// a process that ends, so the app only loads GStreamer when something plays.
pub fn refresh_plugins() {
    let Some(exe) = EXE.get() else { return };
    let quiet = Stdio::null;
    let _ = Command::new(exe).args([WORKER_ARG, PLUGINS_JOB]).stdin(quiet()).stdout(quiet()).stderr(quiet()).status();
}

/// Clears what was left by an app killed halfway. No worker lasts an hour.
pub fn clear_leftovers() {
    use std::os::unix::fs::MetadataExt;
    // SAFETY: geteuid has no preconditions.
    let me = unsafe { libc::geteuid() };
    for entry in ScratchDir::bases().iter().flat_map(std::fs::read_dir).flatten().flatten() {
        if !entry.file_name().as_encoded_bytes().starts_with(b"quack-preview-") {
            continue;
        }
        let Ok(meta) = entry.metadata() else { continue };
        let age = meta.modified().ok().and_then(|at| at.elapsed().ok()).unwrap_or_default();
        if meta.is_dir() && meta.uid() == me && age > Duration::from_secs(60 * 60) {
            crate::thumb::remove_scratch(&entry.path());
        }
    }
}

/// How a worker ended, and what it had answered by then.
#[derive(Debug, PartialEq)]
pub enum Outcome {
    Done(Vec<u8>),
    /// It died on the file: trying again would only repeat it.
    Crashed(Vec<u8>),
    /// Cancelled, out of time or memory, or never started.
    Stopped(Vec<u8>),
}

/// Runs `job` on `files` in a worker and waits for its answer, up to
/// `max_bytes` of it. `files` are the only ones it can read.
pub fn run(job: &[OsString], files: &[&Path], limit: Duration, max_bytes: usize, stop: Option<&AtomicBool>) -> Outcome {
    EXE.get().map_or(Outcome::Stopped(Vec::new()), |exe| run_with(exe, job, files, limit, max_bytes, stop))
}

fn run_with(
    exe: &Path,
    job: &[OsString],
    files: &[&Path],
    limit: Duration,
    max_bytes: usize,
    stop: Option<&AtomicBool>,
) -> Outcome {
    let Some(scratch) = ScratchDir::new("preview") else { return Outcome::Stopped(Vec::new()) };
    let mut command = Command::new(exe);
    command
        .arg(WORKER_ARG)
        .args(job)
        .arg("--")
        .args(files.iter().map(|file| std::path::absolute(file).unwrap_or_else(|_| file.to_path_buf())))
        .env_clear()
        .envs(std::env::vars_os().filter(|(name, _)| passes(name)))
        .env("TMPDIR", scratch.path())
        .env("XDG_RUNTIME_DIR", scratch.path())
        // `refresh_plugins` saw to the list; checking every plugin costs more than the job.
        .env("GST_REGISTRY_UPDATE", "no")
        .current_dir("/")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .process_group(0);
    let Ok(mut child) = command.spawn() else { return Outcome::Stopped(Vec::new()) };
    let Some(mut answer) = child.stdout.take() else { return Outcome::Stopped(Vec::new()) };
    // SAFETY: plain fcntl on a pipe we own; a refusal keeps the smaller buffer.
    unsafe { libc::fcntl(answer.as_raw_fd(), libc::F_SETPIPE_SZ, 1 << 20) };

    let deadline = Instant::now() + limit;
    let mut bytes = Vec::new();
    let mut chunk = vec![0u8; 256 * 1024];
    let mut confined = false;
    let mut expected = None;
    // `None`: we give up on it. `Some(false)`: it closed the pipe too early.
    let complete = loop {
        if stop.is_some_and(|stop| stop.load(Ordering::Relaxed)) {
            break None;
        }
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            break None;
        }
        let wait = if stop.is_some() { left.min(Duration::from_millis(50)) } else { left };
        let mut poll = libc::pollfd { fd: answer.as_raw_fd(), events: libc::POLLIN, revents: 0 };
        // SAFETY: poll points at one initialized descriptor for the whole call.
        if unsafe { libc::poll(&mut poll, 1, wait.as_millis().clamp(1, i32::MAX as u128) as i32) } <= 0 {
            continue;
        }
        match answer.read(&mut chunk) {
            Ok(0) => break Some(false),
            Ok(n) => bytes.extend_from_slice(&chunk[..n]),
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            Err(_) => break None,
        }
        if !confined && !bytes.is_empty() {
            if bytes.remove(0) != CONFINED {
                break None;
            }
            confined = true;
        }
        if expected.is_none() && bytes.len() >= 8 {
            let announced = u64::from_le_bytes(bytes[..8].try_into().unwrap_or_default());
            if announced > max_bytes as u64 {
                break None;
            }
            expected = Some(announced as usize);
            bytes.drain(..8);
            bytes.reserve_exact(announced as usize);
        }
        if let Some(expected) = expected.filter(|expected| bytes.len() >= *expected) {
            bytes.truncate(expected);
            break Some(true);
        }
    };
    if expected.is_none() {
        bytes.clear();
    }
    if complete == Some(false) {
        // It is on its way out; give it a moment to say how it died.
        return match crate::thumb::wait_group_with_timeout_cancel(&mut child, Duration::from_secs(1), stop) {
            // Out of memory, or out of processor time, says nothing about the file.
            Some(status) if confined && !matches!(status.signal(), Some(libc::SIGKILL | libc::SIGXCPU)) => Outcome::Crashed(bytes),
            _ => Outcome::Stopped(bytes),
        };
    }
    // SAFETY: the group belongs to our child, which nobody has waited for yet.
    unsafe { libc::kill(-(child.id() as libc::pid_t), libc::SIGKILL) };
    let _ = child.wait();
    if complete == Some(true) { Outcome::Done(bytes) } else { Outcome::Stopped(bytes) }
}

/// The variables a worker keeps. Tokens and the desktop's sockets stay behind.
fn passes(name: &OsStr) -> bool {
    let Some(name) = name.to_str() else { return false };
    matches!(name, "PATH" | "HOME" | "LANG" | "LANGUAGE" | "TZ" | "LD_LIBRARY_PATH")
        || ["LC_", "XDG_DATA_", "XDG_CONFIG_", "XDG_CACHE_", "GST_", "FONTCONFIG_", "MAGICK_", "NIX_"]
            .iter()
            .any(|prefix| name.starts_with(prefix))
}

/// Worker side: gives up everything but `files` and returns where the answer
/// goes. Exits when it cannot. Call it first thing in `main`: Landlock and
/// seccomp hold for the calling thread and the ones it starts later.
pub fn enter(files: &[PathBuf]) -> Answer {
    let Ok(answer) = confine_worker(files) else { std::process::exit(1) };
    let mut answer = Answer(answer);
    answer.push(&[CONFINED]);
    answer
}

/// The way back to the app; one per worker.
pub struct Answer(File);

impl Answer {
    /// Sends `parts` as one answer and ends the process.
    pub fn send(mut self, parts: &[&[u8]]) -> ! {
        self.announce(parts.iter().map(|part| part.len()).sum());
        for part in parts {
            self.push(part);
        }
        self.done()
    }

    /// How many bytes come next. They may be sent a few at a time: the app
    /// keeps what arrived when the process dies halfway.
    pub fn announce(&mut self, total: usize) {
        self.push(&(total as u64).to_le_bytes());
    }

    pub fn push(&mut self, bytes: &[u8]) {
        if self.0.write_all(bytes).is_err() {
            exit(1);
        }
    }

    pub fn done(self) -> ! {
        exit(0)
    }
}

/// Skips the destructors of whatever library is still running.
fn exit(code: i32) -> ! {
    // SAFETY: _exit has no preconditions.
    unsafe { libc::_exit(code) }
}

fn confine_worker(files: &[PathBuf]) -> io::Result<File> {
    // SAFETY: nothing in this process owns a descriptor past the standard three
    // yet; whatever is there leaked in from a library of the app.
    unsafe { libc::syscall(libc::SYS_close_range, 3, u32::MAX, 0) };
    // Memory runs out: this process goes first, not the session.
    let _ = std::fs::write("/proc/self/oom_score_adj", "1000");
    // SAFETY: plain prctl calls on this process, with constant arguments.
    unsafe {
        libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL);
        libc::prctl(libc::PR_SET_NAME, c"quack-preview".as_ptr());
        // A decoder that crashes is not news for the desktop's crash reporter.
        libc::prctl(libc::PR_SET_DUMPABLE, 0);
    }
    // Private memory, not address space: thread stacks and GStreamer reserve far more than they use.
    limit(libc::RLIMIT_DATA, 4 << 30);
    limit(libc::RLIMIT_FSIZE, 1 << 30);
    limit(libc::RLIMIT_CPU, 180);
    limit(libc::RLIMIT_CORE, 0);
    // The kernel counts every thread of the user, not only the ones started here.
    if let Some(running) = threads_running() {
        limit(libc::RLIMIT_NPROC, running + 1024);
    }

    // Only we hold the real output: a library that prints cannot garble the answer.
    let answer = File::from(io::stdout().as_fd().try_clone_to_owned()?);
    let null = OpenOptions::new().write(true).open("/dev/null")?;
    // SAFETY: both descriptors are open and owned by this process.
    if unsafe { libc::dup2(null.as_raw_fd(), libc::STDOUT_FILENO) } < 0 {
        return Err(io::Error::last_os_error());
    }
    confine(files, std::env::var_os("TMPDIR").map(PathBuf::from).as_deref())?;
    Ok(answer)
}

fn limit(resource: libc::__rlimit_resource_t, value: libc::rlim_t) {
    let limit = libc::rlimit { rlim_cur: value, rlim_max: value };
    // SAFETY: `limit` outlives the call. A refusal means it is already lower.
    unsafe { libc::setrlimit(resource, &limit) };
}

/// Every thread on the machine, from `/proc/loadavg`: "0.5 0.4 0.3 2/1810 9921".
fn threads_running() -> Option<u64> {
    std::fs::read_to_string("/proc/loadavg").ok()?.split([' ', '/']).nth(4)?.parse().ok()
}

/// Folders of programs, libraries and fonts.
const SYSTEM: [&str; 9] =
    ["/usr", "/bin", "/sbin", "/lib", "/lib64", "/opt", "/nix/store", "/gnu/store", "/home/linuxbrew/.linuxbrew"];
const SYSTEM_DATA: [&str; 3] = ["/etc", "/var/cache/fontconfig", "/sys/devices/system/cpu"];
/// What previews run, allowed one by one when it lives elsewhere (`~/.local/bin`).
const TOOLS: [&str; 10] =
    ["pdftoppm", "pdfinfo", "pdftotext", "magick", "convert", "unrar", "7z", "7za", "7zz", "fc-match"];

/// Leaves this thread, and everything it starts from here on, able to read
/// `files` and the system's programs and fonts, write in `scratch`, and
/// nothing else: no other file, no network, no other process.
pub fn confine(files: &[PathBuf], scratch: Option<&Path>) -> io::Result<()> {
    use access::*;
    let rules = Ruleset::new()?;
    for dir in SYSTEM {
        rules.try_allow(Path::new(dir), READ | EXECUTE);
    }
    for dir in SYSTEM_DATA {
        rules.try_allow(Path::new(dir), READ);
    }
    for dir in user_data() {
        rules.try_allow(&dir, READ);
    }
    rules.try_allow(Path::new("/dev/null"), READ_FILE | WRITE_FILE);
    for device in ["/dev/zero", "/dev/full", "/dev/random", "/dev/urandom"] {
        rules.try_allow(Path::new(device), READ_FILE);
    }
    if let Some(path) = std::env::var_os("PATH") {
        for tool in TOOLS {
            if let Some(found) = std::env::split_paths(&path).map(|dir| dir.join(tool)).find(|file| file.is_file()) {
                rules.try_allow(&found, READ_FILE | EXECUTE);
            }
        }
    }
    if let Some(scratch) = scratch {
        rules.allow(scratch, u64::MAX)?;
    }
    match files {
        [file] => rules.allow(file, READ_FILE)?,
        // One of many may be gone by now; the others still count.
        _ => files.iter().for_each(|file| rules.try_allow(file, READ_FILE)),
    }
    rules.enforce()?;
    block_system_calls()?;
    qk_core::procutil::keep_one_group();
    Ok(())
}

/// The user's fonts and GStreamer's plugin list, read by every decoder.
fn user_data() -> Vec<PathBuf> {
    let Some(home) = std::env::var_os("HOME").map(PathBuf::from) else { return Vec::new() };
    let base = |name: &str, fallback: &str| {
        std::env::var_os(name).map(PathBuf::from).filter(|dir| dir.is_absolute()).unwrap_or_else(|| home.join(fallback))
    };
    let (data, config, cache) =
        (base("XDG_DATA_HOME", ".local/share"), base("XDG_CONFIG_HOME", ".config"), base("XDG_CACHE_HOME", ".cache"));
    let mut dirs = vec![
        data.join("fonts"),
        home.join(".fonts"),
        config.join("fontconfig"),
        cache.join("fontconfig"),
        data.join("gstreamer-1.0"),
        cache.join("gstreamer-1.0"),
    ];
    dirs.extend(["GST_REGISTRY", "GST_REGISTRY_1_0"].iter().filter_map(std::env::var_os).map(PathBuf::from));
    for list in ["GST_PLUGIN_PATH", "GST_PLUGIN_PATH_1_0"].iter().filter_map(std::env::var_os) {
        dirs.extend(std::env::split_paths(&list));
    }
    dirs
}

/// Landlock's names for what can be done to a file (`linux/landlock.h`).
mod access {
    pub const EXECUTE: u64 = 1;
    pub const WRITE_FILE: u64 = 1 << 1;
    pub const READ_FILE: u64 = 1 << 2;
    pub const READ_DIR: u64 = 1 << 3;
    pub const TRUNCATE: u64 = 1 << 14;
    pub const IOCTL_DEV: u64 = 1 << 15;
    pub const READ: u64 = READ_FILE | READ_DIR;
    /// The ones that make sense for something that is not a folder.
    pub const FILE: u64 = EXECUTE | WRITE_FILE | READ_FILE | TRUNCATE | IOCTL_DEV;
}

/// `struct landlock_ruleset_attr`. Older kernels take a longer one as long as
/// the part they do not know is zero.
#[repr(C)]
struct RulesetAttr {
    fs: u64,
    net: u64,
    scoped: u64,
}

/// `struct landlock_path_beneath_attr`.
#[repr(C, packed)]
struct PathBeneath {
    allowed: u64,
    parent: i32,
}

struct Ruleset {
    fd: OwnedFd,
    abi: i64,
    handled: u64,
}

fn landlock_version() -> io::Result<i64> {
    // SAFETY: with a null attribute and size 0 the call only returns the version (flag 1).
    match unsafe { libc::syscall(libc::SYS_landlock_create_ruleset, std::ptr::null::<RulesetAttr>(), 0usize, 1u32) } {
        ..=0 => Err(io::Error::last_os_error()),
        version => Ok(version),
    }
}

impl Ruleset {
    /// Everything this kernel's Landlock can forbid is forbidden from the start.
    fn new() -> io::Result<Self> {
        let abi = landlock_version()?;
        let handled = match abi {
            1 => (1 << 13) - 1,
            2 => (1 << 14) - 1,
            3 | 4 => (1 << 15) - 1,
            _ => (1 << 16) - 1,
        };
        // TCP both ways, then abstract sockets and signals to other processes.
        let attr = RulesetAttr { fs: handled, net: if abi >= 4 { 3 } else { 0 }, scoped: if abi >= 6 { 3 } else { 0 } };
        // SAFETY: `attr` is a valid attribute of the size given, alive for the call.
        let fd = unsafe { libc::syscall(libc::SYS_landlock_create_ruleset, &attr, size_of::<RulesetAttr>(), 0u32) };
        if fd < 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: the call above returned a new descriptor nobody else owns.
        Ok(Self { fd: unsafe { OwnedFd::from_raw_fd(fd as i32) }, abi, handled })
    }

    fn allow(&self, path: &Path, access: u64) -> io::Result<()> {
        let place = OpenOptions::new().read(true).custom_flags(libc::O_PATH).open(path)?;
        let possible = if place.metadata()?.is_dir() { u64::MAX } else { access::FILE };
        let rule = PathBeneath { allowed: access & possible & self.handled, parent: place.as_raw_fd() };
        // SAFETY: `rule` is a valid path rule (type 1) and its descriptor is open.
        let done = unsafe { libc::syscall(libc::SYS_landlock_add_rule, self.fd.as_raw_fd(), 1u32, &rule, 0u32) };
        if done == 0 { Ok(()) } else { Err(io::Error::last_os_error()) }
    }

    /// For places that may not exist on this machine.
    fn try_allow(&self, path: &Path, access: u64) {
        let _ = self.allow(path, access);
    }

    fn enforce(self) -> io::Result<()> {
        // Since version 7 a refusal goes to the audit log, where nobody asked for it.
        let quiet = u32::from(self.abi >= 7);
        // SAFETY: plain prctl, then a call on the descriptor we own.
        let done = unsafe {
            libc::prctl(libc::PR_SET_NO_NEW_PRIVS, 1, 0, 0, 0) == 0
                && libc::syscall(libc::SYS_landlock_restrict_self, self.fd.as_raw_fd(), quiet) == 0
        };
        if done { Ok(()) } else { Err(io::Error::last_os_error()) }
    }
}

/// What Landlock does not cover: sockets, other processes, a file's
/// permissions, dates and attributes, and corners of the kernel no decoder uses.
#[cfg(any(target_arch = "x86_64", target_arch = "aarch64"))]
fn block_system_calls() -> io::Result<()> {
    /// `AUDIT_ARCH_*`: the numbers below mean nothing on another one.
    #[cfg(target_arch = "x86_64")]
    const ARCH: u32 = 0xC000_003E;
    #[cfg(target_arch = "aarch64")]
    const ARCH: u32 = 0xC000_00B7;
    /// Newer than the `libc` crate, and the same number everywhere.
    const SETXATTRAT: libc::c_long = 463;
    const REMOVEXATTRAT: libc::c_long = 466;
    const FILE_SETATTR: libc::c_long = 469;
    const REFUSED: [libc::c_long; 47] = [
        libc::SYS_socket,
        libc::SYS_kill,
        libc::SYS_tkill,
        libc::SYS_tgkill,
        libc::SYS_pidfd_send_signal,
        libc::SYS_rt_sigqueueinfo,
        libc::SYS_rt_tgsigqueueinfo,
        libc::SYS_setsid,
        libc::SYS_setpgid,
        libc::SYS_setpriority,
        libc::SYS_ioprio_set,
        libc::SYS_sched_setaffinity,
        libc::SYS_sched_setattr,
        libc::SYS_sched_setparam,
        libc::SYS_sched_setscheduler,
        libc::SYS_ptrace,
        libc::SYS_process_vm_readv,
        libc::SYS_process_vm_writev,
        libc::SYS_pidfd_getfd,
        libc::SYS_shmget,
        libc::SYS_shmat,
        libc::SYS_msgget,
        libc::SYS_semget,
        libc::SYS_mq_open,
        libc::SYS_bpf,
        libc::SYS_perf_event_open,
        libc::SYS_userfaultfd,
        libc::SYS_io_uring_setup,
        libc::SYS_keyctl,
        libc::SYS_add_key,
        libc::SYS_request_key,
        libc::SYS_unshare,
        libc::SYS_setns,
        libc::SYS_truncate,
        libc::SYS_fchmod,
        libc::SYS_fchmodat,
        libc::SYS_fchmodat2,
        libc::SYS_fchown,
        libc::SYS_fchownat,
        libc::SYS_utimensat,
        libc::SYS_setxattr,
        libc::SYS_lsetxattr,
        libc::SYS_fsetxattr,
        SETXATTRAT,
        libc::SYS_removexattr,
        REMOVEXATTRAT,
        FILE_SETATTR,
    ];
    #[cfg(target_arch = "x86_64")]
    const REFUSED_OLD: [libc::c_long; 8] = [
        libc::SYS_chmod,
        libc::SYS_chown,
        libc::SYS_lchown,
        libc::SYS_utime,
        libc::SYS_utimes,
        libc::SYS_futimesat,
        libc::SYS_lremovexattr,
        libc::SYS_fremovexattr,
    ];
    #[cfg(target_arch = "aarch64")]
    const REFUSED_OLD: [libc::c_long; 2] = [libc::SYS_lremovexattr, libc::SYS_fremovexattr];
    /// Their arguments cannot be inspected; callers fall back to the older call.
    const MISSING: [libc::c_long; 2] = [libc::SYS_clone3, libc::SYS_openat2];
    /// Namespaces, and a child that would belong to the app.
    const CLONES: libc::c_int = libc::CLONE_PARENT
        | libc::CLONE_NEWNS
        | libc::CLONE_NEWCGROUP
        | libc::CLONE_NEWUTS
        | libc::CLONE_NEWIPC
        | libc::CLONE_NEWUSER
        | libc::CLONE_NEWPID
        | libc::CLONE_NEWNET;
    /// Not in the `libc` crate (`linux/fcntl.h`).
    const F_SETSIG: u32 = 10;
    const F_SETOWN_EX: u32 = 15;
    /// Asking a pipe or a terminal about itself, and nothing about the file.
    const IOCTLS: [libc::c_ulong; 6] =
        [libc::FIONREAD, libc::FIONBIO, libc::FIOCLEX, libc::FIONCLEX, libc::TCGETS, libc::TIOCGWINSZ];

    const LOAD: u32 = libc::BPF_LD | libc::BPF_W | libc::BPF_ABS;
    const AND: u32 = libc::BPF_ALU | libc::BPF_AND | libc::BPF_K;
    const EQUAL: u32 = libc::BPF_JMP | libc::BPF_JEQ | libc::BPF_K;
    const ANY_BIT: u32 = libc::BPF_JMP | libc::BPF_JSET | libc::BPF_K;
    const RETURN: u32 = libc::BPF_RET | libc::BPF_K;
    // Offsets in `struct seccomp_data`; both architectures are little-endian.
    const NUMBER: u32 = 0;
    const ARCHITECTURE: u32 = 4;
    let argument = |n: u32| 16 + 8 * n;
    let refuse = |errno: i32| libc::SECCOMP_RET_ERRNO | errno as u32;

    let mut code: Vec<libc::sock_filter> = Vec::new();
    // `yes` and `no`: how many instructions to skip.
    let mut step = |op: u32, k: u32, yes: u8, no: u8| code.push(libc::sock_filter { code: op as u16, jt: yes, jf: no, k });
    step(LOAD, ARCHITECTURE, 0, 0);
    step(EQUAL, ARCH, 1, 0);
    step(RETURN, libc::SECCOMP_RET_KILL_PROCESS, 0, 0);
    step(LOAD, NUMBER, 0, 0);
    // x86_64's other set of numbers for the same calls (x32).
    #[cfg(target_arch = "x86_64")]
    {
        step(libc::BPF_JMP | libc::BPF_JGE | libc::BPF_K, 0x4000_0000, 0, 1);
        step(RETURN, refuse(libc::ENOSYS), 0, 0);
    }
    for (calls, errno) in [(&REFUSED[..], libc::EPERM), (&REFUSED_OLD[..], libc::EPERM), (&MISSING[..], libc::ENOSYS)] {
        for call in calls {
            step(EQUAL, *call as u32, 0, 1);
            step(RETURN, refuse(errno), 0, 0);
        }
    }
    step(EQUAL, libc::SYS_clone as u32, 0, 4);
    step(LOAD, argument(0), 0, 0);
    step(ANY_BIT, CLONES as u32, 0, 1);
    step(RETURN, refuse(libc::EPERM), 0, 0);
    step(RETURN, libc::SECCOMP_RET_ALLOW, 0, 0);
    // Limits of this process, not of another.
    step(EQUAL, libc::SYS_prlimit64 as u32, 0, 4);
    step(LOAD, argument(0), 0, 0);
    step(EQUAL, 0, 1, 0);
    step(RETURN, refuse(libc::EPERM), 0, 0);
    step(RETURN, libc::SECCOMP_RET_ALLOW, 0, 0);
    // A pipe can be told to signal any process when something arrives.
    step(EQUAL, libc::SYS_fcntl as u32, 0, 6);
    step(LOAD, argument(1), 0, 0);
    step(EQUAL, libc::F_SETOWN as u32, 3, 0);
    step(EQUAL, F_SETSIG, 2, 0);
    step(EQUAL, F_SETOWN_EX, 1, 0);
    step(RETURN, libc::SECCOMP_RET_ALLOW, 0, 0);
    step(RETURN, refuse(libc::EPERM), 0, 0);
    // Pairs that only talk to each other; the datagram kind writes to any socket by name.
    step(EQUAL, libc::SYS_socketpair as u32, 0, 6);
    step(LOAD, argument(1), 0, 0);
    step(AND, 0xF, 0, 0);
    step(EQUAL, libc::SOCK_STREAM as u32, 2, 0);
    step(EQUAL, libc::SOCK_SEQPACKET as u32, 1, 0);
    step(RETURN, refuse(libc::EPERM), 0, 0);
    step(RETURN, libc::SECCOMP_RET_ALLOW, 0, 0);
    // Emptying a file opened only for reading: Landlock's first two versions let it through.
    let opens = [
        #[cfg(target_arch = "x86_64")]
        (libc::SYS_open, 1),
        (libc::SYS_openat, 2),
    ];
    for (call, flags) in opens {
        step(EQUAL, call as u32, 0, 5);
        step(LOAD, argument(flags), 0, 0);
        step(AND, (libc::O_ACCMODE | libc::O_TRUNC) as u32, 0, 0);
        step(EQUAL, libc::O_TRUNC as u32, 0, 1);
        step(RETURN, refuse(libc::EPERM), 0, 0);
        step(RETURN, libc::SECCOMP_RET_ALLOW, 0, 0);
    }
    step(EQUAL, libc::SYS_ioctl as u32, 0, 2 + IOCTLS.len() as u8);
    step(LOAD, argument(1), 0, 0);
    for (n, request) in IOCTLS.iter().enumerate() {
        step(EQUAL, *request as u32, (IOCTLS.len() - n) as u8, 0);
    }
    step(RETURN, refuse(libc::ENOTTY), 0, 0);
    step(RETURN, libc::SECCOMP_RET_ALLOW, 0, 0);

    let program = libc::sock_fprog { len: code.len() as u16, filter: code.as_mut_ptr() };
    // SAFETY: `program` points at `code`, alive and unchanged for the call; the kernel copies it.
    let done = unsafe { libc::syscall(libc::SYS_seccomp, libc::SECCOMP_SET_MODE_FILTER, 0, &program) };
    if done == 0 { Ok(()) } else { Err(io::Error::last_os_error()) }
}

#[cfg(not(any(target_arch = "x86_64", target_arch = "aarch64")))]
fn block_system_calls() -> io::Result<()> {
    Err(io::ErrorKind::Unsupported.into())
}

#[cfg(test)]
#[path = "sandbox_tests.rs"]
mod tests;
