//! Multi-window, multi-tab session persistence (`session.json`).

use std::fs::{self, File};
use std::io::{self, Write};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::ops::native_path;

pub const SESSION_VERSION: u32 = 1;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Session {
    #[serde(default = "default_version")]
    pub version: u32,
    #[serde(default)]
    pub windows: Vec<WindowSession>,
}

fn default_version() -> u32 {
    SESSION_VERSION
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct WindowSession {
    #[serde(default)]
    pub tabs: Vec<TabSession>,
    #[serde(default)]
    pub active_tab: usize,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct TabSession {
    #[serde(with = "native_path")]
    pub dir: PathBuf,
    #[serde(default)]
    pub pinned: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub split: Option<SplitSession>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SplitSession {
    #[serde(with = "native_path")]
    pub other_dir: PathBuf,
    #[serde(default)]
    pub right_active: bool,
    #[serde(default = "default_ratio")]
    pub ratio: f32,
}

fn default_ratio() -> f32 {
    0.5
}

impl Session {
    /// Path to `session.json` inside Quack's data dir (respects `XDG_DATA_HOME`).
    pub fn path() -> PathBuf {
        crate::places::data_dir().join("session.json")
    }

    pub fn load() -> Option<Self> {
        Self::load_from(&Self::path())
    }

    pub fn load_from(path: &Path) -> Option<Self> {
        let bytes = fs::read(path).ok()?;
        let mut session: Self = serde_json::from_slice(&bytes).ok()?;
        for win in &mut session.windows {
            if win.tabs.is_empty() {
                win.active_tab = 0;
            } else {
                win.active_tab = win.active_tab.min(win.tabs.len() - 1);
            }
            for tab in &mut win.tabs {
                if let Some(split) = &mut tab.split {
                    split.ratio = if split.ratio.is_finite() {
                        split.ratio.clamp(0.25, 0.75)
                    } else {
                        0.5
                    };
                }
            }
        }
        session.windows.retain(|w| !w.tabs.is_empty());
        (!session.windows.is_empty()).then_some(session)
    }

    pub fn save(&self) -> io::Result<()> {
        self.save_to(&Self::path())
    }

    pub fn save_to(&self, path: &Path) -> io::Result<()> {
        let parent = path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."));
        fs::create_dir_all(parent)?;
        let bytes = serde_json::to_vec_pretty(self)
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
        let tmp = parent.join(format!(
            ".session.tmp.{}.{}",
            std::process::id(),
            chrono::Utc::now().timestamp_nanos_opt().unwrap_or(0)
        ));
        let write_result = (|| -> io::Result<()> {
            let mut file = File::create(&tmp)?;
            file.write_all(&bytes)?;
            file.sync_all()?;
            drop(file);
            fs::rename(&tmp, path)?;
            crate::fsutil::sync_dir(parent);
            Ok(())
        })();
        if write_result.is_err() {
            let _ = fs::remove_file(&tmp);
        }
        write_result
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trip_multi_window_pinned_split_and_clamping() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("session.json");
        let session = Session {
            version: SESSION_VERSION,
            windows: vec![
                WindowSession {
                    active_tab: 99,
                    tabs: vec![
                        TabSession {
                            dir: PathBuf::from("/tmp"),
                            pinned: true,
                            split: None,
                        },
                        TabSession {
                            dir: PathBuf::from("/var"),
                            pinned: false,
                            split: Some(SplitSession {
                                other_dir: PathBuf::from("/etc"),
                                right_active: true,
                                ratio: 0.9,
                            }),
                        },
                    ],
                },
                WindowSession {
                    active_tab: 0,
                    tabs: vec![TabSession {
                        dir: PathBuf::from("/home"),
                        pinned: false,
                        split: None,
                    }],
                },
            ],
        };
        session.save_to(&path).unwrap();
        let loaded = Session::load_from(&path).unwrap();
        assert_eq!(loaded.windows.len(), 2);
        assert_eq!(loaded.windows[0].active_tab, 1);
        assert!(loaded.windows[0].tabs[0].pinned);
        let split = loaded.windows[0].tabs[1].split.as_ref().unwrap();
        assert_eq!(split.other_dir, PathBuf::from("/etc"));
        assert!(split.right_active);
        assert!((split.ratio - 0.75).abs() < 1e-6);
    }

    #[test]
    fn corrupt_or_empty_session_returns_none() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("session.json");
        fs::write(&path, b"{not json").unwrap();
        assert!(Session::load_from(&path).is_none());
        fs::write(&path, br#"{"version":1,"windows":[]}"#).unwrap();
        assert!(Session::load_from(&path).is_none());
    }

    #[test]
    fn non_utf8_paths_survive_round_trip() {
        use std::ffi::OsString;
        use std::os::unix::ffi::OsStringExt;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("session.json");
        let raw = PathBuf::from(OsString::from_vec(b"/tmp/pasta-\xff-ok".to_vec()));
        let session = Session {
            version: SESSION_VERSION,
            windows: vec![WindowSession {
                active_tab: 0,
                tabs: vec![TabSession {
                    dir: raw.clone(),
                    pinned: false,
                    split: None,
                }],
            }],
        };
        session.save_to(&path).unwrap();
        let loaded = Session::load_from(&path).unwrap();
        assert_eq!(loaded.windows[0].tabs[0].dir, raw);
    }
}
