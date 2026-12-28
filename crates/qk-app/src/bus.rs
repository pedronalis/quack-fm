//! Single-instance IPC. Connection lifetime and filesystem work belong to qk-bus.

use std::sync::{
    atomic::{AtomicBool, Ordering},
    mpsc::{self, Receiver, Sender, SyncSender},
    Arc,
};
use std::thread;
use std::time::Duration;

use qk_core::launch::{Launch, Target};
use zbus::blocking::{connection::Builder, Connection, Proxy};
use zbus::fdo::{RequestNameFlags, RequestNameReply};

use crate::service::ServiceEvent;

const NAME: &str = "io.github.pedronalis.Quack";
const PATH: &str = "/io/github/pedronalis/Quack";
const INTERFACE: &str = "io.github.pedronalis.Quack1";
const FILE_MANAGER: &str = "org.freedesktop.FileManager1";
const FILE_MANAGER_PATH: &str = "/org/freedesktop/FileManager1";
const SERVICE_WAIT: Duration = Duration::from_secs(2);
const POLL: Duration = Duration::from_millis(50);

type Gui = (Sender<ServiceEvent>, egui::Context);

#[derive(Debug)]
pub struct ExternalRequest {
    pub targets: Vec<Target>,
    pub properties: bool,
    pub token: Option<String>,
}

#[derive(Clone, Copy)]
enum Method { Open, Folders, Items, Properties }

struct Open {
    method: Method,
    uris: Vec<String>,
    token: String,
}

enum BusMsg { Open(Open), Stop }

struct QuackInterface(SyncSender<BusMsg>);

#[zbus::interface(name = "io.github.pedronalis.Quack1")]
impl QuackInterface {
    fn open(&self, uris: Vec<String>, activation_token: String) -> zbus::fdo::Result<()> {
        enqueue(&self.0, Method::Open, uris, activation_token)
    }
}

struct FileManagerInterface(SyncSender<BusMsg>);

#[zbus::interface(name = "org.freedesktop.FileManager1")]
impl FileManagerInterface {
    fn show_folders(&self, uris: Vec<String>, startup_id: String) -> zbus::fdo::Result<()> {
        enqueue(&self.0, Method::Folders, uris, startup_id)
    }

    fn show_items(&self, uris: Vec<String>, startup_id: String) -> zbus::fdo::Result<()> {
        enqueue(&self.0, Method::Items, uris, startup_id)
    }

    fn show_item_properties(&self, uris: Vec<String>, startup_id: String) -> zbus::fdo::Result<()> {
        enqueue(&self.0, Method::Properties, uris, startup_id)
    }
}

fn enqueue(queue: &SyncSender<BusMsg>, method: Method, uris: Vec<String>, token: String) -> zbus::fdo::Result<()> {
    // A peer cannot inject CLI flags or relative paths.
    if uris.iter().any(|uri| !uri.contains(':')) {
        return Err(zbus::fdo::Error::InvalidArgs("Expected absolute URIs".into()));
    }
    queue.try_send(BusMsg::Open(Open { method, uris, token })).map_err(|err| match err {
        mpsc::TrySendError::Full(_) => zbus::fdo::Error::LimitsExceeded("Open queue is full".into()),
        mpsc::TrySendError::Disconnected(_) => zbus::fdo::Error::Failed("Quack is closing".into()),
    })
}

fn translate(request: Open) -> Option<ExternalRequest> {
    let had_uris = !request.uris.is_empty();
    if !had_uris && !matches!(request.method, Method::Open) { return None }
    // Filesystem validation stays on qk-bus, preserving percent-encoded raw bytes.
    let launch = qk_core::launch::parse_args(request.uris.into_iter().map(Into::into), std::path::Path::new("/"));
    if had_uris && launch.targets.is_empty() { return None }
    let targets = launch.targets.into_iter().map(|target| match (request.method, target) {
        (Method::Folders, Target::Folder(path) | Target::Reveal(path)) => Target::Folder(path),
        (Method::Items | Method::Properties, Target::Folder(path) | Target::Reveal(path)) => Target::Reveal(path),
        (_, target) => target,
    }).collect();
    Some(ExternalRequest { targets, properties: matches!(request.method, Method::Properties),
        token: (!request.token.is_empty()).then_some(request.token) })
}

