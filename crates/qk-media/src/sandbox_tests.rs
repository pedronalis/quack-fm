use super::*;
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};

const INSIDE: &str = "QUACK_SANDBOX_TEST";

/// Runs only as the child of the test below: confinement cannot be undone.
#[test]
fn inside() {
    let Some(dir) = std::env::var_os(INSIDE).map(PathBuf::from) else { return };
    let (given, secret, scratch) = (dir.join("given.txt"), dir.join("secret.txt"), dir.join("scratch"));
    confine(std::slice::from_ref(&given), Some(&scratch)).unwrap();

    fn refused<T>(what: &str, result: io::Result<T>) {
        let errno = result.err().and_then(|error| error.raw_os_error());
        // Landlock's word for a link or a move between folders is EXDEV.
        assert!(matches!(errno, Some(libc::EACCES | libc::EPERM | libc::EXDEV)), "{what}: {errno:?}");
    }
    let given_name = std::ffi::CString::new(given.as_os_str().as_encoded_bytes()).unwrap();
    let status = |code: libc::c_long| if code < 0 { Err(io::Error::last_os_error()) } else { Ok(()) };

    assert_eq!(std::fs::read(&given).unwrap(), b"given");
    refused("another file", std::fs::read(&secret));
    refused("its folder", std::fs::read_dir(&dir));
    refused("the home folder", std::fs::read_dir(std::env::var_os("HOME").unwrap()));
    refused("another process", std::fs::read(format!("/proc/{}/environ", std::os::unix::process::parent_id())));

    refused("writing the file", OpenOptions::new().append(true).open(&given));
    refused("emptying it", OpenOptions::new().read(true).custom_flags(libc::O_TRUNC).open(&given));
    // SAFETY: a valid path, alive for the call.
    refused("emptying it by name", status(unsafe { libc::truncate(given_name.as_ptr(), 0) }.into()));
    refused("removing it", std::fs::remove_file(&given));
    refused("its permissions", std::fs::set_permissions(&given, std::fs::Permissions::from_mode(0o777)));
    let opened = File::open(&given).unwrap();
    refused("its dates", opened.set_modified(std::time::SystemTime::UNIX_EPOCH));
    refused("a new file next to it", File::create(dir.join("new.txt")));
    refused("a link out of the scratch folder", std::fs::hard_link(&given, scratch.join("given.txt")));

    let port: u16 = std::env::var("QUACK_SANDBOX_PORT").unwrap().parse().unwrap();
    refused("the network", std::net::TcpStream::connect(("127.0.0.1", port)));
    refused("a socket", std::os::unix::net::UnixStream::connect(dir.join("socket")));
    let (mut pair, mut own) = ([0; 2], libc::rlimit { rlim_cur: 0, rlim_max: 0 });
    // SAFETY: plain calls; the only pointers are to the two locals above.
    unsafe {
        let app = libc::getppid();
        refused("a new user namespace", status(libc::unshare(libc::CLONE_NEWUSER).into()));
        refused("tracing", status(libc::ptrace(libc::PTRACE_TRACEME)));
        refused("a signal to the app", status(libc::kill(app, 0).into()));
        refused("a signal to its own group", status(libc::kill(0, 0).into()));
        refused("a group of its own", status(libc::setpgid(0, 0).into()));
        refused("a session of its own", status(libc::setsid().into()));
        refused("the app's priority", status(libc::setpriority(libc::PRIO_PROCESS, app as libc::id_t, 19).into()));
        refused("the app's limits", status(libc::prlimit(app, libc::RLIMIT_NOFILE, std::ptr::null(), &mut own).into()));
        status(libc::prlimit(0, libc::RLIMIT_NOFILE, std::ptr::null(), &mut own).into()).unwrap();
        refused("a socket that reaches any other", status(libc::socketpair(libc::AF_UNIX, libc::SOCK_DGRAM, 0, pair.as_mut_ptr()).into()));
        status(libc::socketpair(libc::AF_UNIX, libc::SOCK_STREAM | libc::SOCK_CLOEXEC, 0, pair.as_mut_ptr()).into()).unwrap();
        refused("a signal by way of a pipe", status(libc::fcntl(pair[0], libc::F_SETOWN, app).into()));
    }

    std::fs::write(scratch.join("page.png"), "ok").unwrap();
    std::fs::rename(scratch.join("page.png"), scratch.join("page-1.png")).unwrap();
    // What a program or a thread started from here can do is no more than this.
    let cat = |file: &Path| {
        let mut cat = Command::new("cat");
        cat.arg(file).stderr(Stdio::null());
        qk_core::procutil::die_with_parent(&mut cat);
        qk_core::procutil::own_group(&mut cat);
        cat.output().unwrap()
    };
    assert_eq!(cat(&given).stdout, b"given");
    assert!(cat(&secret).stdout.is_empty());
    std::thread::scope(|scope| {
        scope.spawn(|| refused("another file from a thread", std::fs::read(&secret)));
    });
}

