//! Favorites in the sidebar: the user's own list, or the XDG folders until
//! it is first edited. Every edit saves the whole list, defaults included.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::places::{Place, PlaceIcon};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Favorite {
    pub path: PathBuf,
    pub name: String,
    pub icon: PlaceIcon,
}

impl Favorite {
    /// A folder added by hand: its own name, a plain folder icon.
    pub fn for_folder(path: &Path) -> Self {
        let name = path
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_else(|| path.to_string_lossy().into_owned());
        Self { path: path.to_path_buf(), name, icon: PlaceIcon::Folder }
    }
}

/// Longest name a favorite keeps, in characters.
pub const NAME_MAX: usize = 60;

/// The list the sidebar shows: what was saved, or the defaults.
pub fn resolve(saved: Option<&[Favorite]>, defaults: &[Place]) -> Vec<Favorite> {
    match saved {
        Some(list) => list.to_vec(),
        None => defaults
            .iter()
            .map(|place| Favorite { path: place.path.clone(), name: place.label.clone(), icon: place.icon })
            .collect(),
    }
}

/// Whether `path` can be saved in the config: TOML holds text only, so a
/// name that is not UTF-8 cannot be a favorite.
pub fn storable(path: &Path) -> bool {
    !path.as_os_str().is_empty() && path.to_str().is_some()
}

/// Adds `path` at `at` (the end when `None` or past it); false when it is
/// there already or cannot be saved.
pub fn add(list: &mut Vec<Favorite>, path: &Path, at: Option<usize>) -> bool {
    if !storable(path) || list.iter().any(|f| f.path == path) {
        return false;
    }
    let at = at.unwrap_or(list.len()).min(list.len());
    list.insert(at, Favorite::for_folder(path));
    true
}

pub fn remove(list: &mut Vec<Favorite>, index: usize) -> Option<Favorite> {
    (index < list.len()).then(|| list.remove(index))
}

/// Renames; an empty or blank name keeps the old one.
pub fn rename(list: &mut [Favorite], index: usize, name: &str) -> bool {
    match (list.get_mut(index), clean_name(name)) {
        (Some(favorite), Some(name)) => {
            favorite.name = name;
            true
        }
        _ => false,
    }
}

pub fn set_icon(list: &mut [Favorite], index: usize, icon: PlaceIcon) -> bool {
    match list.get_mut(index) {
        Some(favorite) => {
            favorite.icon = icon;
            true
        }
        None => false,
    }
}

/// Moves the favorite at `from` so it lands before the one now at `to`
/// (`to` = len puts it last): the slot a drop line points at.
pub fn move_to(list: &mut Vec<Favorite>, from: usize, to: usize) -> bool {
    if from >= list.len() || to > list.len() || to == from || to == from + 1 {
        return false;
    }
    let favorite = list.remove(from);
    let to = if to > from { to - 1 } else { to };
    list.insert(to, favorite);
    true
}

/// Trimmed, single line, at most [`NAME_MAX`] characters; `None` when blank.
pub fn clean_name(name: &str) -> Option<String> {
    let line: String = name.split(['\n', '\r']).next().unwrap_or_default().trim().chars().take(NAME_MAX).collect();
    let line = line.trim_end().to_string();
    (!line.is_empty()).then_some(line)
}

/// What a hand-edited list may have broken: the same folder twice, a blank
/// or overlong name.
pub fn clamped(list: Vec<Favorite>) -> Vec<Favorite> {
    let mut out: Vec<Favorite> = Vec::with_capacity(list.len());
    for mut favorite in list {
        if !storable(&favorite.path) || out.iter().any(|f| f.path == favorite.path) {
            continue;
        }
        favorite.name = clean_name(&favorite.name).unwrap_or_else(|| Favorite::for_folder(&favorite.path).name);
        out.push(favorite);
    }
    out
}

/// Reads `favorites` without failing the whole config: an entry whose icon
/// this build does not know keeps its folder icon, one without a path is
/// dropped, and a value that is not a list reads as never edited.
pub fn lenient<'de, D: serde::Deserializer<'de>>(deserializer: D) -> Result<Option<Vec<Favorite>>, D::Error> {
    let value = Option::<toml::Value>::deserialize(deserializer)?;
    let Some(toml::Value::Array(values)) = value else { return Ok(None) };
    Ok(Some(values.into_iter().filter_map(read_one).collect()))
}

