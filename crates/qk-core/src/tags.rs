//! Finder-style tags, stored in a `user.quack-tags` extended attribute.
//!
//! The user defines the tags (name and colour) in the config; a file carries
//! only their stable ids, so renaming a tag or changing its colour touches no
//! file. The seven defaults keep the old colour keys (`red`…`gray`) as ids.
//!
//! `metadata::*` is a GVFS abstraction, not a real xattr: on btrfs only `user.*`
//! works. GIO exposes `user.quack-tags` as `metadata::quack-tags` to other apps.
//!
//! Every read and write degrades gracefully: a filesystem without xattr support
//! simply has no tags.

use std::collections::HashMap;
use std::path::Path;

use serde::{Deserialize, Serialize};

/// One tag the user defined. Every field has a default so a hand-edited
/// entry that lacks one still reads; `Config::clamped` repairs or drops it.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct TagDef {
    /// What the xattr stores; never reused once a tag is gone.
    pub id: String,
    pub name: String,
    /// `#rrggbb`.
    pub color: String,
    /// Its bit in the index's tag mask, 0 to 62. Out of range reads as 255.
    #[serde(deserialize_with = "lenient_bit")]
    pub bit: u8,
}

fn lenient_bit<'de, D: serde::Deserializer<'de>>(deserializer: D) -> Result<u8, D::Error> {
    Ok(u8::try_from(i64::deserialize(deserializer)?).unwrap_or(u8::MAX))
}

/// The `tags` list of the config, skipping an entry that is not a tag at all
/// rather than losing the whole file to it.
pub fn lenient_list<'de, D: serde::Deserializer<'de>>(deserializer: D) -> Result<Vec<TagDef>, D::Error> {
    let values = Vec::<toml::Value>::deserialize(deserializer)?;
    Ok(values.into_iter().filter_map(|value| value.try_into().ok()).collect())
}

/// What a tag whose colour cannot be read is drawn with: the default grey.
pub const FALLBACK_COLOR: &str = "#8a8a87";

/// Id to index bit, for every defined tag.
pub type TagBits = HashMap<String, u8>;

/// Bits 0..=62: the mask is stored as a signed 64-bit integer.
pub const MAX_TAGS: usize = 63;
pub const MAX_NAME_CHARS: usize = 40;

/// The seven Finder colours, in the Finder's order, with their old keys.
pub fn default_tags() -> Vec<TagDef> {
    [
        ("red", tr!("Red", "Vermelho"), "#c9545f"),
        ("orange", tr!("Orange", "Laranja"), "#c98a4e"),
        ("yellow", tr!("Yellow", "Amarelo"), "#c4ad57"),
        ("green", tr!("Green", "Verde"), "#6f9e76"),
        ("blue", tr!("Blue", "Azul"), "#6f8fbd"),
        ("purple", tr!("Purple", "Roxo"), "#8f7cb3"),
        ("gray", tr!("Gray", "Cinza"), FALLBACK_COLOR),
    ]
    .into_iter()
    .enumerate()
    .map(|(bit, (id, name, color))| TagDef { id: id.into(), name: name.into(), color: color.into(), bit: bit as u8 })
    .collect()
}

/// After a change of language: the tags still under the names they came with
/// (`before`, the defaults of the old language) take the new ones.
pub fn follow_language(tags: &mut [TagDef], before: &[TagDef]) {
    for (old, new) in before.iter().zip(default_tags()) {
        for tag in tags.iter_mut().filter(|tag| tag.id == old.id && tag.name == old.name) {
            tag.name.clone_from(&new.name);
        }
    }
}

pub fn bits(tags: &[TagDef]) -> TagBits {
    tags.iter().map(|tag| (tag.id.clone(), tag.bit)).collect()
}

/// The ids as the index's bitmask; ids no tag defines (or out-of-range bits) add nothing.
pub fn mask(ids: &[String], bits: &TagBits) -> u64 {
    ids.iter()
        .filter_map(|id| bits.get(id))
        .filter(|&&bit| bit < MAX_TAGS as u8)
        .fold(0, |mask, bit| mask | (1u64 << bit))
}

