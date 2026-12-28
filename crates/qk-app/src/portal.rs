//! FileChooser backend. D-Bus dispatch stays async; child IO lives on workers.

pub mod pick;

use std::collections::{HashMap, HashSet};
use std::ffi::{OsStr, OsString};
use std::io;
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::path::{Path, PathBuf};
use std::sync::{atomic::{AtomicBool, Ordering}, Arc, Mutex};
use std::time::{Duration, Instant};

use qk_core::picker::{Choice, Filter, Pattern, PickMode, PickRequest, PickResult};
use zbus::zvariant::{OwnedObjectPath, OwnedValue, Value};

type Options = HashMap<String, OwnedValue>;
type Reply = (u32, Options);
type WireFilter = (String, Vec<(u32, String)>);
type WireChoice = (String, String, Vec<(String, String)>, String);

const NAME: &str = "org.freedesktop.impl.portal.desktop.quack";
const PATH: &str = "/org/freedesktop/portal/desktop";
const IDLE: Duration = Duration::from_secs(300);

fn invalid(message: &str) -> io::Error { io::Error::other(message) }

fn option<T>(options: &mut Options, name: &str) -> io::Result<Option<T>>
where T: TryFrom<OwnedValue>, T::Error: std::fmt::Display {
    options.remove(name).map(|value| value.try_into().map_err(|e| io::Error::other(format!("{name}: {e}")))).transpose()
}

fn raw_path(mut bytes: Vec<u8>) -> io::Result<Vec<u8>> {
    if bytes.last() == Some(&0) { bytes.pop(); }
    if bytes.contains(&0) { return Err(invalid("Embedded NUL in path")); }
    Ok(bytes)
}

fn filter((name, patterns): WireFilter) -> io::Result<Filter> {
    let patterns = patterns.into_iter().map(|(kind, value)| match kind {
        0 => Ok(Pattern::Glob(value)),
        1 => Ok(Pattern::Mime(value)),
        _ => Err(invalid("Unknown filter pattern kind")),
    }).collect::<io::Result<_>>()?;
    Ok(Filter { name, patterns })
}

fn wire_filter(filter: &Filter) -> WireFilter {
    (filter.name.clone(), filter.patterns.iter().map(|p| match p {
        Pattern::Glob(s) => (0, s.clone()), Pattern::Mime(s) => (1, s.clone()),
    }).collect())
}

fn request(mode: PickMode, title: String, parent_window: String, mut options: Options) -> io::Result<PickRequest> {
    let mut filters = option::<Vec<WireFilter>>(&mut options, "filters")?.unwrap_or_default()
        .into_iter().map(filter).collect::<io::Result<Vec<_>>>()?;
    let current_filter = option::<WireFilter>(&mut options, "current_filter")?.map(filter).transpose()?.map(|current| {
        // The spec permits a current filter that is absent from the filter list.
        filters.iter().position(|f| *f == current).unwrap_or_else(|| { filters.push(current); filters.len() - 1 })
    });
    let choices = option::<Vec<WireChoice>>(&mut options, "choices")?.unwrap_or_default().into_iter()
        .map(|(id, label, options, default)| Choice { id, label, options, default }).collect();
    // PickRequest has no modal field; parenting is implemented in stage C5.
    let _modal = option::<bool>(&mut options, "modal")?;
    let current_folder = option::<Vec<u8>>(&mut options, "current_folder")?.map(raw_path).transpose()?;
    let current_file = option::<Vec<u8>>(&mut options, "current_file")?.map(raw_path).transpose()?;
    let files = option::<Vec<Vec<u8>>>(&mut options, "files")?.unwrap_or_default().into_iter()
        .map(raw_path).collect::<io::Result<Vec<_>>>()?;
    if files.iter().any(|name| name.is_empty() || name.contains(&b'/') || name == b"." || name == b"..") {
        return Err(invalid("SaveFiles requires plain file names"));
    }
    Ok(PickRequest {
        mode, title, parent_window, filters, current_filter, choices, files,
        accept_label: option(&mut options, "accept_label")?,
        multiple: mode == PickMode::Open && option::<bool>(&mut options, "multiple")?.unwrap_or(false),
        directory: mode == PickMode::SaveFiles || option::<bool>(&mut options, "directory")?.unwrap_or(false),
        current_name: option(&mut options, "current_name")?, current_folder, current_file,
    })
}

fn value(value: impl Into<Value<'static>>) -> OwnedValue {
    value.into().try_into().expect("owned, fd-free portal value")
}

