//! The file picker: Quack's own window answering one portal request. The
//! window is the normal one (navigation, search, favorites, preview) with the
//! picker bar in place of the status bar, and no bus, indexer or config writes.

use std::ffi::{OsStr, OsString};
use std::io::{self, Read, Write};
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, Sender};

use qk_core::picker::{PickMode, PickRequest, PickResult};

const MAX_JSON: u64 = 8 * 1024 * 1024;

/// Where the picker last confirmed; it opens there next. A file of its own,
/// not config.toml: a Quack window running beside it rewrites the config.
fn last_dir_file() -> PathBuf {
    qk_core::places::data_dir().join("picker-dir")
}

/// The folder and name a save was checked for.
type Stamp = (PathBuf, String);

/// What the check worker found about the paths to save to.
pub enum Check {
    Ready(Vec<PathBuf>),
    /// The paths, and those that already exist: the bar asks before
    /// replacing them.
    Exists(Vec<PathBuf>, Vec<PathBuf>),
    Refused(String),
}

pub struct Session {
    pub request: PickRequest,
    /// The name to save under, as typed.
    pub name: String,
    pub fresh: bool,
    pub filter: Option<usize>,
    /// One value per choice of the request, in order.
    pub values: Vec<String>,
    pub error: Option<String>,
    /// Paths waiting for "Replace", and those it would replace.
    pub confirm: Option<(Vec<PathBuf>, Vec<PathBuf>)>,
    /// The file whose name the field last took, so a click copies it once.
    pub named_from: Option<PathBuf>,
    /// The worker's pending answer, and for a save the name and folder it
    /// was asked about: it counts only while they still hold.
    checking: Option<(Receiver<Check>, Option<Stamp>)>,
    reply: Sender<PickResult>,
    ctx: egui::Context,
    pub done: bool,
}

impl Session {
    pub fn new(request: PickRequest, reply: Sender<PickResult>) -> Self {
        let name = request.current_name.clone().or_else(|| {
            let file = request.current_file.as_ref()?;
            Path::new(OsStr::from_bytes(file)).file_name()?.to_str().map(str::to_string)
        });
        let filter = request.current_filter.filter(|&i| i < request.filters.len())
            .or_else(|| (!request.filters.is_empty()).then_some(0));
        let values = request.choices.iter().map(|choice| choice.default.clone()).collect();
        Self {
            name: name.unwrap_or_default(),
            fresh: true,
            filter,
            values,
            error: None,
            confirm: None,
            named_from: request.current_file.as_ref().map(|file| PathBuf::from(OsStr::from_bytes(file))),
            checking: None,
            reply,
            ctx: egui::Context::default(),
            done: false,
            request,
        }
    }

    /// The window's context: the worker wakes it, and the answer closes it.
    pub fn attach(&mut self, ctx: &egui::Context) {
        self.ctx = ctx.clone();
    }

    /// Saving one file under a typed name.
    pub fn saving(&self) -> bool {
        self.request.mode == PickMode::Save
    }

    /// Saving: one file or several into a folder.
    pub fn storing(&self) -> bool {
        self.request.mode != PickMode::Open
    }

    /// A folder is the answer: picking a directory, or saving several files.
    pub fn wants_folder(&self) -> bool {
        self.request.directory || self.request.mode == PickMode::SaveFiles
    }

    pub fn accept_label(&self) -> &str {
        match (&self.request.accept_label, self.request.mode) {
            (Some(label), _) if !label.is_empty() => label,
            (_, PickMode::Open) if self.request.directory => tr!("Select", "Selecionar"),
            (_, PickMode::Open) => tr!("Open", "Abrir"),
            _ => tr!("Save", "Salvar"),
        }
    }

    pub fn show(&self) -> crate::service::PickShow {
        crate::service::PickShow {
            filter: self.filter.and_then(|i| self.request.filters.get(i)).cloned(),
            folders_only: self.wants_folder(),
        }
    }