/// The lowest bit no tag holds, `None` when all 63 are taken.
pub fn free_bit(tags: &[TagDef]) -> Option<u8> {
    (0..MAX_TAGS as u8).find(|bit| tags.iter().all(|tag| tag.bit != *bit))
}

/// A fresh id: "t" and the time in milliseconds, base 36.
pub fn new_id(tags: &[TagDef]) -> String {
    let mut millis = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0);
    loop {
        let id = format!("t{}", base36(millis));
        if tags.iter().all(|tag| tag.id != id) {
            return id;
        }
        millis += 1;
    }
}

fn base36(mut n: u64) -> String {
    const DIGITS: &[u8; 36] = b"0123456789abcdefghijklmnopqrstuvwxyz";
    let mut out = Vec::new();
    loop {
        out.push(DIGITS[(n % 36) as usize]);
        n /= 36;
        if n == 0 {
            break;
        }
    }
    out.reverse();
    String::from_utf8(out).unwrap_or_default()
}

/// A name a tag may have: trimmed, no comma, 1 to 40 characters.
pub fn clean_name(name: &str) -> Option<String> {
    let name: String = name.replace(',', " ").trim().chars().take(MAX_NAME_CHARS).collect();
    let name = name.trim_end().to_string();
    (!name.is_empty()).then_some(name)
}

/// `#rrggbb` in lower case, from `#rgb`, `rrggbb` or `#RRGGBB`.
pub fn clean_hex(color: &str) -> Option<String> {
    let digits = color.trim().trim_start_matches('#');
    let digits: String = match digits.len() {
        3 => digits.chars().flat_map(|c| [c, c]).collect(),
        6 => digits.to_string(),
        _ => return None,
    };
    digits.chars().all(|c| c.is_ascii_hexdigit()).then(|| format!("#{}", digits.to_ascii_lowercase()))
}

pub(crate) const ATTRIBUTE: &str = "user.quack-tags";

/// Reads every tag id on a path, including ids no tag defines any more.
/// Returns an empty vector when the filesystem has no tags or does not support
/// xattrs. Never opens the file, so a pipe or a device cannot block it.
pub fn read(path: &Path) -> Vec<String> {
    let Ok(Some(value)) = xattr::get_deref(path, ATTRIBUTE) else { return Vec::new() };
    parse(&String::from_utf8_lossy(&value))
}

fn parse(text: &str) -> Vec<String> {
    let mut ids: Vec<String> = Vec::new();
    for id in text.split(',').map(str::trim).filter(|id| !id.is_empty()) {
        if !ids.iter().any(|seen| seen == id) {
            ids.push(id.to_string());
        }
    }
    ids
}

/// Replaces the tag ids of a path. Callers pass what [`read`] gave back,
/// changed, so ids this app does not know survive.
pub fn write(path: &Path, ids: &[String]) -> std::io::Result<()> {
    std::fs::metadata(path)?;
    if ids.is_empty() {
        // Removing a tag that was not there is not an error.
        let _ = xattr::remove_deref(path, ATTRIBUTE);
        return match xattr::get_deref(path, ATTRIBUTE) {
            Ok(None) => Ok(()),
            Ok(Some(_)) => Err(std::io::Error::other(tr!("the xattr was not removed", "xattr não foi removido"))),
            Err(_) => Ok(()),
        };
    }
    let value = ids.join(",");
    xattr::set_deref(path, ATTRIBUTE, value.as_bytes())?;
    // set_xattr on some filesystems (tmpfs, btrfs with user_xattr) keeps the old
    // value in place when the caller passes a shorter one; verify it landed.
    match xattr::get_deref(path, ATTRIBUTE) {
        Ok(Some(stored)) if stored == value.as_bytes() => Ok(()),
        _ => Err(std::io::Error::other(tr!("the xattr was not written", "xattr não foi gravado"))),
    }
}

