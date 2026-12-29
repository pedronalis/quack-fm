//! Wayland objects owned by Quack, beside winit's event queue.

pub(crate) mod drag;

pub use drag::DragIcon;
use std::ffi::c_void;
use std::io::Write;
use std::os::fd::{AsFd, AsRawFd, FromRawFd, OwnedFd};
use std::path::PathBuf;
use std::sync::{
    Arc,
    atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering},
    mpsc::{self, Sender},
};
use std::thread;
use std::time::{Duration, Instant};

use raw_window_handle::{HasDisplayHandle, HasWindowHandle, RawDisplayHandle, RawWindowHandle};
use wayland_backend::client::{Backend, ObjectId};
use wayland_client::protocol::{
    wl_buffer, wl_callback, wl_compositor, wl_data_device, wl_data_device_manager, wl_data_offer,
    wl_data_source, wl_keyboard, wl_pointer, wl_registry, wl_seat, wl_shm, wl_shm_pool, wl_surface,
};
use wayland_client::{Connection, Dispatch, Proxy, QueueHandle, WEnum};
use wayland_protocols::xdg::activation::v1::client::xdg_activation_v1;
use wayland_protocols::xdg::foreign::zv2::client::{zxdg_imported_v2, zxdg_importer_v2};

use crate::service::ServiceEvent;

#[derive(Debug)]
/// `surface`: which of Quack's windows (its wl_surface's protocol id).
pub enum DropIn {
    Enter { pos: egui::Pos2, surface: u32 },
    Motion { pos: egui::Pos2, surface: u32 },
    Leave,
    /// `own`: a drag that started in another Quack window.
    Drop { pos: egui::Pos2, uris: Vec<String>, surface: u32, own: bool },
}

pub enum WlRequest {
    StartDrag { paths: Vec<PathBuf>, icon: DragIcon },
    /// Holds the clipboard with these (MIME type, bytes), as the program in
    /// focus: the way when the compositor has no data-control (GNOME).
    /// `reply` says whether the compositor was asked (it needs an input serial).
    SetSelection { items: Vec<(String, Vec<u8>)>, reply: mpsc::Sender<bool> },
    /// The clipboard's bytes in the first of `mimes` it offers; `None` when
    /// it offers none of them. No answer (the sender dropped) when the owner
    /// did not answer in time.
    ReadSelection { mimes: Vec<&'static str>, reply: mpsc::Sender<Option<Vec<u8>>> },
    Activate { token: String },
    SetParent { parent_window: String },
}

fn new_wake_fd() -> Option<Arc<OwnedFd>> {
    // SAFETY: eventfd returns a new descriptor or -1 on error.
    let fd = unsafe { libc::eventfd(0, libc::EFD_NONBLOCK | libc::EFD_CLOEXEC) };
    if fd < 0 {
        return None;
    }
    // SAFETY: fd is a freshly created, owned descriptor.
    Some(Arc::new(unsafe { OwnedFd::from_raw_fd(fd) }))
}

fn signal_wake(fd: &OwnedFd) {
    let one = 1u64.to_ne_bytes();
    loop {
        // SAFETY: one points to 8 readable bytes for the duration of the syscall.
        let n = unsafe { libc::write(fd.as_raw_fd(), one.as_ptr().cast(), one.len()) };
        if n >= 0 {
            break;
        }
        let err = std::io::Error::last_os_error().kind();
        if err != std::io::ErrorKind::Interrupted {
            break;
        }
    }
}

fn drain_wake(fd: &OwnedFd) {
    let mut buf = [0u8; 8];
    loop {
        // SAFETY: buf points to 8 writable bytes for the duration of the syscall.
        let n = unsafe { libc::read(fd.as_raw_fd(), buf.as_mut_ptr().cast(), buf.len()) };
        if n < 0 {
            let err = std::io::Error::last_os_error().kind();
            if err != std::io::ErrorKind::Interrupted {
                break;
            }
        } else if n == 0 {
            break;
        }
    }
}

#[derive(Clone)]
pub struct WlSender {
    tx: mpsc::SyncSender<WlRequest>,
    wake: Arc<OwnedFd>,
}

impl WlSender {
    pub fn try_send(&self, request: WlRequest) -> Result<(), mpsc::TrySendError<WlRequest>> {
        let res = self.tx.try_send(request);
        if res.is_ok() {
            signal_wake(&self.wake);
        }
        res
    }
}

pub struct WlLink {
    sender: WlSender,
    /// The window surface under the pointer (protocol id, 0 for none), so the
    /// app can tell which viewport a surface is.
    hovered: Arc<Hover>,
    stop: Arc<AtomicBool>,
    worker: Option<thread::JoinHandle<()>>,
}

impl WlLink {
    /// Runtime backend detection only: no registry roundtrip on the UI thread.
    pub fn from_context(
        cc: &eframe::CreationContext<'_>,
        events: Sender<ServiceEvent>,
    ) -> Option<Self> {
        let (RawDisplayHandle::Wayland(display), RawWindowHandle::Wayland(window)) = (
            cc.display_handle().ok()?.as_raw(),
            cc.window_handle().ok()?.as_raw(),
        ) else {
            return None;
        };
        // SAFETY: on_exit drops and joins the link before eframe destroys winit's
        // root surface/display. Neither pointer escapes the joined worker.
        unsafe {
            Self::connect(
                display.display.as_ptr(),
                window.surface.as_ptr(),
                events,
                cc.egui_ctx.clone(),
            )
        }
    }

