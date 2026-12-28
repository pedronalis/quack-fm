//! Initial tabs, CLI launch target resolution and session restore.

use std::path::PathBuf;

/// One initial tab. Names stay pending until that tab's listing arrives.
pub struct StartupTab {
    pub dir: PathBuf,
    pub reveal: Vec<std::ffi::OsString>,
    pub notice: Option<String>,
    pub uri: Option<String>,
    pub pinned: bool,
    pub split: Option<qk_core::session::SplitSession>,
}

pub(crate) fn launch_tabs(targets: Vec<qk_core::launch::Target>, fallback: PathBuf) -> Vec<StartupTab> {
    use qk_core::launch::Target;
    let mut tabs: Vec<StartupTab> = Vec::new();
    for target in targets.into_iter().take(8) {
        let mut remote = None;
        let (dir, name, notice) = match target {
            Target::Folder(dir) => (dir, None, None),
            Target::Reveal(path) => {
                let Some((dir, name)) = path.parent().zip(path.file_name()) else { continue };
                (dir.to_path_buf(), Some(name.to_os_string()), None)
            }
            Target::Trash => (qk_core::places::trash_dir(), None, None),
            Target::Uri(uri) => {
                match qk_core::network::server_uri(&uri) {
                    Ok(uri) => { remote = Some(uri); (fallback.clone(), None, None) }
                    Err(error) => (fallback.clone(), None, Some(error)),
                }
            }
        };
        if let Some(name) = name {
            if let Some(tab) = tabs.iter_mut().find(|tab| tab.dir == dir && !tab.reveal.is_empty()) {
                if !tab.reveal.contains(&name) { tab.reveal.push(name); }
            } else {
                tabs.push(StartupTab { dir, reveal: vec![name], notice, uri: remote, pinned: false, split: None });
            }
        } else {
            tabs.push(StartupTab { dir, reveal: Vec::new(), notice, uri: remote, pinned: false, split: None });
        }
    }
    if tabs.is_empty() {
        tabs.push(StartupTab { dir: fallback, reveal: Vec::new(), notice: None, uri: None, pinned: false, split: None });
    }
    tabs
}

/// Loaded before eframe starts, on a worker. Startup validation must not put
/// filesystem queries back into the UI constructor.
pub struct Startup {
    pub activation_token: Option<String>,
    pub properties: bool,
    pub config: qk_core::Config,
    /// What the mistakes in its file cost, said once the window opens.
    pub config_mistakes: Option<qk_core::ConfigMistakes>,
    pub favorites: Vec<qk_core::Place>,
    pub places: Vec<qk_core::Place>,
    pub tabs: Vec<StartupTab>,
    pub active_tab: usize,
    pub extra_windows: Vec<(Vec<StartupTab>, usize)>,
    pub date_clock: qk_core::date_labels::DateClock,
    /// The desktop's dark preference, asked only when the theme follows it.
    pub system_dark: Option<bool>,
    /// Set when the window answers a file picker request.
    pub picker: Option<crate::picker::Session>,
}

fn session_windows() -> Vec<(Vec<StartupTab>, usize)> {
    let Some(session) = qk_core::session::Session::load() else { return Vec::new() };
    let mut windows = Vec::new();
    for win in session.windows {
        let mut pinned = Vec::new();
        let mut regular = Vec::new();
        let mut active_mapped = 0usize;
        let orig_active = win.active_tab.min(win.tabs.len().saturating_sub(1));
        for (i, tab) in win.tabs.into_iter().enumerate() {
            if !tab.dir.is_dir() {
                continue;
            }
            let split = tab.split.filter(|s| s.other_dir.is_dir());
            let entry = StartupTab {
                dir: tab.dir,
                reveal: Vec::new(),
                notice: None,
                uri: None,
                pinned: tab.pinned,
                split,
            };
            if entry.pinned {
                pinned.push((i == orig_active, entry));
            } else {
                regular.push((i == orig_active, entry));
            }
        }
        let mut combined: Vec<(bool, StartupTab)> = pinned.into_iter().chain(regular).collect();
        if combined.is_empty() {
            continue;
        }
        if let Some(pos) = combined.iter().position(|(is_active, _)| *is_active) {
            active_mapped = pos;
        }
        let tabs: Vec<StartupTab> = combined.drain(..).map(|(_, t)| t).collect();
        windows.push((tabs, active_mapped));
    }
    windows
}