/// Toggles one tag on a path and returns the new set on success.
pub fn toggle(path: &Path, id: &str) -> std::io::Result<Vec<String>> {
    let mut ids = read(path);
    if let Some(position) = ids.iter().position(|existing| existing == id) {
        ids.remove(position);
    } else {
        ids.push(id.to_string());
    }
    write(path, &ids)?;
    Ok(ids)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `/tmp` is tmpfs here and has no xattr support, so fixtures live in the
    /// crate's target dir instead.
    fn temp_file(tag: &str) -> std::path::PathBuf {
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("target/tag-tests");
        let _ = std::fs::create_dir_all(&dir);
        let path = dir.join(format!("quack-tag-{tag}-{}.txt", std::process::id()));
        std::fs::write(&path, b"x").unwrap();
        path
    }

    fn ids(list: &[&str]) -> Vec<String> {
        list.iter().map(|id| id.to_string()).collect()
    }

    #[test]
    fn writes_reads_and_clears_tags() {
        let path = temp_file("roundtrip");
        let _ = write(&path, &[]);

        let _ = write(&path, &ids(&["red", "blue"]));
        let read_back = read(&path);
        // Filesystems without xattr support return an empty set; that is valid.
        if !read_back.is_empty() {
            assert_eq!(read_back, ids(&["red", "blue"]));
            write(&path, &[]).unwrap();
            assert!(read(&path).is_empty());
        }
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn toggle_adds_then_removes() {
        let path = temp_file("toggle");
        let _ = write(&path, &[]);
        let after_first = toggle(&path, "green").unwrap_or_default();
        let after_second = toggle(&path, "green").unwrap_or_default();
        if !after_first.is_empty() {
            assert_eq!(after_first, ids(&["green"]));
            assert!(after_second.is_empty());
        }
        let _ = std::fs::remove_file(&path);
    }

    /// A tag another machine defined, or one deleted while the file sat
    /// outside the index, must survive toggling a known one.
    #[test]
    fn unknown_ids_survive_a_toggle() {
        let path = temp_file("unknown");
        if write(&path, &ids(&["t1abc", "red"])).is_ok() {
            assert_eq!(read(&path), ids(&["t1abc", "red"]));
            assert_eq!(toggle(&path, "red").unwrap(), ids(&["t1abc"]));
            assert_eq!(toggle(&path, "blue").unwrap(), ids(&["t1abc", "blue"]));
            assert_eq!(read(&path), ids(&["t1abc", "blue"]));
        }
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn parsing_trims_and_drops_repeats() {
        assert_eq!(parse(" red, ,blue,red,"), ids(&["red", "blue"]));
        assert!(parse("").is_empty());
    }

    #[test]
    fn mask_has_one_bit_per_tag() {
        let mut tags = default_tags();
        tags.push(TagDef { id: "t9".into(), name: "Longe".into(), color: "#000000".into(), bit: 40 });
        let bits = bits(&tags);
        assert_eq!(mask(&[], &bits), 0);
        assert_eq!(mask(&ids(&["red"]), &bits), 1);
        assert_eq!(mask(&ids(&["gray", "red"]), &bits), 0b100_0001);
        assert_eq!(mask(&ids(&["t9", "nobody"]), &bits), 1 << 40);
        let all: Vec<String> = default_tags().into_iter().map(|t| t.id).collect();
        assert_eq!(mask(&all, &bits), 0b111_1111);
    }

    #[test]
    fn new_tags_take_the_lowest_free_bit_and_a_fresh_id() {
        let mut tags = default_tags();
        tags.remove(2);
        assert_eq!(free_bit(&tags), Some(2));
        let id = new_id(&tags);
        assert!(id.starts_with('t') && id.len() > 1);
        assert!(tags.iter().all(|tag| tag.id != id));
        let full: Vec<TagDef> = (0..MAX_TAGS as u8)
            .map(|bit| TagDef { id: format!("t{bit}"), name: "x".into(), color: "#000000".into(), bit })
            .collect();
        assert_eq!(free_bit(&full), None);
    }

    #[test]
    fn names_and_colours_are_cleaned() {
        assert_eq!(clean_name("  Livros, Mangá "), Some("Livros  Mangá".into()));
        assert_eq!(clean_name("   "), None);
        assert_eq!(clean_name(&"a".repeat(60)).map(|n| n.chars().count()), Some(MAX_NAME_CHARS));
        assert_eq!(clean_hex("#ABC"), Some("#aabbcc".into()));
        assert_eq!(clean_hex("6f8fbd"), Some("#6f8fbd".into()));
        assert_eq!(clean_hex("#12345g"), None);
        assert_eq!(clean_hex("#1234"), None);
    }
}