    /// # Safety
    /// Both pointers must belong to the same live Wayland connection and outlive
    /// this link. Drop/join the link before destroying either foreign object.
    pub unsafe fn connect(
        display: *mut c_void,
        surface: *mut c_void,
        events: Sender<ServiceEvent>,
        ctx: egui::Context,
    ) -> Option<Self> {
        if display.is_null() || surface.is_null() {
            return None;
        }
        let (requests, rx) = mpsc::sync_channel(32);
        let wake = new_wake_fd()?;
        let sender = WlSender { tx: requests, wake: wake.clone() };
        let stop = Arc::new(AtomicBool::new(false));
        let hovered = Arc::new(Hover::default());
        let hovering = hovered.clone();
        let stopping = stop.clone();
        // Raw handles cross a thread boundary under the lifetime contract above.
        let (display, surface) = (display as usize, surface as usize);
        let worker = thread::Builder::new()
            .name("qk-wl".into())
            .spawn(move || {
                // SAFETY: the caller keeps the handles alive until this thread joins.
                let connection = Connection::from_backend(unsafe {
                    Backend::from_foreign_display(display as *mut _)
                });
                let result = run(&connection, surface, (rx, &wake), &stopping, hovering, events, ctx);
                if let Err(error) = result {
                    qk_core::to_stderr!("Quack Wayland: {error}");
                }
                // The guest backend never disconnects winit's wl_display.
                qk_core::to_stderr!("Quack Wayland: worker stopped");
            })
            .ok()?;
        Some(Self {
            sender,
            hovered,
            stop,
            worker: Some(worker),
        })
    }

    /// The window surface under the pointer (protocol id, 0 for none) and
    /// where on it, in surface coordinates (logical pixels).
    pub fn hovered(&self) -> (u32, egui::Pos2) {
        self.hovered.get()
    }

    /// The app knows the window of `surface`: the link stops asking for
    /// frames to learn it.
    pub fn learned(&self, surface: u32) {
        self.hovered.learned.store(surface, Ordering::Relaxed);
    }

    /// The first window's surface (protocol id).
    pub fn root_surface(&self) -> u32 {
        self.hovered.root.load(Ordering::Relaxed)
    }

    /// `(seen, own, has_files)` from the Wayland seat's clipboard selection.
    pub fn clipboard_state(&self) -> (bool, bool, bool) {
        let bits = self.hovered.clip.load(Ordering::Relaxed);
        (bits & 1 != 0, bits & 2 != 0, bits & 4 != 0)
    }

    /// Whether the selection is a cut made here.
    pub fn clipboard_is_cut(&self) -> bool {
        self.hovered.clip.load(Ordering::Relaxed) & 8 != 0
    }

    /// Monotonic counter incremented on every Wayland clipboard selection event.
    pub fn clipboard_gen(&self) -> u64 {
        self.hovered.clip_gen.load(Ordering::Relaxed)
    }

    /// A sender for another thread (the clipboard's).
    pub fn requester(&self) -> WlSender {
        self.sender.clone()
    }

    pub fn send(&self, request: WlRequest) -> bool {
        // No blocking backpressure or IO in a frame. Activation is best effort.
        self.sender.try_send(request).is_ok()
    }
}

impl Drop for WlLink {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        signal_wake(&self.sender.wake);
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

/// What the pointer is over, shared with the app.
#[derive(Default)]
struct Hover {
    /// Surface id in the high half, x and y in half pixels in the low one:
    /// one word, so a read never pairs one surface with another's spot.
    now: std::sync::atomic::AtomicU64,
    root: AtomicU32,
    learned: AtomicU32,
    /// Bit 0: selection seen, bit 1: Quack owns selection, bit 2: offers
    /// file URIs, bit 3: is a cut from Quack.
    clip: AtomicU32,
    clip_gen: AtomicU64,
}

impl Hover {
    fn set(&self, surface: u32, x: f64, y: f64) {
        let half = |v: f64| u64::from((v * 2.0).round().clamp(0.0, f64::from(u16::MAX)) as u16);
        self.now.store(u64::from(surface) << 32 | half(x) << 16 | half(y), Ordering::Relaxed);
    }

    fn get(&self) -> (u32, egui::Pos2) {
        let now = self.now.load(Ordering::Relaxed);
        let half = |v: u64| f32::from((v & 0xffff) as u16) / 2.0;
        ((now >> 32) as u32, egui::pos2(half(now >> 16), half(now)))
    }

