//! File-picker wire types and filtering, independent of the UI and D-Bus.

use std::ffi::OsStr;
use std::os::unix::ffi::OsStrExt;
use std::path::Path;
use std::sync::OnceLock;

use serde::{Deserialize, Serialize};

use crate::mime::Lineage;

/// Raw Unix path bytes. JSON represents these as arrays of numbers, not text.
pub type Bytes = Vec<u8>;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum PickMode {
    Open,
    Save,
    SaveFiles,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PickRequest {
    pub mode: PickMode,
    pub title: String,
    pub accept_label: Option<String>,
    pub multiple: bool,
    pub directory: bool,
    pub filters: Vec<Filter>,
    pub current_filter: Option<usize>,
    pub choices: Vec<Choice>,
    pub current_name: Option<String>,
    pub current_folder: Option<Bytes>,
    pub current_file: Option<Bytes>,
    pub files: Vec<Bytes>,
    pub parent_window: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PickResult {
    pub response: u32,
    pub paths: Vec<Bytes>,
    pub choices: Vec<(String, String)>,
    pub filter: Option<usize>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Filter {
    pub name: String,
    pub patterns: Vec<Pattern>,
}

/// Portal pattern kinds 0 (glob) and 1 (MIME), translated by the portal layer.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Pattern {
    Glob(String),
    Mime(String),
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Choice {
    pub id: String,
    pub label: String,
    /// An empty list denotes a checkbox with a "true" or "false" default.
    pub options: Vec<(String, String)>,
    pub default: String,
}

/// Whether any pattern accepts this file name or its known MIME type.
/// Run on a worker: the first MIME ancestry query reads the shared MIME database.
/// Directories must bypass this check in the listing worker.
pub fn matches(filter: &Filter, name: &OsStr, mime: Option<&str>) -> bool {
    static LINEAGE: OnceLock<Lineage> = OnceLock::new();
    let mut folded_name = None;
    filter.patterns.iter().any(|pattern| match pattern {
        Pattern::Glob(glob) => glob_match(
            &fold_units(glob.as_bytes()),
            folded_name.get_or_insert_with(|| fold_units(name.as_bytes())),
        ),
        Pattern::Mime(pattern) => {
            mime.is_some_and(|mime| mime == pattern || LINEAGE.get_or_init(Lineage::load).is_a(mime, pattern))
        }
    })
}

/// Select by pattern: the typed text as a glob; without a wildcard it
/// matches anywhere in the name ("vol" is `*vol*`).
pub fn select_filter(text: &str) -> Filter {
    let glob = if text.contains(['*', '?', '[']) { text.to_string() } else { format!("*{text}*") };
    Filter { name: String::new(), patterns: vec![Pattern::Glob(glob)] }
}

/// Suggest the first concrete `*.ext` suffix, changing only the last extension.
/// This is the UTF-8 editable name, never a roundtrip for a raw filesystem path.
pub fn swap_extension(name: &str, filter: &Filter) -> String {
    let extension = filter.patterns.iter().find_map(|pattern| {
        let Pattern::Glob(glob) = pattern else {
            return None;
        };
        let extension = glob.strip_prefix("*.")?;
        (!extension.split('.').any(str::is_empty)
            && !extension.chars().any(|c| matches!(c, '*' | '?' | '[' | ']' | '/' | '\\' | '\0')))
        .then_some(extension)
    });
    let Some(extension) = extension else {
        return name.to_string();
    };
    if name.to_lowercase().ends_with(&format!(".{}", extension.to_lowercase())) {
        return name.to_string();
    }
    // Both operands are UTF-8; set_extension cannot introduce invalid bytes.
    Path::new(name).with_extension(extension).into_os_string().into_string().expect("UTF-8 editable name")
}

/// Unicode scalars folded to lowercase; invalid bytes remain distinct units
/// above the Unicode range, so no real character can match them by accident.
fn fold_units(bytes: &[u8]) -> Vec<u32> {
    let mut units = Vec::new();
    for chunk in bytes.utf8_chunks() {
        // Simple lowercase keeps one unit per character, including U+0130.
        units.extend(chunk.valid().chars().map(|c| u32::from(c.to_lowercase().next().unwrap_or(c))));
        units.extend(chunk.invalid().iter().map(|&byte| 0x11_0000 + u32::from(byte)));
    }
    units
}

/// Shell-style glob matching with a single backtracking point for the last `*`.
fn glob_match(pattern: &[u32], name: &[u32]) -> bool {
    let (mut p, mut n) = (0, 0);
    let mut star = None;
    while n < name.len() {
        if p < pattern.len() {
            match char::from_u32(pattern[p]) {
                Some('*') => {
                    star = Some((p, n));
                    p += 1;
                    continue;
                }
                Some('?') => {
                    p += 1;
                    n += 1;
                    continue;
                }
                Some('[') => {
                    if let Some((matched, next)) = class_match(&pattern[p..], name[n]) {
                        if matched {
                            p += next;
                            n += 1;
                            continue;
                        }
                    } else if name[n] == u32::from(b'[') {
                        p += 1;
                        n += 1;
                        continue;
                    }
                }
                _ if pattern[p] == name[n] => {
                    p += 1;
                    n += 1;
                    continue;
                }
                _ => {}
            }
        }
        match star {
            Some((sp, sn)) => {
                p = sp + 1;
                n = sn + 1;
                star = Some((sp, sn + 1));
            }
            None => return false,
        }
    }
    pattern[p..].iter().all(|&c| c == u32::from(b'*'))
}

fn class_match(pattern: &[u32], c: u32) -> Option<(bool, usize)> {
    let mut i = 1;
    let negated = pattern.get(i).is_some_and(|&c| matches!(char::from_u32(c), Some('!' | '^')));
    if negated {
        i += 1;
    }
    let mut matched = false;
    let mut first = true;
    loop {
        let &start = pattern.get(i)?;
        if start == u32::from(b']') && !first {
            return Some((matched != negated, i + 1));
        }
        first = false;
        if pattern.get(i + 1) == Some(&u32::from(b'-'))
            && pattern.get(i + 2).is_some_and(|&e| e != u32::from(b']'))
        {
            matched |= (start..=pattern[i + 2]).contains(&c);
            i += 3;
        } else {
            matched |= start == c;
            i += 1;
        }
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_pattern_without_a_wildcard_matches_anywhere_in_the_name() {
        let pick = |text: &str, name: &str| matches(&select_filter(text), OsStr::new(name), None);
        assert!(pick("c*", "capa-volume-08.png"));
        assert!(pick("c*", "Contratos"), "no case");
        assert!(!pick("c*", "briefing.pdf"));
        assert!(pick("vol", "capa-volume-08.png"));
        assert!(pick("*.png", "capa.PNG"));
        assert!(!pick("*.png", "capa.png.txt"));
    }

    use std::ffi::OsString;
    use std::os::unix::ffi::{OsStrExt, OsStringExt};
    use std::path::PathBuf;

    use super::*;

    fn filter(patterns: Vec<Pattern>) -> Filter {
        Filter { name: "Files".into(), patterns }
    }

    fn glob(pattern: &str) -> Filter {
        filter(vec![Pattern::Glob(pattern.into())])
    }

    #[test]
    fn requests_roundtrip_all_modes_and_raw_paths_as_json_arrays() {
        let path = PathBuf::from(OsString::from_vec(b"/tmp/nome-\xff.txt".to_vec()));
        let bytes = path.as_os_str().as_bytes().to_vec();
        for mode in [PickMode::Open, PickMode::Save, PickMode::SaveFiles] {
            let request = PickRequest {
                mode,
                title: "Escolher arquivo".into(),
                accept_label: Some("Select".into()),
                multiple: true,
                directory: false,
                filters: vec![filter(vec![
                    Pattern::Glob("*.txt".into()),
                    Pattern::Mime("text/plain".into()),
                ])],
                current_filter: Some(0),
                choices: vec![
                    Choice {
                        id: "hidden".into(),
                        label: "Ocultos".into(),
                        options: vec![],
                        default: "false".into(),
                    },
                    Choice {
                        id: "encoding".into(),
                        label: "Encoding".into(),
                        options: vec![("utf8".into(), "UTF-8".into())],
                        default: "utf8".into(),
                    },
                ],
                current_name: Some("ação.txt".into()),
                current_folder: Some(b"/tmp/\xfe".to_vec()),
                current_file: Some(bytes.clone()),
                files: vec![b"nome-\xff.txt".to_vec(), b"outro-\xfe.txt".to_vec()],
                parent_window: "wayland:test-handle".into(),
            };
            let json = serde_json::to_vec(&request).unwrap();
            let value: serde_json::Value = serde_json::from_slice(&json).unwrap();
            assert_eq!(
                value["current_file"],
                serde_json::json!([47, 116, 109, 112, 47, 110, 111, 109, 101, 45, 255, 46, 116, 120, 116])
            );
            let decoded: PickRequest = serde_json::from_slice(&json).unwrap();
            assert_eq!(decoded, request);
            assert_eq!(PathBuf::from(OsString::from_vec(decoded.current_file.unwrap())), path);
        }
    }

    #[test]
    fn results_roundtrip_responses_choices_and_invalid_utf8() {
        for response in [0, 1, 2] {
            let result = PickResult {
                response,
                paths: if response == 0 { vec![b"/tmp/\xff.txt".to_vec()] } else { vec![] },
                choices: vec![("hidden".into(), "true".into())],
                filter: Some(1),
            };
            let json = serde_json::to_vec(&result).unwrap();
            assert_eq!(serde_json::from_slice::<PickResult>(&json).unwrap(), result);
        }
        let json = br#"{"response":1,"paths":[],"choices":[],"filter":null}"#;
        assert_eq!(serde_json::from_slice::<PickResult>(json).unwrap().filter, None);
        assert!(serde_json::from_str::<Bytes>("[256]").is_err());
        assert!(serde_json::from_str::<Bytes>("[-1]").is_err());
        assert!(serde_json::from_str::<Bytes>(r#""/tmp/lossy""#).is_err());
    }

    #[test]
    fn globs_ignore_case_and_match_whole_names_without_losing_bytes() {
        let txt = glob("*.TXT");
        assert!(matches(&txt, OsStr::new("ação.txt"), None));
        assert!(matches(&txt, OsStr::from_bytes(b"nome-\xff.TxT"), None));
        assert!(!matches(&txt, OsStr::new("nota.txt.bak"), None));
        assert!(!matches(&txt, OsStr::new("nota.png"), None));
        assert!(matches(&glob("*"), OsStr::from_bytes(b"\xff"), None));
        assert!(!matches(&filter(vec![]), OsStr::new("nota.txt"), None));
        assert!(matches(
            &filter(vec![Pattern::Glob("*.jpg".into()), Pattern::Glob("*.png".into())]),
            OsStr::new("foto.PNG"),
            None
        ));
    }

    #[test]
    fn globs_support_unicode_questions_classes_and_star_backtracking() {
        for (pattern, name, expected) in [
            ("AÇÃO.*", "ação.txt", true),
            ("?.txt", "é.txt", true),
            ("?.txt", "İ.txt", true),
            ("[À-Ö]?.txt", "éa.txt", true),
            ("a*[0-9]?.txt", "abc3ç.TXT", true),
            ("a*[!0-9].txt", "abc3.txt", false),
            ("*.[ch]", "main.C", true),
            ("[abc", "[ABC", true),
            ("*.png", "", false),
            ("*", "", true),
            ("a**b*c", "abbbc", true),
        ] {
            assert_eq!(matches(&glob(pattern), OsStr::new(name), None), expected, "{pattern} / {name}");
        }
        assert!(matches(&glob("?.txt"), OsStr::from_bytes(b"\xff.txt"), None));
        assert!(!matches(&glob("�.txt"), OsStr::from_bytes(b"\xff.txt"), None));
    }

    #[test]
    fn mime_filters_match_exact_types_ancestors_and_wildcards() {
        assert!(matches(
            &filter(vec![Pattern::Mime("image/png".into())]),
            OsStr::new("blob"),
            Some("image/png")
        ));
        assert!(matches(
            &filter(vec![Pattern::Mime("text/plain".into())]),
            OsStr::new("code"),
            Some("text/x-csrc")
        ));
        assert!(matches(
            &filter(vec![Pattern::Mime("image/*".into())]),
            OsStr::new("photo"),
            Some("image/png")
        ));
        assert!(matches(
            &filter(vec![Pattern::Mime("application/octet-stream".into())]),
            OsStr::new("text"),
            Some("text/plain")
        ));
        assert!(!matches(
            &filter(vec![Pattern::Mime("image/png".into())]),
            OsStr::new("foto.png"),
            Some("text/plain")
        ));
        assert!(!matches(&filter(vec![Pattern::Mime("image/*".into())]), OsStr::new("foto.png"), None));
        assert!(matches(
            &filter(vec![Pattern::Mime("image/png".into()), Pattern::Glob("*.txt".into())]),
            OsStr::new("nota.txt"),
            None
        ));
    }

    #[test]
    fn mime_lineage_handles_aliases_multiple_parents_and_cycles() {
        let mut lineage = Lineage::default();
        lineage.merge(
            "application/x-child application/x-parent\napplication/x-child image/png\napplication/x-parent application/x-grandparent\napplication/x-grandparent application/x-child\n",
            "application/x-alias application/x-child\napplication/x-parent-alias application/x-parent\n",
        );
        assert!(lineage.is_a("application/x-alias", "application/x-grandparent"));
        assert!(lineage.is_a("application/x-alias", "application/x-parent-alias"));
        assert!(lineage.is_a("application/x-child", "image/*"));
        assert!(lineage.is_a("application/x-child", "application/octet-stream"));
        assert!(lineage.is_a("application/x-child", "*/*"));
        assert!(!lineage.is_a("application/x-child", "text/plain"));
        assert!(!lineage.is_a("image/png", "application/x-child"));
        assert_eq!(lineage.chain("application/x-child").len(), 4);
    }

    #[test]
    fn extensions_follow_first_concrete_glob_and_preserve_hidden_names() {
        let txt = filter(vec![
            Pattern::Mime("text/plain".into()),
            Pattern::Glob("*".into()),
            Pattern::Glob("*.txt".into()),
            Pattern::Glob("*.md".into()),
        ]);
        for (name, expected) in [
            ("nota.md", "nota.txt"),
            ("ação", "ação.txt"),
            (".config", ".config.txt"),
            (".config.old", ".config.txt"),
            ("nota.", "nota.txt"),
            ("", ""),
        ] {
            assert_eq!(swap_extension(name, &txt), expected);
        }
        assert_eq!(swap_extension("archive.zip", &glob("*.tar.gz")), "archive.tar.gz");
        assert_eq!(swap_extension("archive.tar.gz", &glob("*.tar.gz")), "archive.tar.gz");
        assert_eq!(swap_extension("NOTA.TXT", &txt), "NOTA.TXT");
        for pattern in ["*", "*.p?g", "*.[ch]", "*.*", "*.", "*/bad", "*.a/b", "*.a\0b"] {
            assert_eq!(swap_extension("ação.old", &glob(pattern)), "ação.old", "{pattern}");
        }
        assert_eq!(swap_extension("nota.old", &filter(vec![Pattern::Mime("text/plain".into())])), "nota.old");
    }
}