fn unique_path(folder: &Path, name: &OsStr, used: &HashSet<PathBuf>, cancelled: &impl Fn() -> bool) -> io::Result<PathBuf> {
    let original = Path::new(name);
    for n in 0..10_000 {
        if cancelled() { return Err(invalid("Request cancelled")); }
        let mut name = name.to_os_string();
        if n > 0 {
            name = original.file_stem().unwrap_or(name.as_os_str()).to_os_string();
            name.push(format!(" ({n})"));
            if let Some(ext) = original.extension() { name.push("."); name.push(ext); }
        }
        let path = folder.join(name);
        if used.contains(&path) { continue; }
        match path.symlink_metadata() {
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(path),
            Err(error) => return Err(error),
            Ok(_) => {},
        }
    }
    Err(invalid("No unique SaveFiles name available"))
}

fn results(request: &PickRequest, picked: PickResult, cancelled: impl Fn() -> bool) -> io::Result<Reply> {
    if picked.response != 0 { return Ok((if picked.response == 1 { 1 } else { 2 }, Options::new())); }
    let mut paths = picked.paths.into_iter().map(|bytes| {
        if bytes.contains(&0) || !bytes.starts_with(b"/") { return Err(invalid("Picker returned a non-absolute path")); }
        Ok(PathBuf::from(OsString::from_vec(bytes)))
    }).collect::<io::Result<Vec<_>>>()?;
    if paths.is_empty() || ((!request.multiple || request.mode != PickMode::Open) && paths.len() != 1) {
        return Err(invalid("Picker returned an invalid path count"));
    }
    if request.mode == PickMode::SaveFiles {
        let folder = paths.remove(0);
        if !folder.is_dir() { return Err(invalid("SaveFiles selection is not a directory")); }
        let mut used = HashSet::new();
        for name in &request.files {
            let path = unique_path(&folder, OsStr::from_bytes(name), &used, &cancelled)?;
            used.insert(path.clone());
            paths.push(path);
        }
    }
    let uris: Vec<_> = paths.iter().map(|path| qk_core::paths::path_to_uri(path)).collect();
    let mut results = Options::from([("uris".into(), value(uris))]);
    if request.mode != PickMode::SaveFiles {
        results.insert("choices".into(), value(picked.choices));
        if let Some(index) = picked.filter {
            let selected = request.filters.get(index).ok_or_else(|| invalid("Picker returned an invalid filter"))?;
            results.insert("current_filter".into(), value(wire_filter(selected)));
        }
    }
    if request.mode == PickMode::Open { results.insert("writable".into(), false.into()); }
    Ok((0, results))
}

struct Activity { active: usize, last: Instant, closing: bool }
struct State { activity: Mutex<Activity>, stop: AtomicBool }
struct Active(Arc<State>);
impl Drop for Active {
    fn drop(&mut self) {
        let mut activity = self.0.activity.lock().unwrap_or_else(|e| e.into_inner());
        activity.active -= 1;
        activity.last = Instant::now();
    }
}

impl State {
    fn begin(self: &Arc<Self>) -> Option<Active> {
        let mut activity = self.activity.lock().unwrap_or_else(|e| e.into_inner());
        // Bound concurrent OS children; never queue requests past idle shutdown.
        if activity.closing || activity.active >= 32 { return None; }
        activity.active += 1;
        activity.last = Instant::now();
        Some(Active(self.clone()))
    }

    fn expired(&self, idle: Duration) -> bool {
        let mut activity = self.activity.lock().unwrap_or_else(|e| e.into_inner());
        if activity.active == 0 && activity.last.elapsed() >= idle { activity.closing = true; }
        activity.closing
    }
}

struct Request(Arc<AtomicBool>);
#[zbus::interface(name = "org.freedesktop.impl.portal.Request")]
impl Request {
    fn close(&self) { self.0.store(true, Ordering::Relaxed); }
}

struct FileChooser(Arc<State>);

