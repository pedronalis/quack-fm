//! Application discovery, default association writes and child processes stay on this worker.
use crate::service::ServiceEvent;
use qk_core::apps::{self, DesktopApp};
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::mpsc::{Receiver, Sender};

pub enum AppRequest {
    Default(PathBuf),
    Menu(PathBuf),
    /// The templates folder and its files, for "New file".
    Templates,
    Picker {
        id: u64,
        paths: Vec<PathBuf>,
    },
    Open {
        app_id: String,
        paths: Vec<PathBuf>,
        always: bool,
    },
}
pub fn run(requests: Receiver<AppRequest>, events: Sender<ServiceEvent>, ctx: egui::Context) {
    let mut mime = apps::mime::MimeCache::default();
    let mut mime_stamp = mime_cache_stamp();
    let mut icon_stamp = app_dirs_stamp();
    // Apps whose icon went out already, found or not: each is read once.
    let mut iconed = std::collections::HashSet::new();
    for request in requests {
        let now_mime = mime_cache_stamp();
        if now_mime != mime_stamp {
            mime = apps::mime::MimeCache::default();
            mime_stamp = now_mime;
        }
        let now_icons = app_dirs_stamp();
        if now_icons != icon_stamp {
            icon_stamp = now_icons;
            iconed.clear();
        }
        let event = match request {
            AppRequest::Default(path) => {
                let archive = qk_core::archives::can_extract(&path);
                let image = qk_ui::menu::is_disk_image(&path);
                let default = mime.type_of(&path).and_then(|m| mime.app_for(&m));
                let ours = (archive || image)
                    && default.as_ref().is_none_or(|id| does_itself(mime.entries(), id));
                if ours && archive {
                    ServiceEvent::ExtractRequested(path)
                } else if ours {
                    ServiceEvent::OpenAsDiskRequested(path)
                } else {
                    // The app the pane names. `xdg-open` outside GNOME and KDE goes by
                    // the content, so a comic is a plain zip or rar to it.
                    let paths = vec![path];
                    let direct_ok = default.as_deref().is_some_and(|id| {
                        mime.entries()
                            .iter()
                            .find(|app| app.id == id)
                            .is_some_and(|app| apps::command_for(app, &paths).is_some())
                    });
                    let result = if direct_ok {
                        open(default.as_deref().unwrap_or_default(), &paths, false, &mut mime)
                    } else {
                        Command::new("xdg-open")
                            .arg(&paths[0])
                            .stdin(Stdio::null())
                            .stdout(Stdio::null())
                            .stderr(Stdio::null())
                            .spawn()
                            .map(reap)
                            .map_err(|e| trf!("Could not open the file: {e}", "Não foi possível abrir o arquivo: {e}"))
                    };
                    ServiceEvent::AppOpened { result, paths, always: false }
                }
            }
            AppRequest::Menu(path) => {
                let apps = mime
                    .type_of(&path)
                    .map(|m| mime.apps_for(&m))
                    .unwrap_or_default();
                let icons = apps
                    .iter()
                    .filter(|app| iconed.insert(app.id.clone()))
                    .filter_map(|app| Some((app.id.clone(), icon_image(app.icon.as_deref()?)?)))
                    .collect();
                ServiceEvent::AppsFor { path, apps, icons }
            }
            AppRequest::Templates => ServiceEvent::Templates(
                qk_core::places::templates_dir()
                    .map(|dir| qk_ui::menu::Templates { files: qk_core::places::templates(&dir), dir }),
            ),
            AppRequest::Picker { id, paths } => {
                let same_type = common_mime(&mut mime, &paths);
                ServiceEvent::AppPickerLoaded {
                    id,
                    apps: mime.visible_apps(),
                    mime: same_type,
                }
            }
            AppRequest::Open {
                app_id,
                paths,
                always,
            } => {
                let result = open(&app_id, &paths, always, &mut mime);
                ServiceEvent::AppOpened {
                    result,
                    paths,
                    always,
                }
            }
        };
        if events.send(event).is_err() {
            break;
        }
        ctx.request_repaint();
    }
}
fn mime_cache_stamp() -> Vec<(PathBuf, Option<std::time::SystemTime>)> {
    let mut paths = apps::mimeapps_lists();
    for dir in apps::application_dirs() {
        paths.push(dir.join("mimeinfo.cache"));
        paths.push(dir);
    }
    for dir in qk_core::mime::data_dirs() {
        let mime = dir.join("mime");
        paths.push(mime.join("globs2"));
        paths.push(mime.join("subclasses"));
        paths.push(mime.join("aliases"));
    }
    paths
        .into_iter()
        .map(|p| {
            let mtime = std::fs::metadata(&p).and_then(|m| m.modified()).ok();
            (p, mtime)
        })
        .collect()
}

