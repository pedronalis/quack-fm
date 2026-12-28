//! Path plumbing: `~` expansion, `file://` URIs for the clipboard, and the
//! percent-encoding used by the FreeDesktop trash spec.

use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::path::{Path, PathBuf};

use crate::places::home;

fn expand_home_vars(input: &str, home: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut rest = input;
    while let Some(at) = rest.find('$') {
        out.push_str(&rest[..at]);
        let after = &rest[at + 1..];
        if let Some(tail) = after.strip_prefix("{HOME}") {
            out.push_str(home);
            rest = tail;
        } else if let Some(tail) = after.strip_prefix("HOME") {
            let boundary = tail.chars().next().is_none_or(|c| !c.is_ascii_alphanumeric() && c != '_');
            if boundary {
                out.push_str(home);
                rest = tail;
            } else {
                out.push_str("$HOME");
                rest = tail;
            }
        } else {
            out.push('$');
            rest = after;
        }
    }
    out.push_str(rest);
    out
}

/// `~`, `~/x` and `$HOME/x` become absolute paths. Anything else is taken as is.
pub fn expand(input: &str) -> PathBuf {
    let trimmed = input.trim();
    let home_str = home().to_string_lossy().into_owned();

    if trimmed == "~" {
        return home();
    }
    if let Some(rest) = trimmed.strip_prefix("~/") {
        return home().join(rest);
    }
    if let Some(rest) = trimmed.strip_prefix("$HOME/") {
        return home().join(rest);
    }
    PathBuf::from(expand_home_vars(trimmed, &home_str))
}

fn is_unreserved(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~' | b'/')
}

/// Percent-encodes everything that is not unreserved, keeping `/` intact.
pub fn percent_encode(input: &str) -> String {
    percent_encode_bytes(input.as_bytes())
}

/// Like [`percent_encode`], for names that are not UTF-8.
pub fn percent_encode_bytes(input: &[u8]) -> String {
    let mut out = String::with_capacity(input.len());
    for byte in input {
        if is_unreserved(*byte) {
            out.push(*byte as char);
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

pub fn percent_decode(input: &str) -> String {
    String::from_utf8_lossy(&percent_decode_bytes(input)).into_owned()
}

/// The raw bytes behind a percent-encoded path, valid UTF-8 or not.
pub fn percent_decode_bytes(input: &str) -> Vec<u8> {
    let bytes = input.as_bytes();
    let mut out: Vec<u8> = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'%' && index + 2 < bytes.len() {
            let (hi, lo) = (bytes[index + 1], bytes[index + 2]);
            if hi.is_ascii_hexdigit() && lo.is_ascii_hexdigit() {
                if let Ok(value) = u8::from_str_radix(std::str::from_utf8(&bytes[index + 1..index + 3]).unwrap_or(""), 16) {
                    out.push(value);
                    index += 3;
                    continue;
                }
            }
        }
        out.push(bytes[index]);
        index += 1;
    }
    out
}

pub fn path_to_uri(path: &Path) -> String {
    format!("file://{}", percent_encode_bytes(path.as_os_str().as_bytes()))
}

pub fn uri_to_path(uri: &str) -> Option<PathBuf> {
    let rest = uri.trim().strip_prefix("file://")?;
    // Only a local absolute URI may name a local file.
    let rest = if rest.len() >= 10 && rest[..10].eq_ignore_ascii_case("localhost/") {
        &rest["localhost".len()..]
    } else {
        rest
    };
    if !rest.starts_with('/') { return None; }
    let bytes = percent_decode_bytes(rest);
    if !bytes.starts_with(b"/") || bytes.contains(&0) { return None; }
    Some(PathBuf::from(std::ffi::OsString::from_vec(bytes)))
}

/// `text/uri-list` payload: one URI per line.
pub fn build_uri_list(paths: &[PathBuf]) -> String {
    let mut out = String::new();
    for path in paths {
        out.push_str(&path_to_uri(path));
        out.push_str("\r\n");
    }
    out
}

/// `x-special/gnome-copied-files` payload: an action line, then URIs.
pub fn build_gnome_copied_files(paths: &[PathBuf], cut: bool) -> String {
    let mut out = String::from(if cut { "cut\n" } else { "copy\n" });
    for path in paths {
        out.push_str(&path_to_uri(path));
        out.push('\n');
    }
    out
}

pub fn parse_uri_list(payload: &str) -> Vec<PathBuf> {
    payload
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty() && !line.starts_with('#'))
        .filter_map(uri_to_path)
        .collect()
}

/// Reads both clipboard payload shapes we publish.
pub fn parse_gnome_copied_files(payload: &str) -> (Vec<PathBuf>, bool) {
    let mut lines = payload.lines().map(str::trim).filter(|l| !l.is_empty());
    let cut = lines.next().map(|line| line == "cut").unwrap_or(false);
    let paths = lines.filter_map(uri_to_path).collect();
    (paths, cut)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn expands_home_forms() {
        let here = home();
        assert_eq!(expand("~"), here);
        assert_eq!(expand("~/dev"), here.join("dev"));
        assert_eq!(expand("  ~/x/y  "), here.join("x/y"));
        assert_eq!(expand("/tmp"), PathBuf::from("/tmp"));
    }

    #[test]
    fn encodes_and_decodes_paths() {
        let encoded = percent_encode("/home/ana/Área de trabalho/100% ok");
        assert!(encoded.starts_with("/home/ana/"));
        assert!(encoded.contains("%20"));
        assert!(encoded.contains("%C3%81"));
        assert_eq!(percent_decode(&encoded), "/home/ana/Área de trabalho/100% ok");
    }

    #[test]
    fn uri_roundtrip() {
        let path = PathBuf::from("/home/ana/Área de trabalho/nota #1.txt");
        let uri = path_to_uri(&path);
        assert!(uri.starts_with("file:///home/"));
        assert_eq!(uri_to_path(&uri), Some(path));
    }

    #[test]
    fn builds_and_parses_uri_lists() {
        let paths = vec![PathBuf::from("/tmp/a b.txt"), PathBuf::from("/tmp/ç.txt")];
        let payload = build_uri_list(&paths);
        assert!(payload.ends_with("\r\n"));
        assert_eq!(parse_uri_list(&payload), paths);
    }

    #[test]
    fn parses_gnome_copied_files_with_action() {
        let payload = build_gnome_copied_files(&[PathBuf::from("/tmp/a.txt")], true);
        let (paths, cut) = parse_gnome_copied_files(&payload);
        assert!(cut);
        assert_eq!(paths, vec![PathBuf::from("/tmp/a.txt")]);
    }

    #[test]
    fn ignores_comments_and_blank_lines() {
        let payload = "# comentário\r\n\r\nfile:///tmp/a.txt\r\n";
        assert_eq!(parse_uri_list(payload), vec![PathBuf::from("/tmp/a.txt")]);
    }
}
