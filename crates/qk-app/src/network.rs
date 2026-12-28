//! One network worker owns GVfs snapshots and every GIO child, including shutdown.
use crate::service::ServiceEvent;
use qk_core::network::{self, NetPlace};
use std::collections::VecDeque;
use std::io::{Read, Write};
use std::os::fd::AsRawFd;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender};
use std::time::{Duration, Instant};

pub enum Request {
    Connect {
        id: u64,
        uri: String,
    },
    Disconnect {
        id: u64,
        uri: String,
    },
    Answer {
        id: u64,
        prompt: u64,
        value: Option<String>,
    },
    Cancel(u64),
    Stop,
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Credential {
    User,
    Domain,
    Password,
    HostKey { host: String, fingerprint: String, accept_token: String, mismatch: bool },
}
impl Credential {
    pub fn label(&self) -> &'static str {
        match self {
            Self::User => tr!("User", "Usuário"),
            Self::Domain => tr!("Domain", "Domínio"),
            Self::Password => tr!("Password", "Senha"),
            Self::HostKey { .. } => tr!("Confirm SSH key", "Confirmar chave SSH"),
        }
    }
    pub fn is_password(&self) -> bool {
        matches!(self, Self::Password)
    }
}

/// Optional keyring lookup via `secret-tool` (off UI thread).
pub fn secret_tool_lookup(uri: &str) -> Option<String> {
    let out = Command::new("secret-tool")
        .args(["lookup", "quack-network-uri", uri])
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let text = String::from_utf8(out.stdout).ok()?;
    let trimmed = text.trim_end_matches(&['\r', '\n'][..]).to_string();
    (!trimmed.is_empty()).then_some(trimmed)
}

