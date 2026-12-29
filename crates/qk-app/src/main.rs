//! Quack — a Finder-like file manager for Linux.

#[macro_use]
extern crate qk_core;

mod actions;
mod app;
mod apps;
mod network;
mod bus;
mod clipboard;
mod content;
mod debug;
mod folder_watch;
mod focus;
mod git_status;
mod journal;
mod notify;
mod portal;
mod picker;
mod preview_details;
mod preview_load;
mod preview_worker;
mod selection;
mod service;
mod suggest;
mod system_theme;
mod trash_place;
mod udisks;
mod wl;

const USAGE: &str = "\
Usage: quack [FOLDER | FILE | URI]...

Opens each folder in a tab; a file opens its folder with it selected.
If Quack is already running, that window takes them.

  -h, --help     this text
  -V, --version  the version";

fn main() -> eframe::Result {
    // Before anything else: neither needs a display.
    match std::env::args_os().nth(1).as_deref().and_then(std::ffi::OsStr::to_str) {
        Some("-h" | "--help") => { println!("{USAGE}"); return Ok(()) }
        Some("-V" | "--version") => { println!("quack {}", env!("CARGO_PKG_VERSION")); return Ok(()) }
        Some(qk_media::sandbox::WORKER_ARG) => preview_worker::main(),
        _ => {}
    }
    // Previews open files in confined copies of this program, whichever is running.
    qk_media::sandbox::enable("/proc/self/exe");
    // rg runs this binary on each PDF of a search inside files.
    if std::env::var_os("QUACK_RG_PRE").is_some() {
        let file = std::env::args_os().nth(1).unwrap_or_default();
        std::process::exit(content::run_pre(std::path::Path::new(&file)));
    }
    qk_core::log::install_panic_hook();
    // The system's language, until the config says another.
    qk_core::lang::use_language(qk_core::Language::Auto);
    // These isolated modes must precede FileManager1, config, media and UI startup.
    match std::env::args_os().nth(1).as_deref() {
        Some(mode) if mode == "--portal" => return portal::main()
            .map_err(eframe::Error::AppCreation),
        Some(mode) if mode == "--pick" => {
            picker::main_stdio().map_err(|error| eframe::Error::AppCreation(Box::new(error)))?;
            // The answer is already flushed. exit() handlers can abort while a media
            // worker is still opening a CUDA decoder, and the portal then drops the answer.
            // SAFETY: _exit only ends the process; nothing after this needs to run.
            unsafe { libc::_exit(0) }
        },
        _ => {},
    }
    #[cfg(feature = "test-hooks")]
    if let Some(path) = std::env::var_os("QUACK_PICK_REQUEST") {
        return picker::from_hook(path);
    }
    let cwd = std::env::current_dir().unwrap_or_else(|_| qk_core::home());
    let mut launch = qk_core::launch::parse_args(std::env::args_os().skip(1), &cwd);
    let token = std::env::var("XDG_ACTIVATION_TOKEN").unwrap_or_default();
    // A token is single-use; never pass it to subsequently opened applications.
    std::env::remove_var("XDG_ACTIVATION_TOKEN");
    let mut bus = match bus::start(&launch, token.clone())
        .map_err(|error| eframe::Error::AppCreation(Box::new(error)))? {
        bus::Outcome::Forwarded => return Ok(()),
        bus::Outcome::Primary(bus) => Some(bus),
        bus::Outcome::Unavailable => None,
    };
    let initial = bus.as_mut().and_then(bus::Bus::take_initial);
    let properties = initial.as_ref().is_some_and(|request| request.properties);
    let activation_token = initial.as_ref().and_then(|request| request.token.clone())
        .or_else(|| (!token.is_empty()).then_some(token));
    if let Some(request) = initial { launch.targets = request.targets; }
    let attachment = bus.as_ref().map(bus::Bus::attachment);

    warm_media();

    let mut startup = service::Startup::load(launch);
    startup.properties = properties;
    startup.activation_token = activation_token;

    let (shutdown_tx, shutdown_rx) = std::sync::mpsc::channel();
    let result = eframe::run_native(
        "Quack",
        window_options("Quack", "quack", [1120.0, 720.0]),
        Box::new(move |cc| Ok(Box::new(app::QuackApp::new(cc, startup, shutdown_tx, attachment)))),
    );
    drop(bus);
    finish(shutdown_rx);
    result
}

/// What previews need ready, away from the first frames.
pub(crate) fn warm_media() {
    std::thread::spawn(|| {
        if qk_media::sandbox::available() {
            // Fonts and GStreamer load in the process that opens each file.
            qk_media::sandbox::refresh_plugins();
        } else {
            qk_media::warm_up_fonts();
            let _ = qk_media::warm_up();
        }
        qk_media::sandbox::clear_leftovers();
    });
}

/// Quack's own frameless window. QUACK_WINDOW=1440x900 lets the headless
/// harness render a larger frame than `size`.
pub(crate) fn window_options(title: &str, app_id: &str, size: [f32; 2]) -> eframe::NativeOptions {
    #[cfg(feature = "test-hooks")]
    let inner = std::env::var("QUACK_WINDOW")
        .ok()
        .and_then(|raw| {
            let (w, h) = raw.split_once('x')?;
            let w = w.parse::<f32>().ok()?;
            let h = h.parse::<f32>().ok()?;
            (w.is_finite() && h.is_finite() && w >= 100.0 && h >= 100.0).then_some([w, h])
        })
        .unwrap_or(size);
    #[cfg(not(feature = "test-hooks"))]
    let inner = size;
    eframe::NativeOptions {
        renderer: eframe::Renderer::Glow,
        viewport: egui::ViewportBuilder::default()
            .with_inner_size(inner)
            .with_min_inner_size([720.0, 440.0])
            .with_decorations(false)
            .with_transparent(false)
            .with_title(title)
            .with_app_id(app_id),
        ..Default::default()
    }
}

/// After the event loop: the indexer and the operations join here, on the
/// main thread, then the media pipelines get a moment to tear down.
pub(crate) fn finish(shutdown: std::sync::mpsc::Receiver<service::Shutdown>) {
    let mut sizes = Vec::new();
    let mut thumbs = Vec::new();
    for work in shutdown.try_iter() {
        match work {
            service::Shutdown::Indexer(indexer) => indexer.stop(),
            service::Shutdown::Operations(worker) => { let _ = worker.join(); }
            service::Shutdown::FolderSizes(worker) => sizes.push(worker),
            service::Shutdown::Thumbnailer(worker) => thumbs.push(worker),
        }
    }
    for worker in thumbs { worker.shutdown(); }
    for worker in sizes { worker.finish(); }
    qk_media::wait_for_teardowns(std::time::Duration::from_millis(500));
}