#[test]
fn a_confined_process_reaches_its_file_and_nothing_else() {
    if landlock_version().is_err() {
        eprintln!("this kernel has no Landlock: test skipped");
        return;
    }
    let dir = ScratchDir::new("sandbox-test").unwrap();
    std::fs::write(dir.path().join("given.txt"), "given").unwrap();
    std::fs::write(dir.path().join("secret.txt"), "secret").unwrap();
    std::fs::create_dir(dir.path().join("scratch")).unwrap();
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let _socket = std::os::unix::net::UnixListener::bind(dir.path().join("socket")).unwrap();
    let child = Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "sandbox::tests::inside", "--nocapture"])
        .env(INSIDE, dir.path())
        .env("QUACK_SANDBOX_PORT", listener.local_addr().unwrap().port().to_string())
        .output()
        .unwrap();
    assert!(child.status.success(), "{}\n{}", String::from_utf8_lossy(&child.stdout), String::from_utf8_lossy(&child.stderr));
    assert!(String::from_utf8_lossy(&child.stdout).contains("1 passed"));
    assert_eq!(std::fs::read(dir.path().join("given.txt")).unwrap(), b"given");
    listener.set_nonblocking(true).unwrap();
    assert!(listener.accept().is_err(), "something knocked");
}

#[test]
fn an_answer_counts_only_when_whole_and_a_stuck_worker_is_left_behind() {
    let dir = ScratchDir::new("sandbox-run").unwrap();
    let exe = dir.path().join("worker");
    // Written by another process: ours never holds it open while a test next door forks.
    let script = r#"#!/bin/sh
case "$2" in
  whole) printf '\001\003\0\0\0\0\0\0\0abc'; sleep 30;;
  short) printf '\001\003\0\0\0\0\0\0\0ab';;
  crash) printf '\001'; kill -SEGV $$;;
  leaves) printf '\001'; sleep 30 > /dev/null & echo $! > "$0.pid"; kill -SEGV $$;;
  memory) printf '\001'; kill -KILL $$;;
  refused) exit 1;;
  early) kill -SEGV $$;;
  huge) printf '\001\377\377\377\377\0\0\0\0'; sleep 30;;
  stuck) sleep 30;;
  closed) printf '\001'; exec 1>&-; sleep 30;;
  context) printf '\001\001\0\0\0\0\0\0\0'; [ -z "$SECRET_TOKEN" ] && [ -z "$WAYLAND_DISPLAY" ] && [ "$3" = "--" ] && [ "$4" = "/a b" ] && [ "$PWD" = "/" ] && printf y;;
esac"#;
    let made = Command::new("sh")
        .args(["-c", r#"printf '%s' "$1" > "$2" && chmod 700 "$2""#, "sh", script])
        .arg(&exe)
        .status()
        .unwrap();
    assert!(made.success());
    let run = |job: &str, limit: u64, stop: Option<&AtomicBool>| {
        let started = Instant::now();
        let outcome = run_with(&exe, &[job.into()], &[Path::new("/a b")], Duration::from_millis(limit), 16, stop);
        assert!(started.elapsed() < Duration::from_secs(20), "{job} held us back");
        outcome
    };
    assert_eq!(run("whole", 10_000, None), Outcome::Done(b"abc".to_vec()));
    let nothing = Vec::new;
    assert_eq!(run("short", 10_000, None), Outcome::Crashed(b"ab".to_vec()));
    assert_eq!(run("crash", 10_000, None), Outcome::Crashed(nothing()));
    for job in ["memory", "refused", "early", "huge", "closed"] {
        assert_eq!(run(job, 10_000, None), Outcome::Stopped(nothing()), "{job}");
    }
    assert_eq!(run("stuck", 300, None), Outcome::Stopped(nothing()));
    assert_eq!(run("stuck", 10_000, Some(&AtomicBool::new(true))), Outcome::Stopped(nothing()));
    assert_eq!(run("context", 10_000, None), Outcome::Done(b"y".to_vec()));

    // A program the worker had started goes with it.
    assert_eq!(run("leaves", 10_000, None), Outcome::Crashed(nothing()));
    let left: i32 = std::fs::read_to_string(dir.path().join("worker.pid")).unwrap().trim().parse().unwrap();
    let gone = || std::fs::read_to_string(format!("/proc/{left}/stat")).map_or(true, |stat| stat.contains(") Z "));
    let deadline = Instant::now() + Duration::from_secs(5);
    while !gone() {
        assert!(Instant::now() < deadline, "a program outlived its worker");
        std::thread::sleep(Duration::from_millis(20));
    }
}

#[test]
fn a_worker_keeps_no_token_and_no_desktop_socket() {
    for kept in ["PATH", "HOME", "LANG", "LC_ALL", "XDG_DATA_DIRS", "GST_REGISTRY"] {
        assert!(passes(OsStr::new(kept)), "{kept}");
    }
    for left in ["GITHUB_TOKEN", "WAYLAND_DISPLAY", "DISPLAY", "DBUS_SESSION_BUS_ADDRESS", "SSH_AUTH_SOCK", "XDG_RUNTIME_DIR", "LD_PRELOAD"] {
        assert!(!passes(OsStr::new(left)), "{left}");
    }
}

#[test]
fn what_a_killed_app_left_is_cleared() {
    let (old, new) = (ScratchDir::new("preview").unwrap(), ScratchDir::new("preview").unwrap());
    let hours_ago = std::time::SystemTime::now() - Duration::from_secs(2 * 60 * 60);
    std::fs::File::open(old.path()).unwrap().set_modified(hours_ago).unwrap();
    clear_leftovers();
    assert!(!old.path().exists() && new.path().exists());
}