impl FileChooser {
    async fn choose(&self, conn: &zbus::Connection, handle: OwnedObjectPath, prepare: impl FnOnce() -> io::Result<PickRequest>) -> Reply {
        let Some(_active) = self.0.begin() else { return (2, Options::new()); };
        let request = match prepare() { Ok(request) => request, Err(error) => {
            qk_core::to_stderr!("Quack portal: {error}"); return (2, Options::new());
        }};
        let cancel = Arc::new(AtomicBool::new(false));
        match conn.object_server().at(handle.clone(), Request(cancel.clone())).await {
            Ok(true) => {},
            // In particular, never remove or cancel another request on duplicate handles.
            _ => return (2, Options::new()),
        }
        let (tx, rx) = async_channel::bounded(1);
        let state = self.0.clone();
        let cancelled = cancel.clone();
        let worker = std::thread::Builder::new().name("qk-portal-pick".into()).spawn(move || {
            let reply = pick::run(&request, &cancelled, &state.stop).and_then(|picked| results(&request, picked, || cancelled.load(Ordering::Relaxed) || state.stop.load(Ordering::Relaxed)));
            let _ = tx.send_blocking(reply);
        });
        let reply = if worker.is_ok() { rx.recv().await.ok() } else { None };
        let _ = conn.object_server().remove::<Request, _>(handle).await;
        if cancel.load(Ordering::Relaxed) { return (1, Options::new()); }
        match reply {
            Some(Ok(reply)) => reply,
            Some(Err(error)) => { qk_core::to_stderr!("Quack portal: {error}"); (2, Options::new()) },
            None => (2, Options::new()),
        }
    }
}

#[zbus::interface(name = "org.freedesktop.impl.portal.FileChooser")]
impl FileChooser {
    #[allow(clippy::too_many_arguments)]
    #[zbus(out_args("response", "results"))]
    async fn open_file(&self, handle: OwnedObjectPath, app_id: String, parent_window: String, title: String,
        options: Options, #[zbus(connection)] conn: &zbus::Connection) -> (u32, Options) {
        let _ = app_id;
        self.choose(conn, handle, move || request(PickMode::Open, title, parent_window, options)).await
    }

    #[allow(clippy::too_many_arguments)]
    #[zbus(out_args("response", "results"))]
    async fn save_file(&self, handle: OwnedObjectPath, app_id: String, parent_window: String, title: String,
        options: Options, #[zbus(connection)] conn: &zbus::Connection) -> (u32, Options) {
        let _ = app_id;
        self.choose(conn, handle, move || request(PickMode::Save, title, parent_window, options)).await
    }

    #[allow(clippy::too_many_arguments)]
    #[zbus(out_args("response", "results"))]
    async fn save_files(&self, handle: OwnedObjectPath, app_id: String, parent_window: String, title: String,
        options: Options, #[zbus(connection)] conn: &zbus::Connection) -> (u32, Options) {
        let _ = app_id;
        self.choose(conn, handle, move || request(PickMode::SaveFiles, title, parent_window, options)).await
    }
}

pub fn main() -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    std::thread::Builder::new().name("qk-portal-bus".into()).spawn(run)?.join()
        .unwrap_or_else(|_| Err("Portal bus thread panicked".into()))
}

