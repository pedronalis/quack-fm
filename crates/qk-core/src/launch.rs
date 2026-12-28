//! Command-line targets, resolved before the UI starts.

use std::ffi::OsString;
use std::path::{Path, PathBuf};

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Target {
    Folder(PathBuf),
    Reveal(PathBuf),
    Trash,
    Uri(String),
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Launch {
    pub targets: Vec<Target>,
    pub service: bool,
}

/// Arguments exclude the executable name. Local paths keep their raw bytes.
pub fn parse_args(args: impl IntoIterator<Item = OsString>, cwd: &Path) -> Launch {
    let mut launch = Launch::default();
    let mut options = true;
    for arg in args {
        if options && arg == "--" {
            options = false;
            continue;
        }
        if options && arg == "--service" {
            launch.service = true;
            continue;
        }
        if options && arg.as_encoded_bytes().starts_with(b"-") {
            continue;
        }
        if launch.targets.len() == 8 {
            continue;
        }
        let path = match arg.to_str() {
            Some(uri) if uri.eq_ignore_ascii_case("trash:///") => {
                launch.targets.push(Target::Trash);
                continue;
            }
            Some(uri) if uri.len() >= 7 && uri[..7].eq_ignore_ascii_case("file://") => {
                let canonical = format!("file://{}", &uri[7..]);
                let Some(path) = crate::paths::uri_to_path(&canonical) else {
                    continue;
                };
                path
            }
            Some(uri) if has_scheme(uri) => {
                let local = Path::new(uri);
                let resolved = if local.is_absolute() { local.to_path_buf() } else { cwd.join(local) };
                if resolved.exists() {
                    resolved
                } else {
                    launch.targets.push(Target::Uri(uri.to_owned()));
                    continue;
                }
            }
            _ => PathBuf::from(arg),
        };
        let path = if path.is_absolute() {
            path
        } else {
            cwd.join(path)
        };
        let Ok(meta) = path.metadata() else { continue };
        launch.targets.push(if meta.is_dir() {
            Target::Folder(path)
        } else {
            Target::Reveal(path)
        });
    }
    launch
}

fn has_scheme(uri: &str) -> bool {
    let Some((scheme, _)) = uri.split_once("://") else {
        return false;
    };
    scheme.starts_with(|c: char| c.is_ascii_alphabetic())
        && scheme
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'+' | b'-' | b'.'))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::ffi::OsStringExt;
    use std::sync::atomic::{AtomicU64, Ordering};

    struct Fixture(PathBuf);
    impl Fixture {
        fn new() -> Self {
            static NEXT: AtomicU64 = AtomicU64::new(0);
            let path = std::env::temp_dir().join(format!(
                "quack-launch-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            ));
            std::fs::create_dir(&path).unwrap();
            std::fs::create_dir(path.join("folder")).unwrap();
            std::fs::write(path.join("nota #1 ç.txt"), "test").unwrap();
            Self(path)
        }
        fn parse(&self, args: &[&str]) -> Launch {
            parse_args(args.iter().map(OsString::from), &self.0)
        }
    }
    impl Drop for Fixture {
        fn drop(&mut self) {
            std::fs::remove_dir_all(&self.0).unwrap();
        }
    }

    #[test]
    fn folders_files_and_relative_paths_keep_argument_order() {
        let f = Fixture::new();
        let launch = f.parse(&["folder", "nota #1 ç.txt", "/", "missing"]);
        assert_eq!(
            launch.targets,
            vec![
                Target::Folder(f.0.join("folder")),
                Target::Reveal(f.0.join("nota #1 ç.txt")),
                Target::Folder("/".into())
            ]
        );
        assert!(!launch.service);
    }

    #[test]
    fn file_uris_decode_escaped_names_and_localhost() {
        let f = Fixture::new();
        let path = f.0.join("nota #1 ç.txt");
        let uri = crate::paths::path_to_uri(&path);
        let local = uri.replacen("file://", "file://localhost", 1);
        assert_eq!(
            f.parse(&[&uri, &local]).targets,
            vec![Target::Reveal(path.clone()), Target::Reveal(path)]
        );
        assert!(f
            .parse(&[
                "file://server/etc/passwd",
                "file://relative",
                "file:///tmp/%00"
            ])
            .targets
            .is_empty());
    }

    #[test]
    fn non_utf8_names_survive_paths_and_uri_roundtrips() {
        let f = Fixture::new();
        let name = OsString::from_vec(b"raw-\xff.txt".to_vec());
        let path = f.0.join(&name);
        std::fs::write(&path, "test").unwrap();
        assert_eq!(
            parse_args([name], &f.0).targets,
            vec![Target::Reveal(path.clone())]
        );
        let uri = crate::paths::path_to_uri(&path);
        assert!(uri.contains("%FF"));
        assert_eq!(crate::paths::uri_to_path(&uri), Some(path.clone()));
        assert_eq!(f.parse(&[&uri]).targets, vec![Target::Reveal(path)]);
    }

    #[test]
    fn trash_and_other_schemes_are_not_filesystem_paths() {
        let f = Fixture::new();
        assert_eq!(
            f.parse(&["trash:///", "smb://host/share", "sftp://host/home"])
                .targets,
            vec![
                Target::Trash,
                Target::Uri("smb://host/share".into()),
                Target::Uri("sftp://host/home".into())
            ]
        );
    }

    #[test]
    fn at_most_eight_valid_targets_but_service_is_always_seen() {
        let f = Fixture::new();
        let mut args = vec!["missing"; 12];
        args.extend(["folder"; 10]);
        args.push("--service");
        let launch = f.parse(&args);
        assert_eq!(launch.targets.len(), 8);
        assert!(launch.service);
    }

    #[test]
    fn flags_and_end_of_options_do_not_lose_dash_names() {
        let f = Fixture::new();
        std::fs::write(f.0.join("--service"), "test").unwrap();
        let launch = f.parse(&["--unknown", "--service", "--", "--service"]);
        assert!(launch.service);
        assert_eq!(launch.targets, vec![Target::Reveal(f.0.join("--service"))]);
        assert_eq!(f.parse(&[]), Launch::default());
    }
}