    /// Saving: checks `dir` and the name on a worker; the answer arrives
    /// through `poll`.
    pub fn save_in(&mut self, dir: PathBuf) {
        self.error = None;
        if self.request.mode == PickMode::SaveFiles {
            // The answer is the folder alone: the portal gives each file a
            // name of its own there, so nothing is replaced and none is asked.
            let stamp = (dir.clone(), self.name.clone());
            self.ask(Some(stamp), move || match check(&dir, Vec::new()) {
                Check::Ready(_) => Check::Ready(vec![dir]),
                refused => refused,
            });
            return;
        }
        let name = self.name.trim();
        if name.is_empty() {
            self.error = Some(tr!("Enter a name", "Digite um nome").into());
            return;
        }
        if name.contains('/') || name.contains('\0') || name == "." || name == ".." {
            self.error = Some(tr!("Invalid name", "Nome inválido").into());
            return;
        }
        let paths = vec![dir.join(name)];
        let stamp = (dir.clone(), self.name.clone());
        self.ask(Some(stamp), move || check(&dir, paths));
    }

    /// Opening: the worker makes sure each path is what was asked for (a
    /// folder or a file) and passes the type, wherever it was picked from.
    pub fn open(&mut self, paths: Vec<PathBuf>) {
        self.error = None;
        let filter = if self.request.directory { None } else { self.filter.and_then(|i| self.request.filters.get(i)).cloned() };
        let folders = self.request.directory;
        self.ask(None, move || check_open(paths, filter, folders));
    }

    fn ask(&mut self, stamp: Option<Stamp>, work: impl FnOnce() -> Check + Send + 'static) {
        let (tx, rx) = mpsc::channel();
        self.checking = Some((rx, stamp));
        let ctx = self.ctx.clone();
        std::thread::spawn(move || {
            let _ = tx.send(work());
            ctx.request_repaint();
        });
    }

    /// The worker's answer, once. A save's answer is dropped when the name
    /// or the folder (`dir`, as it is now) changed since it was asked.
    pub fn poll(&mut self, dir: Option<&Path>) -> Option<Check> {
        let (rx, stamp) = self.checking.as_ref()?;
        let answer = rx.try_recv().ok()?;
        let stale = stamp.as_ref().is_some_and(|(asked, name)| Some(asked.as_path()) != dir || *name != self.name);
        self.checking = None;
        (!stale).then_some(answer)
    }

    pub fn finish(&mut self, paths: Vec<PathBuf>) {
        if self.done {
            return;
        }
        self.done = true;
        let choices = self.request.choices.iter().zip(&self.values).map(|(c, v)| (c.id.clone(), v.clone())).collect();
        let paths = paths.into_iter().map(|path| path.into_os_string().into_vec()).collect();
        let _ = self.reply.send(PickResult { response: 0, paths, choices, filter: self.filter });
        self.ctx.send_viewport_cmd(egui::ViewportCommand::Close);
    }
}

/// Runs on a worker: may the folder take the files, and do any exist?
fn check(dir: &Path, paths: Vec<PathBuf>) -> Check {
    let Ok(c_dir) = std::ffi::CString::new(dir.as_os_str().as_bytes()) else {
        return Check::Refused(tr!("Invalid name", "Nome inválido").into());
    };
    // SAFETY: access only reads the NUL-terminated path.
    if unsafe { libc::access(c_dir.as_ptr(), libc::W_OK | libc::X_OK) } != 0 {
        return Check::Refused(tr!("No permission to save here", "Sem permissão para salvar aqui").into());
    }
    let mut existing = Vec::new();
    for path in &paths {
        match std::fs::symlink_metadata(path) {
            Ok(meta) if meta.is_dir() => return Check::Refused(tr!("A folder with this name already exists", "Já existe uma pasta com esse nome").into()),
            Ok(_) => existing.push(path.clone()),
            Err(_) => {}
        }
    }
    if existing.is_empty() { Check::Ready(paths) } else { Check::Exists(paths, existing) }
}

/// Runs on a worker: every path exists, is a folder exactly when one is
/// asked for, and a file passes the chosen type.
fn check_open(paths: Vec<PathBuf>, filter: Option<qk_core::picker::Filter>, folders: bool) -> Check {
    let mut mimes = qk_core::apps::mime::MimeCache::default();
    for path in &paths {
        let Ok(meta) = std::fs::metadata(path) else {
            return Check::Refused(tr!("File not found", "Arquivo não encontrado").into());
        };
        if meta.is_dir() != folders {
            return Check::Refused(if folders { tr!("Choose a folder", "Escolha uma pasta") } else { tr!("Choose a file", "Escolha um arquivo") }.into());
        }
        if let Some(filter) = &filter {
            let name = path.file_name().unwrap_or_default();
            if !qk_core::picker::matches(filter, name, None)
                && !qk_core::picker::matches(filter, name, mimes.type_of(path).as_deref())
            {
                return Check::Refused(tr!("This type is not accepted", "Tipo não aceito").into());
            }
        }
    }
    Check::Ready(paths)
}