fn read_one(value: toml::Value) -> Option<Favorite> {
    if let Ok(favorite) = value.clone().try_into::<Favorite>() {
        return Some(favorite);
    }
    let table = value.as_table()?;
    let path = PathBuf::from(table.get("path")?.as_str()?);
    let mut favorite = Favorite::for_folder(&path);
    if let Some(name) = table.get("name").and_then(|n| n.as_str()) {
        favorite.name = name.to_owned();
    }
    Some(favorite)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn list(names: &[&str]) -> Vec<Favorite> {
        names.iter().map(|n| Favorite::for_folder(&PathBuf::from(format!("/f/{n}")))).collect()
    }

    fn names(list: &[Favorite]) -> Vec<&str> {
        list.iter().map(|f| f.name.as_str()).collect()
    }

    #[test]
    fn defaults_until_saved() {
        let defaults = vec![Place::new("Videos", PathBuf::from("/h/Vídeos"), PlaceIcon::Videos)];
        let shown = resolve(None, &defaults);
        assert_eq!(shown, vec![Favorite { path: "/h/Vídeos".into(), name: "Videos".into(), icon: PlaceIcon::Videos }]);
        assert!(resolve(Some(&[]), &defaults).is_empty());
    }

    #[test]
    fn adds_once_where_dropped() {
        let mut l = list(&["a", "b"]);
        assert!(add(&mut l, Path::new("/x/Frieren"), Some(1)));
        assert_eq!(names(&l), ["a", "Frieren", "b"]);
        assert_eq!(l[1].icon, PlaceIcon::Folder);
        assert!(!add(&mut l, Path::new("/x/Frieren"), None));
        assert!(add(&mut l, Path::new("/x/Work"), Some(99)));
        assert_eq!(names(&l), ["a", "Frieren", "b", "Work"]);
    }

    #[test]
    fn moves_to_the_slot_before_the_target() {
        let mut l = list(&["a", "b", "c", "d"]);
        assert!(move_to(&mut l, 0, 3));
        assert_eq!(names(&l), ["b", "c", "a", "d"]);
        assert!(move_to(&mut l, 3, 0));
        assert_eq!(names(&l), ["d", "b", "c", "a"]);
        assert!(move_to(&mut l, 1, 4));
        assert_eq!(names(&l), ["d", "c", "a", "b"]);
        // Onto itself or the slot right after it: nothing moves.
        assert!(!move_to(&mut l, 1, 1));
        assert!(!move_to(&mut l, 1, 2));
        assert!(!move_to(&mut l, 9, 0));
    }

    #[test]
    fn renames_cleanly_and_keeps_blank_out() {
        let mut l = list(&["a"]);
        assert!(rename(&mut l, 0, "  Frieren \nsegunda linha"));
        assert_eq!(l[0].name, "Frieren");
        assert!(!rename(&mut l, 0, "   "));
        assert_eq!(l[0].name, "Frieren");
        assert!(rename(&mut l, 0, &"x".repeat(80)));
        assert_eq!(l[0].name.chars().count(), NAME_MAX);
    }

    #[test]
    fn icon_and_remove() {
        let mut l = list(&["a", "b"]);
        assert!(set_icon(&mut l, 1, PlaceIcon::Tv));
        assert_eq!(l[1].icon, PlaceIcon::Tv);
        assert_eq!(remove(&mut l, 0).map(|f| f.name), Some("a".into()));
        assert!(remove(&mut l, 5).is_none());
    }

    #[test]
    fn a_name_toml_cannot_hold_is_never_added() {
        use std::os::unix::ffi::OsStrExt;
        let mut l = list(&["a"]);
        let latin1 = Path::new(std::ffi::OsStr::from_bytes(b"/f/Relat\xf3rios"));
        assert!(!add(&mut l, latin1, None));
        assert_eq!(l.len(), 1);
    }

    #[test]
    fn clamped_drops_repeats_and_names_blanks() {
        let mut l = list(&["a", "a"]);
        l.push(Favorite { path: "/f/c".into(), name: " ".into(), icon: PlaceIcon::Star });
        l.push(Favorite { path: "".into(), name: "x".into(), icon: PlaceIcon::Star });
        let l = clamped(l);
        assert_eq!(names(&l), ["a", "c"]);
    }
}