impl Startup {
    pub fn load(launch: qk_core::launch::Launch) -> Self {
        let (config, config_mistakes) = qk_core::Config::load();
        // Read here once, so the item menu never waits for the disk.
        qk_core::actions::transcribes();
        let (favorites, places) = qk_core::places_for_sidebar();
        let fallback = config.last_dirs.first().filter(|dir| dir.is_dir()).cloned().unwrap_or_else(qk_core::home);
        let (tabs, active_tab, extra_windows) = if launch.targets.is_empty() {
            let mut restored = session_windows();
            if restored.is_empty() {
                (launch_tabs(Vec::new(), fallback), 0, Vec::new())
            } else {
                let (tabs, active_tab) = restored.remove(0);
                (tabs, active_tab, restored)
            }
        } else {
            (launch_tabs(launch.targets, fallback), 0, Vec::new())
        };
        // System theme arrives asynchronously from system_theme::spawn without blocking startup.
        let system_dark = None;
        Self { activation_token: None, properties: false, config, config_mistakes, favorites, places, tabs, active_tab, extra_windows, date_clock: qk_core::date_labels::DateClock::capture(), system_dark, picker: None }
    }

    /// The picker's window: the user's config and places, opened where the
    /// request asks without loading/stat'ing saved session tabs.
    pub fn picker(session: crate::picker::Session) -> Self {
        let (config, config_mistakes) = qk_core::Config::load();
        // Read here once, so the item menu never waits for the disk.
        qk_core::actions::transcribes();
        let (favorites, places) = qk_core::places_for_sidebar();
        let tabs = vec![crate::picker::start(&session.request)];
        Self {
            activation_token: None,
            properties: false,
            config,
            config_mistakes,
            favorites,
            places,
            tabs,
            active_tab: 0,
            extra_windows: Vec::new(),
            date_clock: qk_core::date_labels::DateClock::capture(),
            system_dark: None,
            picker: Some(session),
        }
    }
}

#[cfg(test)]
mod launch_tests {
    use super::*;
    use qk_core::launch::Target;

    #[test]
    fn reveals_in_one_folder_share_a_tab_without_merging_folder_requests() {
        let tabs = launch_tabs(vec![Target::Reveal("/d/b".into()), Target::Folder("/e".into()),
            Target::Reveal("/d/a".into()), Target::Folder("/d".into()), Target::Reveal("/d/b".into())], "/fallback".into());
        assert_eq!(tabs.len(), 3);
        assert_eq!(tabs[0].dir, PathBuf::from("/d"));
        assert_eq!(tabs[0].reveal, vec![std::ffi::OsString::from("b"), "a".into()]);
        assert_eq!(tabs[1].dir, PathBuf::from("/e"));
        assert!(tabs[2].reveal.is_empty());
    }

    #[test]
    fn empty_launch_falls_back_and_trash_is_its_own_place() {
        let tabs = launch_tabs(Vec::new(), "/fallback".into());
        assert_eq!(tabs.len(), 1);
        assert_eq!(tabs[0].dir, PathBuf::from("/fallback"));
        let tabs = launch_tabs(vec![Target::Trash], "/fallback".into());
        assert_eq!(tabs[0].dir, qk_core::places::trash_dir());
    }

    #[test]
    fn remote_targets_are_queued_for_mount_without_startup_io() {
        let tabs = launch_tabs(vec![Target::Uri("smb://host/share".into()), Target::Folder("/d".into())], "/fallback".into());
        assert_eq!(tabs.len(), 2);
        assert_eq!(tabs[0].dir, PathBuf::from("/fallback"));
        assert!(tabs[0].notice.is_none());
        assert_eq!(tabs[0].uri.as_deref(), Some("smb://host/share"));
        assert_eq!(tabs[1].dir, PathBuf::from("/d"));
    }
}