pub enum Outcome {
    Primary(Bus),
    Forwarded,
    Unavailable,
}

pub struct Bus {
    initial: Option<ExternalRequest>,
    attach: Option<SyncSender<Gui>>,
    wake: Option<SyncSender<BusMsg>>,
    stop: Arc<AtomicBool>,
    worker: Option<thread::JoinHandle<()>>,
}

pub struct Attachment(SyncSender<Gui>);

impl Attachment {
    /// Sends handles only; never connects or waits on D-Bus from the UI.
    pub fn attach(self, events: Sender<ServiceEvent>, ctx: egui::Context) {
        let _ = self.0.try_send((events, ctx));
    }
}

impl Bus {
    pub fn take_initial(&mut self) -> Option<ExternalRequest> { self.initial.take() }

    pub fn attachment(&self) -> Attachment {
        Attachment(self.attach.as_ref().unwrap().clone())
    }
}

impl Drop for Bus {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        self.attach.take();
        if let Some(wake) = self.wake.take() {
            let _ = wake.try_send(BusMsg::Stop);
        }
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

struct Mode { service: bool, focus: bool }

enum Ready { Primary(Option<ExternalRequest>), Forwarded, Unavailable }

pub fn start(launch: &Launch, token: String) -> zbus::Result<Outcome> {
    start_at(launch, token, None, std::env::var_os("HYPRLAND_INSTANCE_SIGNATURE").is_some())
}

fn start_at(launch: &Launch, token: String, address: Option<String>, focus: bool) -> zbus::Result<Outcome> {
    let uris = launch.targets.iter().map(|target| match target {
        Target::Folder(path) | Target::Reveal(path) => qk_core::paths::path_to_uri(path),
        Target::Trash => "trash:///".into(),
        Target::Uri(uri) => uri.clone(),
    }).collect();
    let (ready_tx, ready_rx) = mpsc::channel();
    let (attach_tx, attach_rx) = mpsc::sync_channel(1);
    let (open_tx, open_rx) = mpsc::sync_channel(64);
    let stop = Arc::new(AtomicBool::new(false));
    let stopping = stop.clone();
    let service = launch.service;
    let worker_tx = open_tx.clone();
    let worker = thread::Builder::new().name("qk-bus".into()).spawn(move || {
        if let Err(error) = run(uris, token, address, &ready_tx, (attach_rx, worker_tx, open_rx), &stopping, Mode { service, focus }) {
            let _ = ready_tx.send(Err(error));
        }
    })?;
    let mut bus = Bus { initial: None, attach: Some(attach_tx), wake: Some(open_tx), stop, worker: Some(worker) };
    match ready_rx.recv().map_err(|_| zbus::Error::Failure("qk-bus stopped during startup".into()))?? {
        Ready::Primary(initial) => { bus.initial = initial; Ok(Outcome::Primary(bus)) },
        outcome => {
            // The forwarding/unavailable worker has already finished.
            if let Some(worker) = bus.worker.take() { let _ = worker.join(); }
            Ok(match outcome { Ready::Forwarded => Outcome::Forwarded, _ => Outcome::Unavailable })
        }
    }
}

fn run(
    uris: Vec<String>, token: String, address: Option<String>, ready: &Sender<zbus::Result<Ready>>,
    (attach, open_tx, open_rx): (Receiver<Gui>, SyncSender<BusMsg>, Receiver<BusMsg>), stop: &AtomicBool, mode: Mode,
) -> zbus::Result<()> {
    let connect = || -> zbus::Result<Connection> {
        let builder = match address.as_deref() {
            Some(address) => Builder::address(address)?,
            None => Builder::session()?,
        };
        builder.method_timeout(Duration::from_secs(2))
            .serve_at(PATH, QuackInterface(open_tx.clone()))?
            .serve_at(FILE_MANAGER_PATH, FileManagerInterface(open_tx))?.build()
    };
    let connection = match connect() {
        Ok(connection) => connection,
        Err(error) => {
            qk_core::log::warn("bus", format_args!("session bus unavailable, running standalone: {error}"));
            let _ = ready.send(Ok(Ready::Unavailable));
            return Ok(());
        }
    };
    // Do not replace the winner of a simultaneous startup or queue a second window.
    let flags = RequestNameFlags::AllowReplacement | RequestNameFlags::DoNotQueue;
    match connection.request_name_with_flags(NAME, flags) {
        Ok(RequestNameReply::PrimaryOwner | RequestNameReply::AlreadyOwner) => {},
        Ok(RequestNameReply::Exists) | Err(zbus::Error::NameTaken) => {
            // Pin this request to the current unique owner; never activate a new service.
            let dbus = zbus::blocking::fdo::DBusProxy::new(&connection)?;
            let owner = dbus.get_name_owner(NAME.try_into()?)?;
            let proxy = Proxy::new(&connection, owner, PATH, INTERFACE)?;
            proxy.call::<_, _, ()>("Open", &(uris, token))?;
            // Activated for FileManager1 in the moment between the running
            // Quack's two names: the bus hands the waiting call to whoever takes
            // the name, so stay until the running Quack has it.
            if mode.service {
                let deadline = std::time::Instant::now() + SERVICE_WAIT;
                while !dbus.name_has_owner(FILE_MANAGER.try_into()?)? && std::time::Instant::now() < deadline {
                    thread::sleep(POLL);
                }
            }
            let _ = ready.send(Ok(Ready::Forwarded));
            return Ok(());
        }
        Ok(_) => return Err(zbus::Error::Failure("Unexpected queued Quack instance".into())),
        Err(error) => return Err(error),
    }
    // FileManager1 waits in the queue behind an owner that won't hand it over,
    // and comes back after one that took it (Nautilus) leaves: without the
    // queue, "Show in folder" started a second Quack that never answered.
    match connection.request_name_with_flags(FILE_MANAGER,
        RequestNameFlags::ReplaceExisting | RequestNameFlags::AllowReplacement) {
        Ok(RequestNameReply::PrimaryOwner | RequestNameReply::AlreadyOwner) => {},
        Ok(RequestNameReply::InQueue) => qk_core::log::warn("bus", "FileManager1 queued behind its current owner"),
        Ok(RequestNameReply::Exists) => return Err(zbus::Error::Failure("FileManager1 refused without a queue".into())),
        Err(error) => return Err(error),
    }
    let initial = if mode.service {
        let deadline = std::time::Instant::now() + SERVICE_WAIT;
        loop {
            let remaining = deadline.saturating_duration_since(std::time::Instant::now());
            if remaining.is_zero() || stop.load(Ordering::Relaxed) { break None }
            match open_rx.recv_timeout(remaining.min(POLL)) {
                Ok(BusMsg::Open(request)) => if let Some(request) = translate(request) { break Some(request) },
                Ok(BusMsg::Stop) => break None,
                Err(mpsc::RecvTimeoutError::Timeout) => {},
                Err(mpsc::RecvTimeoutError::Disconnected) => break None,
            }
        }
    } else { None };
    let _ = ready.send(Ok(Ready::Primary(initial)));
    // Open is already exported. The bounded queue keeps requests arriving before
    // eframe's context exists, without constructing a second fallback tab.
    let Ok((events, ctx)) = attach.recv() else { return Ok(()) };
    if stop.load(Ordering::Relaxed) { return Ok(()) }
    let focuser = if mode.focus {
        match crate::focus::Focuser::spawn() {
            Ok(focuser) => Some(focuser),
            Err(error) => { qk_core::log::warn("bus", format_args!("focus worker unavailable: {error}")); None },
        }
    } else { None };
    while !stop.load(Ordering::Relaxed) {
        let request = match open_rx.recv() {
            Ok(BusMsg::Open(request)) => request,
            Ok(BusMsg::Stop) | Err(_) => break,
        };
        let Some(external) = translate(request) else { continue };
        let legacy_focus = external.token.is_none();
        if events.send(ServiceEvent::External(external)).is_err() { break }
        if legacy_focus {
            if let Some(focuser) = &focuser { focuser.request(); }
        }
        ctx.request_repaint();
    }
    // The connection is dropped here, on the bus worker, releasing its name.
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{BufRead, BufReader};
    use std::os::unix::ffi::OsStringExt;
    use std::path::PathBuf;
    use std::process::{Child, Command, Stdio};
    use std::sync::atomic::AtomicU64;

    struct PrivateBus { daemon: Child, address: String, dir: PathBuf }

    impl PrivateBus {
        fn new() -> Self {
            static NEXT: AtomicU64 = AtomicU64::new(0);
            let dir = std::env::temp_dir().join(format!("quack-ipc-{}-{}", std::process::id(), NEXT.fetch_add(1, Ordering::Relaxed)));
            std::fs::create_dir(&dir).unwrap();
            std::fs::create_dir(dir.join("services")).unwrap();
            let config = include_str!("../../../scripts/fixtures/session.conf")
                .replace("@SERVICEDIR@", dir.join("services").to_str().unwrap());
            std::fs::write(dir.join("session.conf"), config).unwrap();
            let mut daemon = Command::new("dbus-daemon").arg("--nofork").arg("--print-address=1")
                .arg(format!("--config-file={}", dir.join("session.conf").display()))
                .stdout(Stdio::piped()).spawn().unwrap();
            let mut address = String::new();
            BufReader::new(daemon.stdout.take().unwrap()).read_line(&mut address).unwrap();
            assert!(address.starts_with("unix:"), "{address}");
            Self { daemon, address: address.trim().into(), dir }
        }

        fn start(&self, launch: &Launch, token: &str) -> zbus::Result<Outcome> {
            start_at(launch, token.into(), Some(self.address.clone()), false)
        }

        fn connection(&self) -> Connection {
            Builder::address(self.address.as_str()).unwrap().build().unwrap()
        }
    }

    impl Drop for PrivateBus {
        fn drop(&mut self) {
            let _ = self.daemon.kill();
            let _ = self.daemon.wait();
            std::fs::remove_dir_all(&self.dir).unwrap();
        }
    }

    fn primary(outcome: Outcome) -> Bus {
        match outcome { Outcome::Primary(bus) => bus, _ => panic!("Expected primary") }
    }

    fn external(rx: &Receiver<ServiceEvent>) -> ExternalRequest {
        match rx.recv_timeout(Duration::from_secs(3)).unwrap() {
            ServiceEvent::External(request) => request,
            _ => panic!("Expected external request"),
        }
    }

    fn assert_name_released(dbus: &zbus::blocking::fdo::DBusProxy<'_>, name: &str) {
        // Dropping zbus::Connection gracefully shuts it down in the background;
        // joining qk-bus cannot synchronize the daemon's NameOwnerChanged.
        let deadline = std::time::Instant::now() + Duration::from_secs(2);
        while dbus.name_has_owner(name.try_into().unwrap()).unwrap() {
            assert!(std::time::Instant::now() < deadline, "Name still owned after shutdown: {name}");
            thread::sleep(Duration::from_millis(10));
        }
    }

    #[test]
    fn private_bus_filemanager_translates_all_methods_and_releases_both_names() {
        let private = PrivateBus::new();
        let owner = primary(private.start(&Launch::default(), "").unwrap());
        let (tx, rx) = mpsc::channel();
        owner.attachment().attach(tx, egui::Context::default());
        let connection = private.connection();
        let proxy = Proxy::new(&connection, "org.freedesktop.FileManager1",
            "/org/freedesktop/FileManager1", "org.freedesktop.FileManager1").unwrap();
        let file = private.dir.join(std::ffi::OsString::from_vec(b"raw-\xff #.txt".to_vec()));
        std::fs::write(&file, "test").unwrap();
        let uri = qk_core::paths::path_to_uri(&file);
        for (method, targets, properties) in [
            ("ShowFolders", vec![Target::Folder(private.dir.clone())], false),
            ("ShowItems", vec![Target::Reveal(file.clone()), Target::Reveal(private.dir.clone())], false),
            ("ShowItemProperties", vec![Target::Reveal(file.clone()), Target::Reveal(private.dir.clone())], true),
        ] {
            let uris = if method == "ShowFolders" { vec![qk_core::paths::path_to_uri(&private.dir)] }
                else { vec![uri.clone(), qk_core::paths::path_to_uri(&private.dir)] };
            proxy.call::<_, _, ()>(method, &(uris, "startup-token")).unwrap();
            let request = external(&rx);
            assert_eq!(request.targets, targets, "{method}");
            assert_eq!(request.properties, properties, "{method}");
            assert_eq!(request.token.as_deref(), Some("startup-token"));
        }
        for method in ["ShowFolders", "ShowItems", "ShowItemProperties"] {
            assert!(proxy.call::<_, _, ()>(method, &(vec!["--service"], "")).is_err());
            proxy.call::<_, _, ()>(method, &(vec!["file:///nonexistent/quack-a4"], "")).unwrap();
            proxy.call::<_, _, ()>(method, &(Vec::<String>::new(), "")).unwrap();
        }
        // A barrier request proves invalid targets did not enqueue an event.
        assert!(matches!(private.start(&Launch::default(), "barrier").unwrap(), Outcome::Forwarded));
        assert_eq!(external(&rx).token.as_deref(), Some("barrier"));
        assert!(rx.try_recv().is_err());
        drop(owner);
        let dbus = zbus::blocking::fdo::DBusProxy::new(&connection).unwrap();
        for name in [NAME, "org.freedesktop.FileManager1"] {
            assert_name_released(&dbus, name);
        }
    }

    #[test]
    fn private_bus_service_consumes_first_request_once_and_keeps_later_requests() {
        for method in ["ShowFolders", "ShowItems", "ShowItemProperties", "Open"] {
            let private = PrivateBus::new();
            let address = private.address.clone();
            let worker = thread::spawn(move || start_at(&Launch { service: true, targets: vec![] },
                String::new(), Some(address), false).unwrap());
            let connection = private.connection();
            let dbus = zbus::blocking::fdo::DBusProxy::new(&connection).unwrap();
            let deadline = std::time::Instant::now() + Duration::from_secs(2);
            while !dbus.name_has_owner(FILE_MANAGER.try_into().unwrap()).unwrap() {
                assert!(std::time::Instant::now() < deadline);
                thread::sleep(Duration::from_millis(5));
            }
            let (name, path, interface) = if method == "Open" { (NAME, PATH, INTERFACE) }
                else { (FILE_MANAGER, FILE_MANAGER_PATH, FILE_MANAGER) };
            let proxy = Proxy::new(&connection, name, path, interface).unwrap();
            let uri = qk_core::paths::path_to_uri(&private.dir);
            proxy.call::<_, _, ()>(method, &(vec![uri.clone()], "initial")).unwrap();
            proxy.call::<_, _, ()>(method, &(vec![uri], "later")).unwrap();
            let mut owner = primary(worker.join().unwrap());
            let initial = owner.take_initial().expect("Service must start in the requested target");
            let target = if method == "ShowItems" || method == "ShowItemProperties" {
                Target::Reveal(private.dir.clone())
            } else { Target::Folder(private.dir.clone()) };
            assert_eq!(initial.targets, vec![target.clone()]);
            assert_eq!(initial.properties, method == "ShowItemProperties");
            assert_eq!(initial.token.as_deref(), Some("initial"));
            assert!(owner.take_initial().is_none());
            let (tx, rx) = mpsc::channel();
            owner.attachment().attach(tx, egui::Context::default());
            let later = external(&rx);
            assert_eq!(later.targets, vec![target]);
            assert_eq!(later.token.as_deref(), Some("later"));
            assert!(rx.try_recv().is_err());
        }
    }

    #[test]
    fn private_bus_service_without_request_falls_back_after_two_seconds() {
        let private = PrivateBus::new();
        let started = std::time::Instant::now();
        let mut owner = primary(private.start(&Launch { service: true, targets: vec![] }, "").unwrap());
        assert!(owner.take_initial().is_none());
        assert!(started.elapsed() >= SERVICE_WAIT);
        assert!(started.elapsed() < Duration::from_secs(4));
    }

    #[test]
    fn private_bus_filemanager_replaces_willing_owners_and_queues_behind_the_rest() {
        for replaceable in [false, true] {
            let private = PrivateBus::new();
            let connection = private.connection();
            let flags = if replaceable { RequestNameFlags::AllowReplacement | RequestNameFlags::DoNotQueue }
                else { RequestNameFlags::DoNotQueue.into() };
            connection.request_name_with_flags(FILE_MANAGER, flags).unwrap();
            let owner = primary(private.start(&Launch::default(), "").unwrap());
            let dbus = zbus::blocking::fdo::DBusProxy::new(&connection).unwrap();
            let incumbent = dbus.get_name_owner(FILE_MANAGER.try_into().unwrap()).unwrap();
            assert_eq!(incumbent.as_str() == connection.unique_name().unwrap().as_str(), !replaceable);
            if !replaceable {
                connection.release_name(FILE_MANAGER).unwrap();
                // ReleaseName hands the name to the queued Quack before it replies.
                let next = dbus.get_name_owner(FILE_MANAGER.try_into().unwrap()).unwrap();
                assert_ne!(next.as_str(), connection.unique_name().unwrap().as_str());
                assert_eq!(dbus.get_name_owner(NAME.try_into().unwrap()).unwrap(), next, "Quack holds both names");
                assert!(matches!(private.start(&Launch::default(), "still-single").unwrap(), Outcome::Forwarded));
            }
            drop(owner);
        }
    }

    #[test]
    fn private_bus_forwards_before_ui_exists_and_preserves_bytes_token_and_repaint() {
        let private = PrivateBus::new();
        let owner = primary(private.start(&Launch::default(), "").unwrap());
        let path = private.dir.join(std::ffi::OsString::from_vec(b"raw-\xff #.txt".to_vec()));
        std::fs::write(&path, "test").unwrap();
        let launch = Launch { targets: vec![Target::Reveal(path.clone()), Target::Trash,
            Target::Uri("smb://server/share".into())], service: false };
        assert!(matches!(private.start(&launch, "activation-token").unwrap(), Outcome::Forwarded));
        let (tx, rx) = mpsc::channel();
        let ctx = egui::Context::default();
        let repaints = Arc::new(AtomicU64::new(0));
        let called = repaints.clone();
        ctx.set_request_repaint_callback(move |_| { called.fetch_add(1, Ordering::Relaxed); });
        owner.attachment().attach(tx, ctx);
        let request = external(&rx);
        assert_eq!(request.targets, launch.targets);
        assert_eq!(request.token.as_deref(), Some("activation-token"));
        assert!(!request.properties);
        // Receive precedes repaint; synchronize with a second queued request.
        assert!(matches!(private.start(&Launch::default(), "").unwrap(), Outcome::Forwarded));
        let second = external(&rx);
        assert!(second.targets.is_empty());
        assert!(second.token.is_none());
        assert!(repaints.load(Ordering::Relaxed) > 0);
        drop(owner);
        let connection = private.connection();
        let dbus = zbus::blocking::fdo::DBusProxy::new(&connection).unwrap();
        assert_name_released(&dbus, NAME);
        drop(primary(private.start(&Launch::default(), "").unwrap()));
    }

    #[test]
    fn private_bus_simultaneous_startups_elect_exactly_one_owner_and_keep_every_request() {
        let private = PrivateBus::new();
        let barrier = Arc::new(std::sync::Barrier::new(6));
        let threads: Vec<_> = (0..6).map(|index| {
            let barrier = barrier.clone();
            let address = private.address.clone();
            thread::spawn(move || {
                barrier.wait();
                (index, start_at(&Launch::default(), index.to_string(), Some(address), false).unwrap())
            })
        }).collect();
        let mut winner = None;
        let mut expected = Vec::new();
        for worker in threads {
            let (index, outcome) = worker.join().unwrap();
            match outcome {
                Outcome::Primary(bus) => { assert!(winner.is_none()); winner = Some(bus); },
                Outcome::Forwarded => expected.push(index.to_string()),
                Outcome::Unavailable => panic!("Private bus unavailable"),
            }
        }
        assert_eq!(expected.len(), 5);
        let (tx, rx) = mpsc::channel();
        winner.as_ref().unwrap().attachment().attach(tx, egui::Context::default());
        let mut received: Vec<_> = (0..5).map(|_| external(&rx).token.unwrap()).collect();
        received.sort(); expected.sort();
        assert_eq!(received, expected);
    }

    #[test]
    fn private_bus_discards_missing_targets_and_limits_each_request_to_eight() {
        let private = PrivateBus::new();
        let owner = primary(private.start(&Launch::default(), "").unwrap());
        let (tx, rx) = mpsc::channel();
        owner.attachment().attach(tx, egui::Context::default());
        let connection = private.connection();
        let proxy = Proxy::new(&connection, NAME, PATH, INTERFACE).unwrap();
        let missing = qk_core::paths::path_to_uri(&private.dir.join("missing"));
        proxy.call::<_, _, ()>("Open", &(vec![missing], "discarded")).unwrap();
        let launch = Launch { targets: vec![Target::Folder(private.dir.clone()); 10], service: false };
        assert!(matches!(private.start(&launch, "eight").unwrap(), Outcome::Forwarded));
        let request = external(&rx);
        assert_eq!(request.token.as_deref(), Some("eight"));
        assert_eq!(request.targets, vec![Target::Folder(private.dir.clone()); 8]);
        assert!(rx.try_recv().is_err());
    }

    #[test]
    fn private_bus_wrong_incumbent_is_an_error_instead_of_a_second_window() {
        let private = PrivateBus::new();
        let incumbent = private.connection();
        incumbent.request_name(NAME).unwrap();
        assert!(private.start(&Launch::default(), "").is_err());
    }

    #[test]
    fn unavailable_bus_allows_standalone_without_using_the_session_bus() {
        assert!(matches!(start_at(&Launch::default(), String::new(),
            Some("unix:path=/nonexistent/quack-test-bus".into()), false).unwrap(), Outcome::Unavailable));
    }

    #[test]
    fn open_rejects_cli_injection_and_reports_queue_backpressure() {
        let (tx, rx) = mpsc::sync_channel(1);
        let interface = QuackInterface(tx);
        for invalid in ["--service", "--", "/tmp", "relative"] {
            assert!(matches!(interface.open(vec![invalid.into()], String::new()), Err(zbus::fdo::Error::InvalidArgs(_))));
        }
        assert!(rx.try_recv().is_err());
        interface.open(vec!["file:///tmp".into()], String::new()).unwrap();
        assert!(matches!(interface.open(Vec::new(), String::new()), Err(zbus::fdo::Error::LimitsExceeded(_))));
        drop(rx);
        assert!(matches!(interface.open(Vec::new(), String::new()), Err(zbus::fdo::Error::Failed(_))));
    }
}
