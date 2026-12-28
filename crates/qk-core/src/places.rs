//! Places for the sidebar: XDG user dirs, mounted volumes, trash, free space.

use std::ffi::OsString;
use std::os::unix::ffi::OsStringExt;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum PlaceIcon {
    Home,
    Desktop,
    Documents,
    Downloads,
    Pictures,
    Music,
    Videos,
    Folder,
    Drive,
    Trash,
    Tv,
    Film,
    Book,
    Briefcase,
    Code,
    Game,
    Star,
    Heart,
    Camera,
    Cloud,
    Globe,
    Cap,
    Brush,
    Mic,
    Coin,
    Chart,
    Flag,
}

impl PlaceIcon {
    /// What a favorite may wear, in the order the picker shows them.
    pub const PICKER: [PlaceIcon; 24] = [
        Self::Folder,
        Self::Tv,
        Self::Film,
        Self::Videos,
        Self::Music,
        Self::Pictures,
        Self::Camera,
        Self::Book,
        Self::Documents,
        Self::Briefcase,
        Self::Code,
        Self::Game,
        Self::Star,
        Self::Heart,
        Self::Home,
        Self::Downloads,
        Self::Cloud,
        Self::Globe,
        Self::Cap,
        Self::Brush,
        Self::Mic,
        Self::Coin,
        Self::Chart,
        Self::Flag,
    ];