    fn surface(&self) -> u32 {
        (self.now.load(Ordering::Relaxed) >> 32) as u32
    }
}

#[derive(Default)]
struct ClickSerial {
    value: AtomicU32,
    over_surface: bool,
}

impl ClickSerial {
    fn enter(&mut self, ours: bool) {
        self.leave();
        self.over_surface = ours;
    }
    fn leave(&mut self) {
        self.over_surface = false;
        self.value.store(0, Ordering::Relaxed);
    }
    fn button(&self, serial: u32, button: u32, pressed: bool) {
        if button == 272 {
            self.value.store(
                if pressed && self.over_surface {
                    serial
                } else {
                    0
                },
                Ordering::Relaxed,
            );
        }
    }
}

struct Outgoing {
    source: wl_data_source::WlDataSource,
    /// The window it started from: dropping back on it is the app's own drop.
    origin: wl_surface::WlSurface,
    surface: wl_surface::WlSurface,
    buffer: wl_buffer::WlBuffer,
    payloads: Vec<Arc<Vec<u8>>>,
    /// A successful native grab sends pointer.leave before its eventual release.
    grabbed: bool,
}

struct Offer {
    proxy: wl_data_offer::WlDataOffer,
    mimes: Vec<String>,
}

struct Incoming {
    offer: wl_data_offer::WlDataOffer,
    mime: String,
    pos: egui::Pos2,
    surface: u32,
    /// Quack's own drag, from another of its windows.
    own: bool,
}

struct Transfer {
    incoming: Incoming,
    pipe: drag::ReadPipe,
}

/// What Quack offers on the clipboard: (MIME type, bytes).
type ClipItems = Vec<(String, Arc<Vec<u8>>)>;

struct State {
    surface: wl_surface::WlSurface,
    /// The window under the pointer: any of Quack's windows (a pointer only
    /// enters this client's own surfaces). A drag starts from it.
    pointer_surface: Option<wl_surface::WlSurface>,
    hovered: Arc<Hover>,
    registry: Option<wl_registry::WlRegistry>,
    seat: Option<wl_seat::WlSeat>,
    pointer: Option<wl_pointer::WlPointer>,
    /// Only for the serial of the last key: setting the clipboard needs one.
    keyboard: Option<wl_keyboard::WlKeyboard>,
    /// The last input event's serial (key or button).
    input_serial: u32,
    /// What the clipboard offers while a Quack window has the keyboard.
    selection: Option<Offer>,
    /// The clipboard as Quack holds it: the source and its (MIME type, bytes).
    clip_source: Option<(wl_data_source::WlDataSource, ClipItems)>,
    manager: Option<wl_data_device_manager::WlDataDeviceManager>,
    device: Option<wl_data_device::WlDataDevice>,
    offers: Vec<Offer>,
    incoming: Option<Incoming>,
    reads: Vec<Transfer>,
    outgoing: Option<Outgoing>,
    writes: Vec<drag::WritePipe>,
    events: Sender<ServiceEvent>,
    ctx: egui::Context,
    compositor: Option<wl_compositor::WlCompositor>,
    shm: Option<wl_shm::WlShm>,
    activation: Option<xdg_activation_v1::XdgActivationV1>,
    importer: Option<zxdg_importer_v2::ZxdgImporterV2>,
    importer_global: Option<u32>,
    parent: Option<zxdg_imported_v2::ZxdgImportedV2>,
    seat_global: Option<u32>,
    click: ClickSerial,
    globals_done: bool,
    trace: bool,
}

fn run(
    connection: &Connection,
    surface: usize,
    (requests, wake): (mpsc::Receiver<WlRequest>, &OwnedFd),
    stop: &AtomicBool,
    hovered: Arc<Hover>,
    events: Sender<ServiceEvent>,
    ctx: egui::Context,
) -> Result<(), Box<dyn std::error::Error>> {
    // SAFETY: the handle is winit's live wl_surface; we only refer to it as a
    // request argument/identity, never change its queue or destroy it.
    let id = unsafe { ObjectId::from_ptr(wl_surface::WlSurface::interface(), surface as *mut _) }?;
    hovered.root.store(id.protocol_id(), Ordering::Relaxed);
    let mut state = State {
        surface: wl_surface::WlSurface::from_id(connection, id)?,
        registry: None,
        seat: None,
        pointer: None,
        keyboard: None,
        input_serial: 0,
        selection: None,
        clip_source: None,
        pointer_surface: None,
        hovered,
        manager: None,
        device: None,
        offers: Vec::new(),
        incoming: None,
        reads: Vec::new(),
        outgoing: None,
        writes: Vec::new(),
        events,
        ctx: ctx.clone(),
        compositor: None,
        shm: None,
        activation: None,
        importer: None,
        importer_global: None,
        parent: None,
        seat_global: None,
        click: ClickSerial::default(),
        globals_done: false,
        trace: cfg!(feature = "test-hooks") && std::env::var_os("QUACK_DEBUG_WAYLAND").is_some(),
    };
    let mut queue = connection.new_event_queue::<State>();
    let qh = queue.handle();
    state.registry = Some(connection.display().get_registry(&qh, ()));
    connection.display().sync(&qh, ());
    let deadline = Instant::now() + Duration::from_secs(3);
    let result = (|| {
        let mut ready = false;
        while !stop.load(Ordering::Relaxed) {
            queue.dispatch_pending(&mut state)?;
            state.writes.retain_mut(drag::WritePipe::pump);
            state.pump_reads();
            state.ensure_device(&qh);
            if !ready {
                if state.globals_done {
                    if state.manager.is_none() {
                        return Err("missing wl_data_device_manager v3".into());
                    }
                    ready = true;
                    qk_core::to_stderr!("Quack Wayland: ready (foreign display, private queue)");
                    ctx.request_repaint();
                } else if Instant::now() >= deadline {
                    return Err("registry timed out".into());
                }
            }
            if ready {
                for request in requests.try_iter() {
                    match request {
                        WlRequest::StartDrag { paths, icon } => {
                            if let Err(error) = state.start_drag(paths, icon, &qh) {
                                qk_core::to_stderr!("Quack Wayland: drag rejected: {error}");
                                state.drag_event(false);
                            }
                        }
                        WlRequest::SetSelection { items, reply } => {
                            let _ = reply.send(state.set_selection(items, &qh));
                        }
                        WlRequest::ReadSelection { mimes, reply } => state.read_selection(&mimes, reply),
                        WlRequest::SetParent { parent_window } => {
                            state.set_parent(&parent_window, &qh);
                        }
                        WlRequest::Activate { token } => {
                            if !valid_activation_token(&token) || !state.surface.is_alive() {
                                continue;
                            }
                            if let Some(activation) = &state.activation {
                                activation.activate(token, &state.surface);
                                qk_core::to_stderr!("Quack Wayland: Activate sent");
                            }
                        }
                    }
                }
            }
            match connection.flush() {
                Ok(()) => {}
                Err(wayland_client::backend::WaylandError::Io(error))
                    if error.kind() == std::io::ErrorKind::WouldBlock => {}
                Err(error) => return Err(error.into()),
            }
            // Always prepare before polling: winit may read the shared socket
            // and enqueue our events while its own event queue is asleep.
            if let Some(guard) = queue.prepare_read() {
                let mut fds = Vec::with_capacity(2 + state.writes.len() + state.reads.len());
                fds.push(libc::pollfd {
                    fd: guard.connection_fd().as_raw_fd(),
                    events: libc::POLLIN | libc::POLLERR | libc::POLLHUP,
                    revents: 0,
                });
                fds.push(libc::pollfd {
                    fd: wake.as_raw_fd(),
                    events: libc::POLLIN,
                    revents: 0,
                });
                let mut pipe_deadline: Option<Instant> = None;
                for w in &state.writes {
                    fds.push(libc::pollfd {
                        fd: w.raw_fd(),
                        events: libc::POLLOUT,
                        revents: 0,
                    });
                    let d = w.deadline();
                    pipe_deadline = Some(pipe_deadline.map_or(d, |cur| cur.min(d)));
                }
                for r in &state.reads {
                    fds.push(libc::pollfd {
                        fd: r.pipe.raw_fd(),
                        events: libc::POLLIN,
                        revents: 0,
                    });
                    let d = r.pipe.deadline();
                    pipe_deadline = Some(pipe_deadline.map_or(d, |cur| cur.min(d)));
                }
                let timeout_ms = if !ready {
                    deadline
                        .saturating_duration_since(Instant::now())
                        .as_millis()
                        .clamp(1, 100) as libc::c_int
                } else if let Some(d) = pipe_deadline {
                    d.saturating_duration_since(Instant::now())
                        .as_millis()
                        .clamp(1, 1_000) as libc::c_int
                } else {
                    -1
                };
                // SAFETY: fds points to initialized pollfd entries for this call.
                let n = unsafe { libc::poll(fds.as_mut_ptr(), fds.len() as libc::nfds_t, timeout_ms) };
                if n < 0 {
                    let error = std::io::Error::last_os_error();
                    if error.kind() != std::io::ErrorKind::Interrupted {
                        return Err(error.into());
                    }
                } else if n > 0 {
                    if fds[1].revents & libc::POLLIN != 0 {
                        drain_wake(wake);
                    }
                    let wl_revents = fds[0].revents;
                    if wl_revents & (libc::POLLERR | libc::POLLHUP) != 0 && wl_revents & libc::POLLIN == 0 {
                        return Err("wayland socket disconnected".into());
                    }
                    if wl_revents & libc::POLLIN != 0 {
                        match guard.read() {
                            Ok(_) => {}
                            Err(wayland_client::backend::WaylandError::Io(error))
                                if error.kind() == std::io::ErrorKind::WouldBlock => {}
                            Err(error) => return Err(error.into()),
                        }
                    }
                }
                // Non-zero poll wakes drop guard cleanly without reading.
            }
        }
        Ok(())
    })();
    state.cleanup();
    let _ = connection.flush();
    result
}

impl State {
    fn set_selection(&mut self, items: Vec<(String, Vec<u8>)>, qh: &QueueHandle<Self>) -> bool {
        let (Some(manager), Some(device)) = (&self.manager, &self.device) else { return false };
        // No key or click yet: the compositor would ignore it.
        if self.input_serial == 0 {
            return false;
        }
        let source = manager.create_data_source(qh, ());
        for (mime, _) in &items {
            source.offer(mime.clone());
        }
        device.set_selection(Some(&source), self.input_serial);
        let items = items.into_iter().map(|(mime, bytes)| (mime, Arc::new(bytes))).collect();
        if let Some((old, _)) = self.clip_source.replace((source, items)) {
            old.destroy();
        }
        self.hovered.clip.store(1 | 2, Ordering::Relaxed);
        true
    }