fn app_dirs_stamp() -> Vec<(PathBuf, Option<std::time::SystemTime>)> {
    apps::application_dirs()
        .into_iter()
        .map(|p| {
            let mtime = std::fs::metadata(&p).and_then(|m| m.modified()).ok();
            (p, mtime)
        })
        .collect()
}

fn common_mime(cache: &mut apps::mime::MimeCache, paths: &[PathBuf]) -> Option<String> {
    let first = cache.type_of(paths.first()?)?;
    paths
        .iter()
        .skip(1)
        .all(|path| cache.type_of(path).as_ref() == Some(&first))
        .then_some(first)
}
fn open(
    id: &str,
    paths: &[PathBuf],
    always: bool,
    cache: &mut apps::mime::MimeCache,
) -> Result<(), String> {
    if paths.is_empty() {
        return Err(tr!("Select a file", "Selecione um arquivo").into());
    }
    let app = cache
        .entries()
        .iter()
        .find(|app| app.id == id)
        .cloned()
        .ok_or(tr!("App not available", "Aplicativo indisponível"))?;
    let mime = if always {
        Some(common_mime(cache, paths).ok_or(tr!("Select files of the same type", "Selecione arquivos do mesmo tipo"))?)
    } else {
        None
    };
    if apps::single_file(&app) {
        for path in paths {
            launch(&app, std::slice::from_ref(path))?;
        }
    } else {
        launch(&app, paths)?;
    }
    if let Some(mime) = mime {
        apps::set_default(&mime, id).map_err(|e| {
            trf!("File opened; could not save the default app: {e}", "Arquivo aberto; não foi possível salvar o aplicativo padrão: {e}")
        })?;
    }
    Ok(())
}
fn launch(app: &DesktopApp, paths: &[PathBuf]) -> Result<(), String> {
    let (program, args) = apps::command_for(app, paths).ok_or(tr!("Invalid app command", "Comando do aplicativo inválido"))?;
    let mut command = if app.terminal {
        let terminal = [
            "xdg-terminal-exec",
            "ghostty",
            "kitty",
            "foot",
            "alacritty",
            "gnome-terminal",
            "konsole",
            "xterm",
        ]
        .into_iter()
        .find(|program| apps::executable_exists(program))
        .ok_or(tr!("No terminal found", "Nenhum terminal encontrado"))?;
        let mut cmd = Command::new(terminal);
        cmd.arg(
            if matches!(terminal, "gnome-terminal" | "xdg-terminal-exec") {
                "--"
            } else {
                "-e"
            },
        );
        cmd.arg(program).args(args);
        cmd
    } else {
        let mut cmd = Command::new(program);
        cmd.args(args);
        cmd
    };
    let child = command
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| trf!("Could not open {}: {e}", "Não foi possível abrir {}: {e}", app.name))?;
    // Reap our own child on a single shared reaper thread.
    reap(child);
    Ok(())
}