/// The folder the picker opens on: the request's file or folder, the last
/// one confirmed, or home. Runs before the window exists.
pub fn start(request: &PickRequest) -> crate::service::StartupTab {
    let tab = |dir: PathBuf, reveal: Vec<OsString>| crate::service::StartupTab {
        dir,
        reveal,
        notice: None,
        uri: None,
        pinned: false,
        split: None,
    };
    if let Some(file) = &request.current_file {
        let file = Path::new(OsStr::from_bytes(file));
        if let (Some(dir), Some(name)) = (file.parent(), file.file_name()) {
            if dir.is_absolute() && dir.is_dir() {
                return tab(dir.to_path_buf(), vec![name.to_os_string()]);
            }
        }
    }
    let folder = request.current_folder.as_ref().map(|bytes| PathBuf::from(OsStr::from_bytes(bytes)));
    let last = std::fs::read(last_dir_file()).ok().map(|bytes| PathBuf::from(OsString::from_vec(bytes)));
    let dir = folder.into_iter().chain(last).find(|dir| dir.is_absolute() && dir.is_dir()).unwrap_or_else(qk_core::home);
    tab(dir, Vec::new())
}

/// Opens the picker window and waits for the answer: 0 with the paths, or 1
/// when it was cancelled or closed.
pub fn run(request: PickRequest) -> eframe::Result<PickResult> {
    crate::warm_media();
    let (reply, answer) = mpsc::channel();
    let title = request.title.clone();
    let startup = crate::service::Startup::picker(Session::new(request, reply));
    // The window grows with the interface scale, so 150 % shows as much as 100 %.
    let scale = f32::from(startup.config.ui_scale) / 100.0;
    let size = [1000.0 * scale, 640.0 * scale];
    let (shutdown_tx, shutdown_rx) = mpsc::channel();
    eframe::run_native(
        &title,
        crate::window_options(&title, "quack-picker", size),
        Box::new(move |cc| Ok(Box::new(crate::app::QuackApp::new(cc, startup, shutdown_tx, None)))),
    )?;
    crate::finish(shutdown_rx);
    let result = answer.try_recv().unwrap_or_else(|_| crate::portal::pick::result(1));
    remember(&result);
    Ok(result)
}

/// Keeps the folder of what was picked for the next time.
fn remember(result: &PickResult) {
    let Some(first) = result.paths.first() else { return };
    let path = Path::new(OsStr::from_bytes(first));
    let dir = if path.is_dir() { path } else { path.parent().unwrap_or(path) };
    let file = last_dir_file();
    if let Some(parent) = file.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let _ = std::fs::write(file, dir.as_os_str().as_bytes());
}

/// `quack --pick`: the request on stdin, the answer on stdout. Anything else
/// the process prints goes to stderr, so it cannot corrupt the answer.
pub fn main_stdio() -> io::Result<()> {
    let request: PickRequest = serde_json::from_reader(io::stdin().take(MAX_JSON))?;
    let answer = take_stdout()?;
    #[cfg(feature = "test-hooks")]
    let result = match std::env::var_os("QUACK_PICK_FAKE") {
        Some(path) => serde_json::from_reader(std::fs::File::open(path)?.take(MAX_JSON))?,
        None => run(request).map_err(|error| io::Error::other(error.to_string()))?,
    };
    #[cfg(not(feature = "test-hooks"))]
    let result = run(request).map_err(|error| io::Error::other(error.to_string()))?;
    let mut answer = answer;
    serde_json::to_writer(&mut answer, &result)?;
    answer.flush()
}

/// The real stdout as a file; fd 1 then points at stderr.
fn take_stdout() -> io::Result<std::fs::File> {
    use std::os::fd::FromRawFd;
    // SAFETY: dup/dup2 on the process's standard descriptors; the duplicate
    // is owned by the returned File alone.
    unsafe {
        let saved = libc::fcntl(1, libc::F_DUPFD_CLOEXEC, 3);
        if saved == -1 {
            return Err(io::Error::last_os_error());
        }
        if libc::dup2(2, 1) == -1 {
            let err = io::Error::last_os_error();
            libc::close(saved);
            return Err(err);
        }
        Ok(std::fs::File::from_raw_fd(saved))
    }
}