    /// The reading runs on its own thread: the owner may answer slowly or never.
    fn read_selection(&self, mimes: &[&'static str], reply: mpsc::Sender<Option<Vec<u8>>>) {
        let chosen = self.selection.as_ref().and_then(|offer| {
            mimes.iter().find(|mime| offer.mimes.iter().any(|m| m == **mime)).map(|mime| (offer.proxy.clone(), *mime))
        });
        let Some((offer, mime)) = chosen else {
            let _ = reply.send(None);
            return;
        };
        if crate::clipboard::READING.swap(true, Ordering::Relaxed) {
            return;
        }
        match std::os::unix::net::UnixStream::pair() {
            Ok((read, write)) => {
                offer.receive(mime.into(), write.as_fd());
                drop(write);
                thread::spawn(move || {
                    struct Guard;
                    impl Drop for Guard {
                        fn drop(&mut self) {
                            crate::clipboard::READING.store(false, Ordering::Relaxed);
                        }
                    }
                    let _guard = Guard;
                    let done = crate::clipboard::read_pipe(&read);
                    if let Ok(bytes) = done {
                        let _ = reply.send(Some(bytes));
                    }
                });
            }
            Err(_) => crate::clipboard::READING.store(false, Ordering::Relaxed),
        }
    }

    /// A frame for a window not yet known: the app reads the pointer while it
    /// is still where the link saw it, even when the mouse has stopped.
    fn learn(&self) {
        let surface = self.hovered.surface();
        if surface != 0 && surface != self.hovered.learned.load(Ordering::Relaxed) {
            self.ctx.request_repaint_of(egui::ViewportId::ROOT);
        }
    }

    fn clear_parent(&mut self) {
        if let Some(parent) = self.parent.take() {
            parent.destroy();
        }
    }

    fn set_parent(&mut self, parent_window: &str, qh: &QueueHandle<Self>) {
        self.clear_parent();
        let Some(handle) = parent_handle(parent_window) else {
            if !parent_window.is_empty() {
                qk_core::to_stderr!("Quack Wayland: parent unavailable: unsupported or invalid handle");
            }
            return;
        };
        let Some(importer) = &self.importer else {
            qk_core::to_stderr!("Quack Wayland: parent unavailable: no zxdg_importer_v2");
            return;
        };
        if !self.surface.is_alive() {
            return;
        }
        // Only our imported proxy is owned here. The borrowed root wl_surface
        // already has winit's xdg_toplevel role; never destroy or reassign it.
        let parent = importer.import_toplevel(handle.into(), qh, ());
        parent.set_parent_of(&self.surface);
        self.parent = Some(parent);
        qk_core::to_stderr!("Quack Wayland: parent requested (xdg-foreign v2)");
    }

    fn drop_event(&self, event: DropIn) {
        if self.trace {
            qk_core::to_stderr!("Quack Wayland: {event:?}");
        }
        let _ = self.events.send(ServiceEvent::DropIn(event));
        self.ctx.request_repaint();
    }

    fn leave_incoming(&mut self) {
        self.incoming = None;
        for offer in self.offers.drain(..) {
            offer.proxy.destroy();
        }
        self.drop_event(DropIn::Leave);
    }

    fn pump_reads(&mut self) {
        let mut index = 0;
        while index < self.reads.len() {
            let result = self.reads[index].pipe.pump();
            if matches!(result, Ok(None)) {
                index += 1;
                continue;
            }
            let transfer = self.reads.remove(index);
            match result {
                Ok(Some(bytes)) => match drag::incoming_uris(bytes, &transfer.incoming.mime) {
                    Ok(uris) => {
                        transfer.incoming.offer.finish();
                        self.drop_event(DropIn::Drop {
                            pos: transfer.incoming.pos,
                            uris,
                            surface: transfer.incoming.surface,
                            own: transfer.incoming.own,
                        });
                    }
                    Err(error) => {
                        let _ = self.events.send(ServiceEvent::DropInFailed);
                        let _ = self.events.send(ServiceEvent::Notice(error.into()));
                        self.ctx.request_repaint();
                    }
                },
                Err(error) => {
                    qk_core::to_stderr!("Quack Wayland: receive failed: {error}");
                    let _ = self.events.send(ServiceEvent::DropInFailed);
                    let _ = self.events.send(ServiceEvent::Notice(
                        tr!("Could not receive the files", "Não foi possível receber os arquivos").into(),
                    ));
                    self.ctx.request_repaint();
                }
                Ok(None) => unreachable!(),
            }
            transfer.incoming.offer.destroy();
        }
    }

    fn ensure_device(&mut self, qh: &QueueHandle<Self>) {
        if self.device.is_none() {
            if let (Some(manager), Some(seat)) = (&self.manager, &self.seat) {
                self.device = Some(manager.get_data_device(seat, qh, ()));
            }
        }
    }

    fn drag_event(&self, dropped: bool) {
        let _ = self.events.send(ServiceEvent::DragOut { dropped });
        self.ctx.request_repaint();
        if self.trace {
            qk_core::to_stderr!("Quack Wayland: DragOut dropped={dropped}");
        }
    }

    fn finish_drag(&mut self, dropped: bool) {
        if let Some(outgoing) = self.outgoing.take() {
            outgoing.source.destroy();
            outgoing.surface.destroy();
            outgoing.buffer.destroy();
            self.drag_event(dropped);
        }
    }

    fn start_drag(
        &mut self,
        paths: Vec<PathBuf>,
        mut icon: DragIcon,
        qh: &QueueHandle<Self>,
    ) -> Result<(), &'static str> {
        let serial = self.click.value.swap(0, Ordering::Relaxed);
        let origin = self.pointer_surface.clone().filter(|surface| surface.is_alive());
        let Some(origin) = origin.filter(|_| serial != 0 && self.outgoing.is_none()) else {
            return Err("no live left-button grab or drag already active");
        };
        let (Some(manager), Some(device), Some(compositor), Some(shm)) =
            (&self.manager, &self.device, &self.compositor, &self.shm)
        else {
            return Err("missing data device or icon globals");
        };
        if paths.is_empty() || paths.len() > 65536 || paths.iter().any(|p| !p.is_absolute()) {
            return Err("empty, oversized or non-absolute path list");
        }
        let payloads: Vec<Arc<Vec<u8>>> = drag::MIME_TYPES
            .iter()
            .map(|m| Arc::new(drag::payload(&paths, m).unwrap()))
            .collect();
        if payloads.iter().any(|p| p.len() > 8 * 1024 * 1024) {
            return Err("payload too large");
        }
        if compositor.version() < 3 {
            return Err("compositor lacks buffer scaling");
        }
        let palette = qk_ui::theme::Palette::new(self.ctx.theme() == egui::Theme::Dark);
        drag::render_icon(&paths, &mut icon, &palette).ok_or("invalid icon")?;
        let mut file = tempfile::tempfile().map_err(|_| "icon storage")?;
        // Wayland ARGB8888 is native-endian premultiplied ARGB, not RGBA.
        let mut argb = Vec::with_capacity(icon.rgba.len());
        for pixel in icon.rgba.as_chunks::<4>().0 {
            argb.extend_from_slice(
                &u32::from_be_bytes([pixel[3], pixel[0], pixel[1], pixel[2]]).to_ne_bytes(),
            );
        }
        file.write_all(&argb).map_err(|_| "icon write")?;
        let size = (icon.w * icon.h * 4) as i32;
        let pool = shm.create_pool(file.as_fd(), size, qh, ());
        let buffer = pool.create_buffer(
            0,
            icon.w as i32,
            icon.h as i32,
            (icon.w * 4) as i32,
            wl_shm::Format::Argb8888,
            qh,
            (),
        );
        pool.destroy();
        let surface = compositor.create_surface(qh, ());
        let scale = icon.w.div_ceil(64) as i32;
        surface.set_buffer_scale(scale);
        let source = manager.create_data_source(qh, ());
        for mime in drag::MIME_TYPES {
            source.offer(mime.into());
        }
        source.set_actions(wl_data_device_manager::DndAction::Copy);
        device.start_drag(Some(&source), &origin, Some(&surface), serial);
        // Offset on v5+; older surfaces support the same offset via attach.
        let (x, y) = (-icon.hotspot.0, -icon.hotspot.1);
        if surface.version() >= 5 {
            surface.offset(x, y);
            surface.attach(Some(&buffer), 0, 0);
        } else {
            surface.attach(Some(&buffer), x, y);
        }
        surface.damage(0, 0, 64, 64);
        surface.commit();
        self.outgoing = Some(Outgoing {
            source,
            origin: origin.clone(),
            surface,
            buffer,
            payloads,
            grabbed: false,
        });
        if self.trace {
            qk_core::to_stderr!(
                "Quack Wayland: StartDrag serial={serial} count={} icon={}x{} copy-only",
                paths.len(),
                icon.w,
                icon.h
            );
        }
        Ok(())
    }