/// Reaps spawned desktop children on one shared background thread so launching
/// many apps never spawns one thread per child.
pub(crate) fn reap(child: std::process::Child) {
    use std::sync::OnceLock;
    static REAPER: OnceLock<Sender<std::process::Child>> = OnceLock::new();
    let tx = REAPER.get_or_init(|| {
        let (tx, rx) = std::sync::mpsc::channel::<std::process::Child>();
        let _ = std::thread::Builder::new().name("qk-reaper".into()).spawn(move || {
            let mut live: Vec<std::process::Child> = Vec::new();
            loop {
                if live.is_empty() {
                    match rx.recv() {
                        Ok(c) => live.push(c),
                        Err(_) => break,
                    }
                }
                while let Ok(c) = rx.try_recv() {
                    live.push(c);
                }
                live.retain_mut(|c| matches!(c.try_wait(), Ok(None)));
                if !live.is_empty() {
                    match rx.recv_timeout(std::time::Duration::from_millis(250)) {
                        Ok(c) => live.push(c),
                        Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {}
                        Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
                            std::thread::sleep(std::time::Duration::from_millis(250));
                        }
                    }
                }
            }
        });
        tx
    });
    let _ = tx.send(child);
}

/// Icon side in pixels: menus and the pane draw 16 to 20 px, at up to twice that.
const ICON_PX: u32 = 40;

/// An app's icon, drawn square at [`ICON_PX`].
fn icon_image(name: &str) -> Option<egui::ColorImage> {
    let file = apps::icons::icon_file(name)?;
    let image = if file.extension().is_some_and(|e| e == "svg") {
        qk_media::thumb::svg_data_without_fonts(&std::fs::read(&file).ok()?, ICON_PX)?.0
    } else {
        image::open(&file).ok()?
    };
    let rgba = image.resize(ICON_PX, ICON_PX, image::imageops::FilterType::Lanczos3).to_rgba8();
    let size = [rgba.width() as usize, rgba.height() as usize];
    Some(egui::ColorImage::from_rgba_unmultiplied(size, rgba.as_raw()))
}

/// Nautilus claims every archive type only to extract it, and GNOME's image
/// mounter every disc image, which Quack does itself; an archive app, a comic
/// reader or an image writer still opens its files.
fn does_itself(apps: &[DesktopApp], id: &str) -> bool {
    id == "gnome-disk-image-mounter.desktop" || apps.iter().any(|app| app.id == id && app.file_manager)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn a_file_manager_default_does_not_stop_the_extraction() {
        let app = |id: &str, mimes: &[&str], file_manager| DesktopApp {
            id: id.into(),
            name: id.into(),
            exec: id.into(),
            icon: None,
            mimes: mimes.iter().map(|m| m.to_string()).collect(),
            terminal: false,
            file_manager,
            no_display: false,
        };
        let apps = [
            app("org.gnome.Nautilus.desktop", &["inode/directory", "application/zip"], true),
            app("app.opencomic.OpenComic.desktop", &["application/vnd.comicbook+zip"], false),
            // Opens folders too, but is no file manager.
            app("com.visualstudio.CodeOSS.desktop", &["inode/directory", "application/gzip"], false),
        ];
        assert!(does_itself(&apps, "org.gnome.Nautilus.desktop"));
        assert!(does_itself(&apps, "gnome-disk-image-mounter.desktop"));
        assert!(!does_itself(&apps, "app.opencomic.OpenComic.desktop"));
        assert!(!does_itself(&apps, "com.visualstudio.CodeOSS.desktop"));
        assert!(!does_itself(&apps, "gnome-disk-image-writer.desktop"));
        assert!(!does_itself(&apps, "missing.desktop"));
        for name in ["a.zip", "a.tar.gz", "a.tar.xz", "a.tar.zst", "a.tar.bz2", "a.7z", "a.rar", "a.gz", "a.lzma", "a.tar.lz"] {
            assert!(qk_core::archives::can_extract(std::path::Path::new(name)));
        }
        for name in ["a.txt", "a.iso", "a.img"] {
            assert!(!qk_core::archives::can_extract(std::path::Path::new(name)));
        }
    }
}