fn run() -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    let state = Arc::new(State { activity: Mutex::new(Activity { active: 0, last: Instant::now(), closing: false }),
        stop: AtomicBool::new(false) });
    let conn = zbus::blocking::connection::Builder::session()?.serve_at(PATH, FileChooser(state.clone()))?.build()?;
    // Never replace an existing backend or queue a second portal process.
    match conn.request_name_with_flags(NAME, zbus::fdo::RequestNameFlags::DoNotQueue.into())? {
        zbus::fdo::RequestNameReply::PrimaryOwner | zbus::fdo::RequestNameReply::AlreadyOwner => {},
        _ => return Err("Another Quack portal already owns the bus name".into()),
    }
    // Test hook: shorten the same idle state machine without a five-minute test.
    #[cfg(feature = "test-hooks")]
    let idle = std::env::var("QUACK_PORTAL_IDLE_MS").ok().and_then(|s| s.parse::<u64>().ok())
        .map(Duration::from_millis).unwrap_or(IDLE);
    #[cfg(not(feature = "test-hooks"))]
    let idle = IDLE;
    while !conn.inner().is_closed() && !state.expired(idle) {
        std::thread::sleep(Duration::from_millis(50));
    }
    state.stop.store(true, Ordering::Relaxed);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn options_preserve_bytes_filters_choices_and_parent() {
        let txt: WireFilter = ("Text".into(), vec![(0, "*.txt".into()), (1, "text/plain".into())]);
        let image: WireFilter = ("Image".into(), vec![(1, "image/png".into())]);
        let options = Options::from([
            ("filters".into(), value(vec![txt.clone(), image.clone()])),
            ("current_filter".into(), value(image.clone())),
            ("choices".into(), value(vec![("hidden".to_string(), "Ocultos".to_string(),
                Vec::<(String, String)>::new(), "false".to_string())])),
            ("current_folder".into(), value(b"/tmp/\xff\0".to_vec())),
            ("current_file".into(), value(b"/tmp/\xff/a\0".to_vec())),
            ("current_name".into(), value("ação.txt".to_string())),
            ("accept_label".into(), value("Select".to_string())),
            ("multiple".into(), true.into()), ("directory".into(), true.into()),
            ("modal".into(), false.into()), ("future_option".into(), 42u32.into()),
        ]);
        let request = request(PickMode::Open, "Open".into(), "wayland:parent".into(), options).unwrap();
        assert_eq!(request.title, "Open");
        assert_eq!(request.parent_window, "wayland:parent");
        assert_eq!(request.filters, vec![filter(txt).unwrap(), filter(image).unwrap()]);
        assert_eq!(request.current_filter, Some(1));
        assert_eq!(request.current_folder, Some(b"/tmp/\xff".to_vec()));
        assert_eq!(request.current_file, Some(b"/tmp/\xff/a".to_vec()));
        assert_eq!(request.current_name.as_deref(), Some("ação.txt"));
        assert_eq!(request.accept_label.as_deref(), Some("Select"));
        assert_eq!(request.choices[0].default, "false");
        assert!(request.multiple && request.directory);
    }

    #[test]
    fn standalone_current_filter_is_available_to_child_and_reply() {
        let selected: WireFilter = ("Text".into(), vec![(0, "*.txt".into())]);
        let req = request(PickMode::Save, String::new(), String::new(),
            Options::from([("current_filter".into(), value(selected.clone()))])).unwrap();
        assert_eq!(req.current_filter, Some(0));
        let (response, mut values) = results(&req, PickResult { response: 0, paths: vec![b"/tmp/\xff.txt".to_vec()],
            choices: vec![("encoding".into(), "utf8".into())], filter: Some(0) }, || false).unwrap();
        assert_eq!(response, 0);
        assert_eq!(option::<Vec<String>>(&mut values, "uris").unwrap().unwrap(), vec!["file:///tmp/%FF.txt"]);
        assert_eq!(option::<WireFilter>(&mut values, "current_filter").unwrap(), Some(selected));
        assert!(!values.contains_key("writable"));
    }

    #[test]
    fn bad_known_options_and_unsafe_save_names_fail_but_unknown_keys_are_ignored() {
        let make = |opts| request(PickMode::SaveFiles, String::new(), String::new(), opts);
        for bytes in [b"../escape".to_vec(), b"/absolute".to_vec(), b".".to_vec(), b"..".to_vec(),
            b"a\0b".to_vec(), vec![]] {
            assert!(make(Options::from([("files".into(), value(vec![bytes]))])).is_err());
        }
        assert!(make(Options::from([("modal".into(), value("yes".to_string()))])).is_err());
        let req = make(Options::from([("files".into(), value(vec![b"a-\xff\0".to_vec()])),
            ("future".into(), value(vec![1u8]))])).unwrap();
        assert_eq!(req.files, vec![b"a-\xff".to_vec()]);
        assert!(req.directory);
    }

    #[test]
    fn failed_or_invalid_child_results_never_leak_success_values() {
        let req = request(PickMode::Save, String::new(), String::new(), Options::new()).unwrap();
        for response in [1, 2, 99] {
            let (code, values) = results(&req, PickResult { response, paths: vec![b"/tmp/a".to_vec()],
                choices: vec![], filter: None }, || false).unwrap();
            assert_eq!(code, if response == 1 { 1 } else { 2 });
            assert!(values.is_empty());
        }
        for paths in [vec![], vec![b"relative".to_vec()], vec![b"/tmp/a\0".to_vec()],
            vec![b"/a".to_vec(), b"/b".to_vec()]] {
            assert!(results(&req, PickResult { response: 0, paths, choices: vec![], filter: None }, || false).is_err());
        }
    }

    #[test]
    fn idle_shutdown_cannot_race_request_admission() {
        assert_eq!(IDLE, Duration::from_secs(5 * 60));
        let state = Arc::new(State { activity: Mutex::new(Activity { active: 0,
            last: Instant::now() - IDLE, closing: false }), stop: AtomicBool::new(false) });
        let active = state.begin().unwrap();
        assert!(!state.expired(Duration::ZERO));
        drop(active);
        assert!(!state.expired(IDLE));
        assert!(state.expired(Duration::ZERO));
        assert!(state.begin().is_none());
    }
}