    fn release_pointer(&mut self) {
        self.click.leave();
        self.finish_drag(false);
        if let Some(pointer) = self.pointer.take() {
            pointer.release();
        }
    }

    fn cleanup(&mut self) {
        self.clear_parent();
        if let Some(importer) = self.importer.take() {
            importer.destroy();
        }
        self.release_pointer();
        if let Some(keyboard) = self.keyboard.take() {
            keyboard.release();
        }
        if let Some((source, _)) = self.clip_source.take() {
            source.destroy();
        }
        if let Some(offer) = self.selection.take() {
            offer.proxy.destroy();
        }
        self.writes.clear();
        self.leave_incoming();
        for transfer in self.reads.drain(..) {
            transfer.incoming.offer.destroy();
        }
        if let Some(device) = self.device.take() {
            device.release();
        }
        if let Some(seat) = self.seat.take() {
            seat.release();
        }
        if let Some(activation) = self.activation.take() {
            activation.destroy();
        }
        // wl_registry/compositor/shm/manager have no wire destructor. The guest
        // backend destroys only our local proxies when its final clone drops.
    }
}

impl Dispatch<wl_registry::WlRegistry, ()> for State {
    fn event(
        s: &mut Self,
        registry: &wl_registry::WlRegistry,
        event: wl_registry::Event,
        _: &(),
        _: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        match event {
            wl_registry::Event::Global {
                name,
                interface,
                version,
            } => {
                let bound = match interface.as_str() {
                    "wl_seat" if s.seat.is_none() && version >= 5 => {
                        s.seat = Some(registry.bind(name, version.min(9), qh, ()));
                        s.seat_global = Some(name);
                        true
                    }
                    "wl_data_device_manager" if s.manager.is_none() && version >= 3 => {
                        s.manager = Some(registry.bind(name, 3, qh, ()));
                        true
                    }
                    "wl_compositor" if s.compositor.is_none() => {
                        s.compositor = Some(registry.bind(name, version.min(6), qh, ()));
                        true
                    }
                    "wl_shm" if s.shm.is_none() => {
                        s.shm = Some(registry.bind(name, 1, qh, ()));
                        true
                    }
                    "zxdg_importer_v2" if s.importer.is_none() => {
                        s.importer = Some(registry.bind(name, 1, qh, ()));
                        s.importer_global = Some(name);
                        true
                    }
                    "xdg_activation_v1" if s.activation.is_none() => {
                        s.activation = Some(registry.bind(name, 1, qh, ()));
                        true
                    }
                    _ => false,
                };
                if bound {
                    qk_core::to_stderr!("Quack Wayland: bound {interface} (advertised v{version})");
                }
            }
            wl_registry::Event::GlobalRemove { name } if s.importer_global == Some(name) => {
                s.clear_parent();
                if let Some(importer) = s.importer.take() {
                    importer.destroy();
                }
                s.importer_global = None;
            }
            wl_registry::Event::GlobalRemove { name } if s.seat_global == Some(name) => {
                s.release_pointer();
                if let Some(keyboard) = s.keyboard.take() {
                    keyboard.release();
                }
                if let Some((source, _)) = s.clip_source.take() {
                    source.destroy();
                }
                if let Some(selection) = s.selection.take() {
                    selection.proxy.destroy();
                }
                s.hovered.clip.store(0, Ordering::Relaxed);
                s.input_serial = 0;
                s.leave_incoming();
                for transfer in s.reads.drain(..) {
                    transfer.incoming.offer.destroy();
                }
                let _ = s.events.send(ServiceEvent::DropInFailed);
                if let Some(device) = s.device.take() {
                    device.release();
                }
                if let Some(seat) = s.seat.take() {
                    seat.release();
                }
                s.seat_global = None;
            }
            _ => {}
        }
    }
}

impl Dispatch<wl_seat::WlSeat, ()> for State {
    fn event(
        s: &mut Self,
        seat: &wl_seat::WlSeat,
        event: wl_seat::Event,
        _: &(),
        _: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        if let wl_seat::Event::Capabilities {
            capabilities: WEnum::Value(capabilities),
        } = event
        {
            if capabilities.contains(wl_seat::Capability::Pointer) {
                if s.pointer.is_none() {
                    s.pointer = Some(seat.get_pointer(qh, ()));
                }
            } else {
                s.release_pointer();
            }
            if capabilities.contains(wl_seat::Capability::Keyboard) {
                if s.keyboard.is_none() {
                    s.keyboard = Some(seat.get_keyboard(qh, ()));
                }
            } else if let Some(keyboard) = s.keyboard.take() {
                keyboard.release();
            }
        }
    }
}

impl Dispatch<wl_pointer::WlPointer, ()> for State {
    fn event(
        s: &mut Self,
        _: &wl_pointer::WlPointer,
        event: wl_pointer::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            wl_pointer::Event::Enter { surface, surface_x, surface_y, .. } => {
                // Not the drag icon (it takes no input, but never start a drag from it).
                let icon = s.outgoing.as_ref().is_some_and(|o| o.surface.id() == surface.id());
                s.click.enter(!icon);
                s.hovered.set(if icon { 0 } else { surface.id().protocol_id() }, surface_x, surface_y);
                s.pointer_surface = (!icon).then_some(surface);
                s.learn();
            }
            wl_pointer::Event::Motion { surface_x, surface_y, .. } => {
                s.hovered.set(s.hovered.surface(), surface_x, surface_y);
                s.learn();
            }
            wl_pointer::Event::Leave { surface, .. } => {
                // A late Leave of the window before must not drop the one entered since.
                if s.pointer_surface.as_ref().is_some_and(|p| p.id() == surface.id()) {
                    s.click.leave();
                    s.hovered.set(0, 0.0, 0.0);
                    s.pointer_surface = None;
                    if let Some(outgoing) = &mut s.outgoing {
                        outgoing.grabbed = true;
                    }
                }
            }
            wl_pointer::Event::Button {
                serial,
                button,
                state: WEnum::Value(state),
                ..
            } => {
                s.input_serial = serial;
                s.click
                    .button(serial, button, state == wl_pointer::ButtonState::Pressed);
                // If the server already processed release before start_drag,
                // it silently ignores the stale serial. Do not strand a source
                // forever when the queued release reaches our event queue.
                if button == 272
                    && state == wl_pointer::ButtonState::Released
                    && s.outgoing.as_ref().is_some_and(|o| !o.grabbed)
                {
                    s.finish_drag(false);
                }
                if s.trace {
                    qk_core::to_stderr!(
                        "Quack Wayland: button serial={serial} held={} over_surface={}",
                        s.click.value.load(Ordering::Relaxed),
                        s.click.over_surface
                    );
                }
            }
            _ => {}
        }
    }
}

impl Dispatch<wl_callback::WlCallback, ()> for State {
    fn event(
        s: &mut Self,
        _: &wl_callback::WlCallback,
        _: wl_callback::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        s.globals_done = true;
    }
}

wayland_client::delegate_noop!(State: ignore wl_compositor::WlCompositor);
wayland_client::delegate_noop!(State: ignore wl_shm::WlShm);
wayland_client::delegate_noop!(State: ignore wl_data_device_manager::WlDataDeviceManager);
wayland_client::delegate_noop!(State: ignore xdg_activation_v1::XdgActivationV1);

impl Dispatch<zxdg_imported_v2::ZxdgImportedV2, ()> for State {
    fn event(
        s: &mut Self,
        imported: &zxdg_imported_v2::ZxdgImportedV2,
        event: zxdg_imported_v2::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let zxdg_imported_v2::Event::Destroyed = event {
            if s.parent.as_ref() == Some(imported) {
                s.clear_parent();
                qk_core::to_stderr!("Quack Wayland: parent destroyed; continuing without parent");
            }
        }
    }
}
wayland_client::delegate_noop!(State: ignore zxdg_importer_v2::ZxdgImporterV2);

fn parent_handle(parent_window: &str) -> Option<&str> {
    let handle = parent_window.strip_prefix("wayland:")?;
    // Opaque compositor handles are not paths. Reject malformed/oversized wire
    // strings before marshaling onto the connection shared with winit.
    valid_activation_token(handle).then_some(handle)
}

fn valid_activation_token(token: &str) -> bool {
    // Bound peer input before serializing onto winit's shared connection.
    !token.is_empty() && token.len() <= 4096 && !token.contains('\0')
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn portal_parent_accepts_only_bounded_nonempty_wayland_handles() {
        assert_eq!(parent_handle("wayland:opaque-ç-123"), Some("opaque-ç-123"));
        for invalid in ["", "wayland:", "x11:123", "WAYLAND:123", "wayland:bad\0handle"] {
            assert_eq!(parent_handle(invalid), None);
        }
        assert!(parent_handle(&format!("wayland:{}", "a".repeat(4096))).is_some());
        assert!(parent_handle(&format!("wayland:{}", "a".repeat(4097))).is_none());
    }

    #[test]
    fn invalid_tokens_cannot_break_the_shared_wayland_connection() {
        assert!(valid_activation_token("opaque-compositor-token"));
        assert!(!valid_activation_token(""));
        assert!(!valid_activation_token("bad\0token"));
        assert!(valid_activation_token(&"a".repeat(4096)));
        assert!(!valid_activation_token(&"a".repeat(4097)));
        assert!(!valid_activation_token(&"a".repeat(65536)));
    }

    #[test]
    fn null_handles_never_start_a_foreign_backend() {
        let (tx, _) = mpsc::channel();
        assert!(
            // SAFETY: null handles are rejected before any pointer is dereferenced.
            unsafe {
                WlLink::connect(
                    std::ptr::null_mut(),
                    std::ptr::null_mut(),
                    tx,
                    egui::Context::default(),
                )
            }
            .is_none()
        );
    }

    #[test]
    fn drag_serial_requires_a_left_press_on_our_surface_and_expires_on_release() {
        let mut click = ClickSerial::default();
        click.button(1, 272, true);
        assert_eq!(click.value.load(Ordering::Relaxed), 0);
        click.enter(true);
        click.button(2, 273, true);
        assert_eq!(click.value.load(Ordering::Relaxed), 0);
        click.button(3, 272, true);
        assert_eq!(click.value.load(Ordering::Relaxed), 3);
        // A right-button release must not invalidate a held left button.
        click.button(4, 273, false);
        assert_eq!(click.value.load(Ordering::Relaxed), 3);
        click.button(5, 272, false);
        assert_eq!(click.value.load(Ordering::Relaxed), 0);
        click.button(6, 272, true);
        click.leave();
        assert_eq!(click.value.load(Ordering::Relaxed), 0);
        click.enter(false);
        click.button(7, 272, true);
        assert_eq!(click.value.load(Ordering::Relaxed), 0);
    }
}

impl Dispatch<wl_data_source::WlDataSource, ()> for State {
    fn event(
        s: &mut Self,
        source: &wl_data_source::WlDataSource,
        event: wl_data_source::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if s.clip_source.as_ref().is_some_and(|(held, _)| held == source) {
            match event {
                wl_data_source::Event::Send { mime_type, fd } => {
                    let bytes = s.clip_source.as_ref().and_then(|(_, items)| {
                        items.iter().find(|(mime, _)| *mime == mime_type).map(|(_, bytes)| bytes.clone())
                    });
                    if let Some(bytes) = bytes.filter(|_| s.writes.len() < 16) {
                        if let Ok(write) = drag::WritePipe::new(fd, bytes) {
                            s.writes.push(write);
                        }
                    }
                }
                wl_data_source::Event::Cancelled => {
                    if let Some((source, _)) = s.clip_source.take() {
                        source.destroy();
                    }
                    s.hovered.clip.fetch_and(!2, Ordering::Relaxed);
                }
                _ => {}
            }
            return;
        }
        if !s.outgoing.as_ref().is_some_and(|o| o.source == *source) {
            return;
        }
        match event {
            wl_data_source::Event::Send { mime_type, fd } => {
                if let Some(index) = drag::MIME_TYPES.iter().position(|m| *m == mime_type) {
                    if s.writes.len() < 16 {
                        let bytes = s.outgoing.as_ref().unwrap().payloads[index].clone();
                        if let Ok(write) = drag::WritePipe::new(fd, bytes) {
                            s.writes.push(write);
                        }
                        if s.trace {
                            qk_core::to_stderr!("Quack Wayland: Send {mime_type}");
                        }
                    }
                }
            }
            wl_data_source::Event::Cancelled => s.finish_drag(false),
            wl_data_source::Event::DndFinished => s.finish_drag(true),
            _ => {}
        }
    }
}

impl Dispatch<wl_data_device::WlDataDevice, ()> for State {
    fn event(
        s: &mut Self,
        _: &wl_data_device::WlDataDevice,
        event: wl_data_device::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            wl_data_device::Event::DataOffer { id } => {
                if s.offers.len() < 64 {
                    s.offers.push(Offer {
                        proxy: id,
                        mimes: Vec::new(),
                    });
                } else {
                    id.destroy();
                }
            }
            wl_data_device::Event::Enter {
                serial,
                surface,
                x,
                y,
                id,
                ..
            } => {
                s.incoming = None;
                if let Some(offer) = id {
                    let mime = s.offers.iter().find(|o| o.proxy == offer).and_then(|o| {
                        drag::MIME_TYPES[..2]
                            .iter()
                            .find(|mime| o.mimes.iter().any(|m| m == **mime))
                            .copied()
                    });
                    // Any Quack window takes a drop; the window a drag of Quack's own
                    // started from handles it in the app instead.
                    let own_origin = s.outgoing.as_ref().is_some_and(|o| o.origin.id() == surface.id());
                    if !own_origin && s.reads.is_empty() {
                        if let Some(mime) = mime {
                            offer.accept(serial, Some(mime.into()));
                    let preferred = wl_data_device_manager::DndAction::Copy;
                    offer.set_actions(preferred, preferred);
                            let pos = egui::pos2(x as f32, y as f32) / s.ctx.zoom_factor();
                            let surface = surface.id().protocol_id();
                            s.incoming = Some(Incoming {
                                offer,
                                mime: mime.into(),
                                pos,
                                surface,
                                own: s.outgoing.is_some(),
                            });
                            s.drop_event(DropIn::Enter { pos, surface });
                            return;
                        }
                    }
                    offer.accept(serial, None);
                }
            }
            wl_data_device::Event::Motion { x, y, .. } => {
                let pos = egui::pos2(x as f32, y as f32) / s.ctx.zoom_factor();
                if let Some(incoming) = &mut s.incoming {
                    incoming.pos = pos;
                    let preferred = wl_data_device_manager::DndAction::Copy;
                    incoming.offer.set_actions(preferred, preferred);
                    let surface = incoming.surface;
                    s.drop_event(DropIn::Motion { pos, surface });
                }
            }
            wl_data_device::Event::Drop => {
                if let Some(incoming) = s.incoming.take() {
                    let result =
                        std::os::unix::net::UnixStream::pair().and_then(|(read, write)| {
                            let pipe = drag::ReadPipe::new(read)?;
                            incoming.offer.receive(incoming.mime.clone(), write.as_fd());
                            Ok(pipe)
                        });
                    s.offers.retain(|o| o.proxy != incoming.offer);
                    match result {
                        Ok(pipe) => {
                            let _ = s
                                .events
                                .send(ServiceEvent::DropInRead { pos: incoming.pos, surface: incoming.surface });
                            s.ctx.request_repaint();
                            s.reads.push(Transfer { incoming, pipe });
                        }
                        Err(error) => {
                            qk_core::to_stderr!("Quack Wayland: receive pipe failed: {error}");
                            incoming.offer.destroy();
                        }
                    }
                }
                s.drop_event(DropIn::Leave);
            }
            wl_data_device::Event::Selection { id } => {
                if let Some(old) = s.selection.take() {
                    old.proxy.destroy();
                }
                let mut has_files = false;
                let mut cut = 0;
                if let Some(offer) = id {
                    match s.offers.iter().position(|o| o.proxy == offer) {
                        Some(index) => {
                            let chosen = s.offers.remove(index);
                            if chosen.mimes.iter().any(|m| m == crate::clipboard::CUT_MARK) {
                                cut = 8;
                            }
                            has_files = chosen.mimes.iter().any(|m| m == "text/uri-list" || m == "x-special/gnome-copied-files");
                            s.selection = Some(chosen);
                        }
                        None => offer.destroy(),
                    }
                }
                let own = if s.clip_source.is_some() { 2 } else { 0 };
                let files = if has_files { 4 } else { 0 };
                s.hovered.clip.store(1 | own | files | cut, Ordering::Relaxed);
                s.hovered.clip_gen.fetch_add(1, Ordering::Relaxed);
            }
            wl_data_device::Event::Leave => s.leave_incoming(),
            _ => {}
        }
    }
    wayland_client::event_created_child!(State, wl_data_device::WlDataDevice, [0 => (wl_data_offer::WlDataOffer, ())]);
}

impl Dispatch<wl_data_offer::WlDataOffer, ()> for State {
    fn event(
        s: &mut Self,
        proxy: &wl_data_offer::WlDataOffer,
        event: wl_data_offer::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let wl_data_offer::Event::Offer { mime_type } = event {
            if let Some(offer) = s.offers.iter_mut().find(|o| o.proxy == *proxy) {
                if drag::kept(&mime_type)
                    && !offer.mimes.contains(&mime_type)
                {
                    offer.mimes.push(mime_type);
                }
            }
        }
    }
}
impl Dispatch<wl_keyboard::WlKeyboard, ()> for State {
    fn event(
        s: &mut Self,
        _: &wl_keyboard::WlKeyboard,
        event: wl_keyboard::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        // The keymap's descriptor closes as the event drops.
        match event {
            wl_keyboard::Event::Enter { serial, .. } | wl_keyboard::Event::Key { serial, .. } => s.input_serial = serial,
            _ => {}
        }
    }
}

wayland_client::delegate_noop!(State: ignore wl_surface::WlSurface);
wayland_client::delegate_noop!(State: ignore wl_shm_pool::WlShmPool);
wayland_client::delegate_noop!(State: ignore wl_buffer::WlBuffer);