/// Optional keyring store via `secret-tool`; secret travels ONLY on stdin.
pub fn secret_tool_store(uri: &str, label: &str, secret: &str) -> bool {
    let Ok(mut child) = Command::new("secret-tool")
        .args(["store", "--label", label, "quack-network-uri", uri])
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
    else {
        return false;
    };
    let wrote = if let Some(mut stdin) = child.stdin.take() {
        stdin.write_all(secret.as_bytes()).is_ok()
    } else {
        false
    };
    wrote && child.wait().is_ok_and(|s| s.success())
}
struct Job {
    id: u64,
    uri: String,
    unmount: bool,
    child: Child,
    buffer: Vec<u8>,
    prompt: u64,
    waiting: bool,
    tried_keyring: bool,
    deadline: Instant,
}
impl Drop for Job {
    fn drop(&mut self) {
        // Only the child we spawned; never a desktop GVfs daemon or another Quack.
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}
fn nonblocking(fd: i32) -> std::io::Result<()> {
    qk_core::procutil::set_nonblocking(fd)
}
fn spawn(program: &Path, id: u64, uri: String, unmount: bool) -> Result<Job, String> {
    let mut command = Command::new(program);
    command.arg("mount");
    if unmount {
        command.arg("-u");
    }
    command
        .arg("--")
        .arg(&uri)
        .env("LC_ALL", "C")
        .env("LANGUAGE", "C");
    let child = command
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|_| tr!("Could not start gio", "Não foi possível iniciar o gio").to_string())?;
    let job = Job {
        id,
        uri,
        unmount,
        child,
        buffer: Vec::new(),
        prompt: 0,
        waiting: false,
        tried_keyring: false,
        deadline: Instant::now() + Duration::from_secs(180),
    };
    for fd in [
        job.child.stdout.as_ref().ok_or(tr!("Could not read from gio", "Não foi possível ler o gio"))?.as_raw_fd(),
        job.child.stderr.as_ref().ok_or(tr!("Could not read from gio", "Não foi possível ler o gio"))?.as_raw_fd(),
        job.child.stdin.as_ref().ok_or(tr!("Could not read from gio", "Não foi possível ler o gio"))?.as_raw_fd(),
    ] {
        nonblocking(fd).map_err(|_| tr!("Could not read from gio", "Não foi possível ler o gio").to_string())?;
    }
    Ok(job)
}
fn snapshot(root: &Path) -> Vec<NetPlace> {
    let mut names: Vec<_> = std::fs::read_dir(root)
        .into_iter()
        .flatten()
        .filter_map(Result::ok)
        .filter(|e| e.file_type().is_ok_and(|t| t.is_dir()))
        .map(|e| e.file_name())
        .collect();
    names.sort();
    let mut places = network::parse_gvfs(&names);
    // Explicit root also makes the process tests independent of global env.
    for place in &mut places {
        if let Some(name) = place.path.file_name().map(std::ffi::OsStr::to_os_string) {
            place.path = root.join(name);
        }
    }
    places
}
fn read_pipe(pipe: &mut impl Read, buffer: &mut Vec<u8>) -> Result<(), String> {
    let mut bytes = [0; 1024];
    // Bounded work per tick even for a flooding or broken child.
    for _ in 0..16 {
        match pipe.read(&mut bytes) {
            Ok(0) => break,
            Ok(n) => {
                if buffer.len() + n > 8192 {
                    return Err(tr!("The answer from gio is too long", "Resposta do gio muito longa").into());
                }
                buffer.extend_from_slice(&bytes[..n]);
            }
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => break,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(_) => return Err(tr!("Could not read from gio", "Não foi possível ler o gio").into()),
        }
    }
    Ok(())
}
fn question(buffer: &[u8]) -> Result<Option<(Credential, String)>, String> {
    let text = String::from_utf8_lossy(buffer);
    let lower = text.to_ascii_lowercase();
    let trimmed_end = lower.trim_end();
    let is_ssh_host_key = lower.contains("fingerprint")
        || lower.contains("authenticity of host")
        || lower.contains("identity of the remote")
        || lower.contains("identity sent by the remote computer")
        || lower.contains("verify the identity of")
        || lower.contains("identity verification failed");
    let has_choice_prompt = lower.contains("choice [")
        || lower.contains("(yes/no")
        || trimmed_end.ends_with("?:")
        || (is_ssh_host_key && trimmed_end.ends_with(':'));
    if is_ssh_host_key && has_choice_prompt {
        let mismatch = lower.contains("identity verification failed")
            || lower.contains("changed")
            || lower.contains("different");
        let accept_token = if lower.contains("choice [") {
            // gvfsd-sftp lists "[1] Log In Anyway" / "[1] Yes" before Cancel.
            text.lines()
                .find_map(|l| {
                    let s = l.trim();
                    let sl = s.to_ascii_lowercase();
                    if sl.contains("yes") || sl.contains("log in anyway") || sl.contains("continue") || sl.contains("trust") {
                        s.strip_prefix('[')
                            .and_then(|r| r.split(']').next())
                            .map(str::trim)
                            .filter(|tok| !tok.is_empty() && tok.chars().all(|c| c.is_ascii_alphanumeric()))
                            .map(ToOwned::to_owned)
                    } else {
                        None
                    }
                })
                .unwrap_or_else(|| "1".to_string())
        } else {
            "yes".to_string()
        };
        let host = text
            .lines()
            .find_map(|l| {
                let s = l.trim();
                s.strip_prefix("The authenticity of host '")
                    .and_then(|r| r.split('\'').next())
                    .or_else(|| s.strip_prefix("The identity of the remote computer (").and_then(|r| r.split(')').next()))
                    .or_else(|| {
                        let marker = "remote computer (";
                        let pos = s.find(marker)?;
                        s[pos + marker.len()..].split(')').next()
                    })
                    .or_else(|| {
                        let marker = "identity of ";
                        let pos = s.to_ascii_lowercase().find(marker)?;
                        let rest = &s[pos + marker.len()..];
                        rest.split([' ', '\'', '"', ',', '?']).next().filter(|h| !h.is_empty())
                    })
            })
            .unwrap_or(tr!("remote server", "servidor remoto"))
            .to_string();
        let fingerprint = text
            .lines()
            .find(|l| {
                let ll = l.to_ascii_lowercase();
                ll.contains("fingerprint") || l.contains("SHA256:") || l.contains("MD5:")
            })
            .map(str::trim)
            .unwrap_or(tr!("Unknown fingerprint", "Impressão digital desconhecida"))
            .to_string();
        return Ok(Some((
            Credential::HostKey { host, fingerprint, accept_token, mismatch },
            String::new(),
        )));
    }
    let line = text.rsplit('\n').next().unwrap_or("").trim_end();
    if !line.ends_with(':') {
        return Ok(None);
    }
    for (name, kind) in [
        ("User", Credential::User),
        ("Domain", Credential::Domain),
        ("Password", Credential::Password),
    ] {
        if line == format!("{name}:") {
            return Ok(Some((kind, String::new())));
        }
        if let Some(default) = line
            .strip_prefix(&format!("{name} ["))
            .and_then(|s| s.strip_suffix("]:"))
        {
            return Ok(Some((kind, default.to_string())));
        }
    }
    Err(tr!("gio asked something Quack does not know; connect with your system's network app", "O gio fez uma pergunta não reconhecida; conecte pelo aplicativo de rede do sistema").into())
}
fn send(events: &Sender<ServiceEvent>, ctx: &egui::Context, event: ServiceEvent) -> bool {
    let ok = events.send(event).is_ok();
    ctx.request_repaint();
    ok
}
fn finished(
    events: &Sender<ServiceEvent>,
    ctx: &egui::Context,
    job: &Job,
    result: Result<Option<PathBuf>, String>,
) {
    send(
        events,
        ctx,
        ServiceEvent::NetworkDone {
            id: job.id,
            uri: job.uri.clone(),
            unmount: job.unmount,
            result,
        },
    );
}
pub fn run(requests: Receiver<Request>, events: Sender<ServiceEvent>, ctx: egui::Context) {
    run_with(
        requests,
        events,
        ctx,
        Path::new("gio"),
        &network::gvfs_dir(),
    );
}
fn wipe_secret_string(s: &mut String) {
    // SAFETY: writing ASCII NUL keeps the UTF-8 buffer valid before clear().
    unsafe {
        for byte in s.as_bytes_mut() {
            std::ptr::write_volatile(byte, 0);
        }
    }
    std::sync::atomic::compiler_fence(std::sync::atomic::Ordering::SeqCst);
    s.clear();
}