/// Test hook: QUACK_PICK_REQUEST names a JSON request; the answer goes to
/// QUACK_PICK_RESULT.
#[cfg(feature = "test-hooks")]
pub fn from_hook(path: OsString) -> eframe::Result {
    let error = |e: io::Error| eframe::Error::AppCreation(Box::new(e));
    let file = std::fs::File::open(path).map_err(error)?;
    let request: PickRequest = serde_json::from_reader(file.take(MAX_JSON)).map_err(|e| error(e.into()))?;
    let result = run(request)?;
    if let Some(out) = std::env::var_os("QUACK_PICK_RESULT") {
        let file = std::fs::File::create(out).map_err(error)?;
        serde_json::to_writer(file, &result).map_err(|e| error(e.into()))?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn request(mode: PickMode) -> PickRequest {
        PickRequest {
            mode,
            title: "Salvar arquivo".into(),
            accept_label: None,
            multiple: false,
            directory: false,
            filters: vec![],
            current_filter: Some(7),
            choices: vec![],
            current_name: None,
            current_folder: None,
            current_file: Some(b"/tmp/a/nota.txt".to_vec()),
            files: vec![],
            parent_window: String::new(),
        }
    }

    #[test]
    fn the_name_comes_from_the_current_file_and_a_stray_filter_is_dropped() {
        let session = Session::new(request(PickMode::Save), mpsc::channel().0);
        assert_eq!(session.name, "nota.txt");
        assert_eq!(session.filter, None);
        assert_eq!(session.accept_label(), "Save");
    }

    #[test]
    fn saving_asks_only_about_files_that_exist_and_refuses_folders() {
        let dir = std::env::temp_dir().join(format!("quack-pick-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("folder")).unwrap();
        std::fs::write(dir.join("velho.txt"), b"x").unwrap();
        let new = dir.join("novo.txt");
        assert!(matches!(check(&dir, vec![new.clone()]), Check::Ready(paths) if paths == [new.clone()]));
        match check(&dir, vec![new.clone(), dir.join("velho.txt")]) {
            Check::Exists(paths, existing) => {
                assert_eq!(paths.len(), 2);
                assert_eq!(existing, [dir.join("velho.txt")]);
            }
            _ => panic!("an existing file must be confirmed"),
        }
        assert!(matches!(check(&dir, vec![dir.join("folder")]), Check::Refused(_)));
        assert!(matches!(check(Path::new("/proc/1"), vec![PathBuf::from("/proc/1/x")]), Check::Refused(_)));
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn opening_refuses_what_the_type_or_the_kind_does_not_allow() {
        use qk_core::picker::{Filter, Pattern};
        let dir = std::env::temp_dir().join(format!("quack-pick-open-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("a.pdf"), b"x").unwrap();
        std::fs::write(dir.join("b.txt"), b"x").unwrap();
        let pdf = Some(Filter { name: "PDF".into(), patterns: vec![Pattern::Glob("*.pdf".into())] });
        assert!(matches!(check_open(vec![dir.join("a.pdf")], pdf.clone(), false), Check::Ready(_)));
        assert!(matches!(check_open(vec![dir.join("a.pdf"), dir.join("b.txt")], pdf.clone(), false), Check::Refused(_)));
        assert!(matches!(check_open(vec![dir.clone()], pdf, false), Check::Refused(_)));
        assert!(matches!(check_open(vec![dir.join("a.pdf")], None, true), Check::Refused(_)));
        assert!(matches!(check_open(vec![dir.clone()], None, true), Check::Ready(_)));
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn an_empty_or_slashed_name_never_reaches_the_worker() {
        let mut session = Session::new(request(PickMode::Save), mpsc::channel().0);
        for bad in ["", "  ", "a/b", "..", "."] {
            session.name = bad.into();
            session.save_in(PathBuf::from("/tmp"));
            assert!(session.error.is_some(), "{bad:?}");
            assert!(session.poll(Some(Path::new("/tmp"))).is_none());
        }
    }
}