    /// What the user's own folders are called; `None` for the other icons.
    pub fn label(self) -> Option<&'static str> {
        Some(match self {
            Self::Home => tr!("Home", "Início"),
            Self::Desktop => tr!("Desktop", "Área de trabalho"),
            Self::Documents => tr!("Documents", "Documentos"),
            Self::Downloads => "Downloads",
            Self::Pictures => tr!("Pictures", "Imagens"),
            Self::Music => tr!("Music", "Músicas"),
            Self::Videos => tr!("Videos", "Vídeos"),
            _ => return None,
        })
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Place {
    pub label: String,
    pub path: PathBuf,
    pub icon: PlaceIcon,
}

impl Place {
    pub fn new(label: impl Into<String>, path: PathBuf, icon: PlaceIcon) -> Self {
        Self { label: label.into(), path, icon }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SpaceInfo {
    pub total: u64,
    pub free: u64,
}

pub fn home() -> PathBuf {
    std::env::var_os("HOME").map(PathBuf::from).unwrap_or_else(|| PathBuf::from("/"))
}

pub fn config_dir() -> PathBuf {
    std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| home().join(".config"))
}

pub fn config_file() -> PathBuf {
    config_dir().join("quack").join("config.toml")
}

pub fn data_dir() -> PathBuf {
    std::env::var_os("XDG_DATA_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| home().join(".local/share"))
        .join("quack")
}

pub fn cache_dir() -> PathBuf {
    std::env::var_os("XDG_CACHE_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| home().join(".cache"))
        .join("quack")
}

pub fn trash_dir() -> PathBuf {
    match std::env::var_os("XDG_DATA_HOME") {
        Some(dir) => PathBuf::from(dir).join("Trash/files"),
        None => home().join(".local/share/Trash/files"),
    }
}

/// Parses `~/.config/user-dirs.dirs`. Pure on purpose: takes the file contents.
pub fn parse_user_dirs(content: &str, home: &Path) -> Vec<Place> {
    const WANTED: [(&str, PlaceIcon); 6] = [
        ("XDG_DESKTOP_DIR", PlaceIcon::Desktop),
        ("XDG_DOCUMENTS_DIR", PlaceIcon::Documents),
        ("XDG_DOWNLOAD_DIR", PlaceIcon::Downloads),
        ("XDG_PICTURES_DIR", PlaceIcon::Pictures),
        ("XDG_MUSIC_DIR", PlaceIcon::Music),
        ("XDG_VIDEOS_DIR", PlaceIcon::Videos),
    ];

    let mut places: Vec<Place> = Vec::new();
    for (key, icon) in WANTED {
        // "$HOME/" alone means the folder is turned off, and two may share one.
        if let Some(path) = user_dir(content, home, key).filter(|path| path != home && places.iter().all(|p| p.path != *path)) {
            places.push(Place::new(icon.label().unwrap_or(key), path, icon));
        }
    }
    places
}

/// One `KEY="$HOME/…"` line of `user-dirs.dirs`, expanded.
fn user_dir(content: &str, home: &Path, key: &str) -> Option<PathBuf> {
    let home_str = home.to_string_lossy();
    content.lines().map(str::trim).filter(|line| !line.starts_with('#')).find_map(|line| {
        let (lhs, rhs) = line.split_once('=')?;
        if lhs.trim() != key {
            return None;
        }
        let expanded = rhs.trim().trim_matches('"').replace("$HOME", &home_str).replace("${HOME}", &home_str);
        (!expanded.is_empty()).then(|| PathBuf::from(expanded))
    })
}

pub fn user_dirs() -> Vec<Place> {
    let content = std::fs::read_to_string(config_dir().join("user-dirs.dirs")).unwrap_or_default();
    let mut places = parse_user_dirs(&content, &home());
    if places.is_empty() {
        // No user-dirs file: fall back to the conventional names that exist.
        let fallback = [
            ("Documents", PlaceIcon::Documents),
            ("Downloads", PlaceIcon::Downloads),
            ("Pictures", PlaceIcon::Pictures),
            ("Music", PlaceIcon::Music),
            ("Videos", PlaceIcon::Videos),
        ];
        for (name, icon) in fallback {
            let path = home().join(name);
            if path.is_dir() {
                places.push(Place::new(icon.label().unwrap_or(name), path, icon));
            }
        }
    }
    places
}

/// The templates folder (`XDG_TEMPLATES_DIR`), when it exists.
pub fn templates_dir() -> Option<PathBuf> {
    let content = std::fs::read_to_string(config_dir().join("user-dirs.dirs")).unwrap_or_default();
    templates_dir_in(&content, &home())
}

fn templates_dir_in(content: &str, home: &Path) -> Option<PathBuf> {
    // "$HOME/" alone means the folder is turned off.
    match user_dir(content, home, "XDG_TEMPLATES_DIR") {
        Some(dir) if dir == home => None,
        Some(dir) => Some(dir).filter(|d| d.is_dir()),
        None => ["Modelos", "Templates"].iter().map(|n| home.join(n)).find(|d| d.is_dir()),
    }
}

/// The files in the templates folder, by name; hidden ones and folders stay out.
pub fn templates(dir: &Path) -> Vec<PathBuf> {
    let mut files: Vec<PathBuf> = std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|e| !e.file_name().as_encoded_bytes().starts_with(b".") && e.path().is_file())
        .map(|e| e.path())
        .collect();
    let name = |p: &PathBuf| p.file_name().unwrap_or_default().to_string_lossy().into_owned();
    files.sort_by(|a, b| crate::natural_cmp(&name(a), &name(b)));
    files
}

const IGNORED_FS: &[&str] = &[
    "proc", "sysfs", "tmpfs", "devtmpfs", "devpts", "cgroup", "cgroup2", "overlay", "securityfs",
    "debugfs", "tracefs", "fusectl", "mqueue", "hugetlbfs", "pstore", "bpf", "autofs", "efivarfs",
    "ramfs", "nsfs", "rpc_pipefs", "binfmt_misc", "configfs", "squashfs", "fuse.gvfsd-fuse",
    "fuse.portal", "fuse.portal-fuse", "fuse.portal-gtk", "fuse.portal-kde",
];

pub fn is_ignored_fs(fs_type: &str) -> bool {
    IGNORED_FS.contains(&fs_type)
}

/// Parses `/proc/mounts`. Keeps real disks only: root plus anything mounted
/// under the usual removable-media locations.
pub fn parse_mounts(content: &str) -> Vec<Place> {
    let home = home();
    let mut places: Vec<Place> = Vec::new();
    let mut saw_root = false;

    for line in content.lines() {
        let mut fields = line.split_whitespace();
        let Some(_device) = fields.next() else { continue };
        let Some(mount_point) = fields.next() else { continue };
        let Some(fs_type) = fields.next() else { continue };

        if is_ignored_fs(fs_type) {
            continue;
        }

        // /proc/mounts escapes spaces, tabs, newlines and backslashes as \ooo.
        let unescaped = crate::disks::unescape_mount(mount_point.as_bytes());
        let path = PathBuf::from(OsString::from_vec(unescaped));
        let mount_point = path.to_string_lossy().into_owned();

        // btrfs subvolumes and bind mounts of system dirs are not user places.
        let under_home = path.starts_with(&home);
        let interesting = path == Path::new("/")
            || mount_point.starts_with("/run/media/")
            || mount_point.starts_with("/media/")
            || (mount_point.starts_with("/mnt/") && !under_home);

        if !interesting || places.iter().any(|p| p.path == path) {
            continue;
        }

        let label = if path == Path::new("/") {
            saw_root = true;
            tr!("System", "Sistema").to_string()
        } else {
            path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or(mount_point)
        };

        places.push(Place::new(label, path, PlaceIcon::Drive));
    }

    if !saw_root && Path::new("/").is_dir() {
        places.insert(0, Place::new(tr!("System", "Sistema"), PathBuf::from("/"), PlaceIcon::Drive));
    }

    places.sort_by(|a, b| a.path.cmp(&b.path));
    places
}

pub fn mounts() -> Vec<Place> {
    let content = std::fs::read_to_string("/proc/mounts").unwrap_or_default();
    parse_mounts(&content)
}

/// Sidebar contents: favorites first, then places, with trash last.
pub fn places_for_sidebar() -> (Vec<Place>, Vec<Place>) {
    let mut favorites = vec![Place::new(PlaceIcon::Home.label().unwrap_or_default(), home(), PlaceIcon::Home)];
    favorites.extend(user_dirs().into_iter().filter(|p| p.path.is_dir()));

    let mut places = mounts();
    let trash = trash_dir();
    if trash.is_dir() {
        places.push(Place::new(tr!("Trash", "Lixeira"), trash, PlaceIcon::Trash));
    }

    (favorites, places)
}

/// Free/total space of the filesystem holding `path`, as `df` counts it:
/// "free" is what an ordinary user may still write (`f_bavail`).
pub fn free_space(path: &Path) -> Option<SpaceInfo> {
    use std::os::unix::ffi::OsStrExt;
    let c_path = std::ffi::CString::new(path.as_os_str().as_bytes()).ok()?;
    let mut stat = std::mem::MaybeUninit::<libc::statvfs>::uninit();
    // SAFETY: `c_path` is a valid C string and `stat` is written in full on success.
    let stat = unsafe {
        if libc::statvfs(c_path.as_ptr(), stat.as_mut_ptr()) != 0 {
            return None;
        }
        stat.assume_init()
    };
    let block = stat.f_frsize as u64;
    Some(SpaceInfo {
        total: (stat.f_blocks as u64).saturating_mul(block),
        free: (stat.f_bavail as u64).saturating_mul(block),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn free_space_matches_df() {
        let space = free_space(Path::new("/")).expect("statvfs on /");
        let out = std::process::Command::new("df").args(["-B1", "--output=size,avail", "/"]).output().unwrap();
        let text = String::from_utf8_lossy(&out.stdout);
        let mut fields = text.lines().nth(1).unwrap().split_whitespace();
        let total: u64 = fields.next().unwrap().parse().unwrap();
        let free: u64 = fields.next().unwrap().parse().unwrap();
        assert_eq!(space.total, total);
        // Free space moves while the test runs; a few MB of slack.
        assert!(space.free.abs_diff(free) < 64 << 20, "{} vs {free}", space.free);
        assert!(free_space(Path::new("/nao/existe")).is_none());
    }

    #[test]
    fn the_templates_folder_comes_from_user_dirs_and_lists_its_files() {
        let home = std::env::temp_dir().join(format!("quack-templates-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&home);
        std::fs::create_dir_all(home.join("Meus modelos/sub")).unwrap();
        std::fs::create_dir_all(home.join("Templates")).unwrap();
        for name in ["Proposta 10.odt", "Proposta 9.odt", ".oculto"] {
            std::fs::write(home.join("Meus modelos").join(name), "").unwrap();
        }
        let set = "XDG_TEMPLATES_DIR=\"$HOME/Meus modelos\"";
        let dir = templates_dir_in(set, &home).unwrap();
        assert_eq!(dir, home.join("Meus modelos"));
        let names: Vec<_> = templates(&dir).iter().map(|p| p.file_name().unwrap().to_owned()).collect();
        assert_eq!(names, ["Proposta 9.odt", "Proposta 10.odt"]);
        // Turned off, or not set: the conventional name that exists.
        assert_eq!(templates_dir_in("XDG_TEMPLATES_DIR=\"$HOME/\"", &home), None);
        assert_eq!(templates_dir_in("", &home), Some(home.join("Templates")));
        std::fs::remove_dir_all(home).unwrap();
    }

    #[test]
    fn user_dirs_expand_home_and_keep_order() {
        let content = r#"
# comentário
XDG_DESKTOP_DIR="$HOME/Área de trabalho"
XDG_DOCUMENTS_DIR="$HOME/Documentos"
XDG_DOWNLOAD_DIR="$HOME/Downloads"
XDG_PICTURES_DIR="$HOME/Imagens"
"#;
        let places = parse_user_dirs(content, Path::new("/home/ana"));
        let labels: Vec<&str> = places.iter().map(|p| p.label.as_str()).collect();
        assert_eq!(labels, vec!["Desktop", "Documents", "Downloads", "Pictures"]);
        assert_eq!(places[0].path, PathBuf::from("/home/ana/Área de trabalho"));
        assert_eq!(places[1].icon, PlaceIcon::Documents);
    }

    #[test]
    fn user_dirs_turned_off_or_shared_are_listed_once() {
        let content = "XDG_DESKTOP_DIR=\"$HOME/\"\nXDG_DOWNLOAD_DIR=\"$HOME/Downloads\"\nXDG_MUSIC_DIR=\"$HOME/Media\"\nXDG_VIDEOS_DIR=\"$HOME/Media/\"\n";
        let places = parse_user_dirs(content, Path::new("/home/ana"));
        let labels: Vec<&str> = places.iter().map(|p| p.label.as_str()).collect();
        assert_eq!(labels, ["Downloads", "Music"]);
    }

    #[test]
    fn mounts_ignore_pseudo_filesystems_and_home_subvolumes() {
        let content = "\
proc /proc proc rw 0 0
sysfs /sys sysfs rw 0 0
/dev/nvme0n1p3 / btrfs rw 0 0
/dev/nvme0n1p3 /home btrfs rw 0 0
/dev/sda1 /run/media/ana/PENDRIVE vfat rw 0 0
tmpfs /tmp tmpfs rw 0 0
";
        let places = parse_mounts(content);
        let paths: Vec<String> = places.iter().map(|p| p.path.display().to_string()).collect();
        assert_eq!(paths, vec!["/", "/run/media/ana/PENDRIVE"]);
        assert_eq!(places[1].label, "PENDRIVE");
        assert_eq!(places[0].label, "System");
    }

    #[test]
    fn mounts_unescape_octal_sequences() {
        let places = parse_mounts("/dev/sdb1 /run/media/ana/Meu\\040HD\\011Tab\\134Slash exfat rw 0 0\n");
        let media = places
            .iter()
            .find(|p| p.path != Path::new("/"))
            .expect("removable mount should be listed");
        assert_eq!(media.path, PathBuf::from("/run/media/ana/Meu HD\tTab\\Slash"));
        assert_eq!(media.label, "Meu HD\tTab\\Slash");
    }

    #[test]
    fn mounts_always_offer_root() {
        let places = parse_mounts("");
        assert!(places.iter().any(|p| p.path == Path::new("/")));
    }
}