fn run_with(
    requests: Receiver<Request>,
    events: Sender<ServiceEvent>,
    ctx: egui::Context,
    program: &Path,
    root: &Path,
) {
    let mut active: Option<Job> = None;
    let mut queue = VecDeque::new();
    let mut places = snapshot(root);
    if !send(&events, &ctx, ServiceEvent::NetworkPlaces(places.clone())) {
        return;
    }
    let mut next_scan = Instant::now() + Duration::from_secs(1);
    loop {
        let wait = if active.is_some() {
            Duration::from_millis(25)
        } else {
            next_scan.saturating_duration_since(Instant::now()).min(Duration::from_secs(5))
        };
        match requests.recv_timeout(wait) {
            Ok(Request::Stop) | Err(RecvTimeoutError::Disconnected) => break,
            Ok(Request::Cancel(id)) => {
                queue.retain(|(pending, _, _)| *pending != id);
                if active.as_ref().is_some_and(|j| j.id == id) {
                    if let Some(job) = active.take() {
                        finished(&events, &ctx, &job, Err(tr!("Connection canceled", "Conexão cancelada").into()));
                    }
                }
            }
            Ok(Request::Answer { id, prompt, value }) => {
                if let Some(job) = active
                    .as_mut()
                    .filter(|j| j.id == id && j.prompt == prompt && j.waiting)
                {
                    let mut value = value;
                    if let Some(mut secret) =
                        value.take().filter(|s| s.len() <= 254 && !s.chars().any(char::is_control))
                    {
                        let mut buf = Vec::with_capacity(secret.len() + 1);
                        buf.extend_from_slice(secret.as_bytes());
                        buf.push(b'\n');
                        let result = match job.child.stdin.as_mut() {
                            Some(stdin) => stdin.write_all(&buf),
                            None => Err(std::io::Error::new(
                                std::io::ErrorKind::BrokenPipe,
                                "missing stdin",
                            )),
                        };
                        for byte in &mut buf {
                            // SAFETY: volatile zeroing prevents eliding secret erasure.
                            unsafe { std::ptr::write_volatile(byte, 0) };
                        }
                        std::sync::atomic::compiler_fence(std::sync::atomic::Ordering::SeqCst);
                        wipe_secret_string(&mut secret);
                        if result.is_ok() {
                            job.buffer.clear();
                            job.waiting = false;
                            job.deadline = Instant::now() + Duration::from_secs(180);
                        } else if let Some(job) = active.take() {
                            finished(
                                &events,
                                &ctx,
                                &job,
                                Err(tr!("Could not answer gio", "Não foi possível responder ao gio").into()),
                            );
                        }
                    } else {
                        if let Some(mut rejected) = value {
                            wipe_secret_string(&mut rejected);
                        }
                        if let Some(job) = active.take() {
                            finished(&events, &ctx, &job, Err(tr!("Connection canceled", "Conexão cancelada").into()));
                        }
                    }
                } else if let Some(mut stale) = value {
                    wipe_secret_string(&mut stale);
                }
            }
            Ok(Request::Connect { id, uri }) => queue.push_back((id, uri, false)),
            Ok(Request::Disconnect { id, uri }) => queue.push_back((id, uri, true)),
            Err(RecvTimeoutError::Timeout) => {}
        }
        if Instant::now() >= next_scan {
            let now = snapshot(root);
            if now != places {
                places = now;
                if !send(&events, &ctx, ServiceEvent::NetworkPlaces(places.clone())) {
                    break;
                }
            }
            next_scan = Instant::now() + Duration::from_secs(3);
        }
        if active.is_none() {
            if let Some((id, uri, unmount)) = queue.pop_front() {
                if !unmount {
                    if let Some(path) = network::mounted_path(&uri, &places).filter(|p| p.is_dir())
                    {
                        send(
                            &events,
                            &ctx,
                            ServiceEvent::NetworkDone {
                                id,
                                uri,
                                unmount,
                                result: Ok(Some(path)),
                            },
                        );
                        continue;
                    }
                }
                // MTP is listed automatically, but can still be disconnected.
                let valid = if unmount {
                    places.iter().any(|p| p.uri == uri)
                } else {
                    network::server_uri(&uri).is_ok()
                };
                if !valid {
                    send(
                        &events,
                        &ctx,
                        ServiceEvent::NetworkDone {
                            id,
                            uri,
                            unmount,
                            result: Err(tr!("Invalid network address", "Endereço de rede inválido").into()),
                        },
                    );
                    continue;
                }
                match spawn(program, id, uri.clone(), unmount) {
                    Ok(job) => {
                        send(&events, &ctx, ServiceEvent::NetworkStarted(id));
                        active = Some(job);
                    }
                    Err(error) => {
                        send(
                            &events,
                            &ctx,
                            ServiceEvent::NetworkDone {
                                id,
                                uri,
                                unmount,
                                result: Err(error),
                            },
                        );
                    }
                }
            }
        }
        if let Some(job) = active.as_mut() {
            let outcome = (|| -> Result<Option<Option<PathBuf>>, String> {
                if Instant::now() >= job.deadline {
                    return Err(tr!("The connection timed out", "Tempo de conexão esgotado").into());
                }
                let stdout = job.child.stdout.as_mut().ok_or(tr!("Could not read from gio", "Não foi possível ler o gio"))?;
                read_pipe(stdout, &mut job.buffer)?;
                // Never forward raw stderr: an error can repeat credentials.
                let mut errors = Vec::new();
                let stderr = job.child.stderr.as_mut().ok_or(tr!("Could not read from gio", "Não foi possível ler o gio"))?;
                read_pipe(stderr, &mut errors)?;
                if let Some(status) = job
                    .child
                    .try_wait()
                    .map_err(|_| tr!("Could not follow gio", "Não foi possível acompanhar o gio"))?
                {
                    if job.unmount {
                        return if status.success() {
                            Ok(Some(None))
                        } else {
                            Err(tr!("Could not disconnect from the server", "Não foi possível desconectar o servidor").into())
                        };
                    }
                    let current = snapshot(root);
                    if let Some(path) =
                        network::mounted_path(&job.uri, &current).filter(|p| p.is_dir())
                    {
                        return Ok(Some(Some(path)));
                    }
                    return Err(if status.success() {
                        tr!("Server mounted, but its GVfs folder did not appear", "Servidor montado, mas a pasta GVfs não apareceu")
                    } else {
                        tr!("Could not connect; check the address and the credentials", "Não foi possível conectar; confira o endereço e as credenciais")
                    }
                    .into());
                }
                if !job.waiting {
                    if let Some((kind, default)) = question(&job.buffer)? {
                        if matches!(kind, Credential::Password) && !job.tried_keyring {
                            job.tried_keyring = true;
                            if let Some(mut saved) = secret_tool_lookup(&job.uri)
                                .filter(|s| s.len() <= 254 && !s.chars().any(char::is_control))
                            {
                                let mut buf = Vec::with_capacity(saved.len() + 1);
                                buf.extend_from_slice(saved.as_bytes());
                                buf.push(b'\n');
                                let wrote = job
                                    .child
                                    .stdin
                                    .as_mut()
                                    .is_some_and(|stdin| stdin.write_all(&buf).is_ok());
                                for byte in &mut buf {
                                    // SAFETY: volatile zeroing prevents eliding secret erasure.
                                    unsafe { std::ptr::write_volatile(byte, 0) };
                                }
                                std::sync::atomic::compiler_fence(std::sync::atomic::Ordering::SeqCst);
                                wipe_secret_string(&mut saved);
                                if wrote {
                                    job.buffer.clear();
                                    job.deadline = Instant::now() + Duration::from_secs(180);
                                    return Ok(None);
                                }
                            }
                        }
                        job.prompt += 1;
                        job.waiting = true;
                        send(
                            &events,
                            &ctx,
                            ServiceEvent::NetworkAuth {
                                id: job.id,
                                prompt: job.prompt,
                                kind,
                                default,
                            },
                        );
                    }
                }
                Ok(None)
            })();
            match outcome {
                Ok(Some(path)) => {
                    if let Some(job) = active.take() {
                        places = snapshot(root);
                        send(&events, &ctx, ServiceEvent::NetworkPlaces(places.clone()));
                        finished(&events, &ctx, &job, Ok(path));
                        next_scan = Instant::now() + Duration::from_secs(1);
                    }
                }
                Err(error) => {
                    if let Some(job) = active.take() {
                        finished(&events, &ctx, &job, Err(error));
                    }
                }
                Ok(None) => {}
            }
        }
    }
    // Dropping the active job terminates and reaps it, without UI-thread IO.
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;
    use std::sync::mpsc;
    struct Fixture {
        _dir: tempfile::TempDir,
        requests: Sender<Request>,
        events: Receiver<ServiceEvent>,
        worker: Option<std::thread::JoinHandle<()>>,
        root: PathBuf,
    }
    impl Fixture {
        fn new(body: &str) -> Self {
            let dir = tempfile::tempdir().unwrap();
            let root = dir.path().join("gvfs");
            std::fs::create_dir(&root).unwrap();
            let program = dir.path().join("gio");
            let source = format!("#!/usr/bin/python3\nimport os, sys, pathlib, time\nroot = pathlib.Path({})\nassert sys.argv[1] == 'mount'\nassert os.environ['LC_ALL'] == 'C'\n{}\n", serde_json::to_string(&root).unwrap(), body);
            std::fs::write(&program, source).unwrap();
            std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o700)).unwrap();
            let (requests, rx) = mpsc::channel();
            let (tx, events) = mpsc::channel();
            let work_root = root.clone();
            let worker = std::thread::spawn(move || {
                run_with(rx, tx, egui::Context::default(), &program, &work_root)
            });
            Self {
                _dir: dir,
                requests,
                events,
                worker: Some(worker),
                root,
            }
        }
        fn until(&self, predicate: impl Fn(&ServiceEvent) -> bool) -> ServiceEvent {
            let end = Instant::now() + Duration::from_secs(15);
            loop {
                let event = self
                    .events
                    .recv_timeout(end.saturating_duration_since(Instant::now()))
                    .expect("worker event before deadline");
                if predicate(&event) {
                    return event;
                }
            }
        }
        fn connect(&self) {
            self.requests
                .send(Request::Connect {
                    id: 1,
                    uri: "smb://nas/fotos".into(),
                })
                .unwrap();
        }
    }
    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = self.requests.send(Request::Stop);
            if let Some(w) = self.worker.take() {
                w.join().unwrap();
            }
        }
    }
    #[test]
    fn credentials_without_newlines_mount_then_unmount_with_exact_arguments() {
        let f = Fixture::new(
            r#"
mount = root / 'smb-share:server=nas,share=fotos'
if '-u' in sys.argv:
    assert sys.argv[1:] == ['mount', '-u', '--', 'smb://nas/fotos']
    mount.rmdir()
else:
    assert sys.argv[1:] == ['mount', '--', 'smb://nas/fotos']
    for question, answer in [('User [guest]: ', 'u'), ('Domain: ', 'WORK'), ('Password: ', 'private-test-password')]:
        sys.stdout.write(question); sys.stdout.flush()
        assert sys.stdin.readline().strip() == answer
    mount.mkdir()
"#,
        );
        f.connect();
        for (n, expected, answer) in [
            (1, Credential::User, "u"),
            (2, Credential::Domain, "WORK"),
            (3, Credential::Password, "private-test-password"),
        ] {
            let event = f.until(|e| matches!(e, ServiceEvent::NetworkAuth { .. }));
            let ServiceEvent::NetworkAuth {
                id, prompt, kind, ..
            } = event
            else {
                unreachable!()
            };
            assert_eq!((id, prompt, kind), (1, n, expected));
            // A late answer to an older question must not write into this prompt.
            f.requests
                .send(Request::Answer {
                    id: 1,
                    prompt: n - 1,
                    value: Some("wrong".into()),
                })
                .unwrap();
            f.requests
                .send(Request::Answer {
                    id: 1,
                    prompt: n,
                    value: Some(answer.into()),
                })
                .unwrap();
        }
        let event = f.until(|e| matches!(e, ServiceEvent::NetworkDone { .. }));
        assert!(
            matches!(event, ServiceEvent::NetworkDone { result: Ok(Some(path)), .. } if path == f.root.join("smb-share:server=nas,share=fotos"))
        );
        assert!(f.root.join("smb-share:server=nas,share=fotos").is_dir());
        f.requests
            .send(Request::Disconnect {
                id: 2,
                uri: "smb://nas/fotos".into(),
            })
            .unwrap();
        assert!(matches!(
            f.until(|e| matches!(e, ServiceEvent::NetworkDone { id: 2, .. })),
            ServiceEvent::NetworkDone {
                result: Ok(None),
                unmount: true,
                ..
            }
        ));
        assert!(!f.root.join("smb-share:server=nas,share=fotos").exists());
    }
    #[test]
    fn cancel_and_shutdown_reap_the_owned_child() {
        for stop in [false, true] {
            let mut f = Fixture::new("(root / 'pid').write_text(str(os.getpid()))\nsys.stdout.write('Password: '); sys.stdout.flush()\nwhile True: time.sleep(.02)");
            f.connect();
            f.until(|e| matches!(e, ServiceEvent::NetworkAuth { .. }));
            let pid: i32 = std::fs::read_to_string(f.root.join("pid"))
                .unwrap()
                .parse()
                .unwrap();
            if stop {
                f.requests.send(Request::Stop).unwrap();
                f.worker.take().unwrap().join().unwrap();
            } else {
                f.requests.send(Request::Cancel(1)).unwrap();
                assert!(matches!(
                    f.until(|e| matches!(e, ServiceEvent::NetworkDone { .. })),
                    ServiceEvent::NetworkDone { result: Err(_), .. }
                ));
                // Joining the worker also proves its preceding Job drop finished.
                f.requests.send(Request::Stop).unwrap();
                f.worker.take().unwrap().join().unwrap();
            }
            let deadline = Instant::now() + Duration::from_millis(250);
            // SAFETY: signal 0 only probes whether the child PID still exists.
            while unsafe { libc::kill(pid, 0) } != -1 && Instant::now() < deadline {
                std::thread::sleep(Duration::from_millis(10));
            }
            assert_eq!(
                // SAFETY: signal 0 only probes whether the child PID still exists.
                unsafe { libc::kill(pid, 0) },
                -1,
                "owned child must be reaped"
            );
        }
    }
    #[test]
    fn unknown_questions_floods_and_process_errors_fail_without_echoing_output() {
        for body in [
            "print('Choice: ', end='', flush=True)\nsys.stdin.readline()",
            "print('secret-token' * 2000, flush=True)\nsys.stdin.readline()",
            "print('secret-token', file=sys.stderr)\nsys.exit(1)",
        ] {
            let f = Fixture::new(body);
            f.connect();
            let ServiceEvent::NetworkDone { result, .. } =
                f.until(|e| matches!(e, ServiceEvent::NetworkDone { .. }))
            else {
                unreachable!()
            };
            let error = result.unwrap_err();
            assert!(!error.contains("secret-token"));
        }
    }
    #[test]
    fn failed_unmount_is_not_reported_as_a_successful_existing_mount() {
        let f = Fixture::new("sys.exit(1)");
        std::fs::create_dir(f.root.join("smb-share:server=nas,share=fotos")).unwrap();
        f.until(|e| matches!(e, ServiceEvent::NetworkPlaces(p) if p.len() == 1));
        f.requests
            .send(Request::Disconnect {
                id: 2,
                uri: "smb://nas/fotos".into(),
            })
            .unwrap();
        assert!(matches!(
            f.until(|e| matches!(e, ServiceEvent::NetworkDone { id: 2, .. })),
            ServiceEvent::NetworkDone { result: Err(_), .. }
        ));
    }
    #[test]
    fn existing_mount_skips_gio_and_resolves_subdirectories() {
        let f = Fixture::new("raise AssertionError('gio must not run for an existing mount')");
        let folder = f.root.join("smb-share:server=nas,share=fotos/Olá");
        std::fs::create_dir_all(&folder).unwrap();
        f.until(|e| matches!(e, ServiceEvent::NetworkPlaces(p) if p.len() == 1));
        f.requests
            .send(Request::Connect {
                id: 1,
                uri: "smb://nas/fotos/Ol%C3%A1".into(),
            })
            .unwrap();
        assert!(
            matches!(f.until(|e| matches!(e, ServiceEvent::NetworkDone { .. })), ServiceEvent::NetworkDone { result: Ok(Some(path)), .. } if path == folder)
        );
    }
    #[test]
    fn ssh_host_key_prompt_is_parsed_without_breaking_unknown_choice() {
        let prompt = b"The authenticity of host 'nas.local (10.0.0.5)' can't be established.\nED25519 key fingerprint is SHA256:abc123.\nAre you sure you want to continue connecting (yes/no/[fingerprint])? ";
        let parsed = question(prompt).unwrap();
        assert!(matches!(
            parsed,
            Some((Credential::HostKey { host, fingerprint, accept_token, mismatch }, _))
                if host.contains("nas.local") && fingerprint.contains("SHA256:abc123") && accept_token == "yes" && !mismatch
        ));
        let gvfs = b"The identity sent by the remote computer (nas.local) is unknown.\nFingerprint: SHA256:xyz789\n[1] Log In Anyway\n[2] Cancel\nChoice [1-2]: ";
        let parsed = question(gvfs).unwrap();
        assert!(matches!(
            parsed,
            Some((Credential::HostKey { host, fingerprint, accept_token, mismatch }, _))
                if host == "nas.local" && fingerprint.contains("SHA256:xyz789") && accept_token == "1" && !mismatch
        ));
        let mismatch_prompt = b"Identity Verification Failed\nThe identity of the remote computer (nas.local) has changed!\nFingerprint: SHA256:bad\n[1] Yes\n[2] No\nChoice [1-2]: ";
        let parsed = question(mismatch_prompt).unwrap();
        assert!(matches!(
            parsed,
            Some((Credential::HostKey { host, accept_token, mismatch, .. }, _))
                if host == "nas.local" && accept_token == "1" && mismatch
        ));
        assert!(question(b"Choice:").is_err());
    }
}
