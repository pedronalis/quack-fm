//! Shared MIME ancestry and data directories, also used for default apps.

use std::collections::HashMap;
use std::path::PathBuf;

/// Parent types (`subclasses`) and canonical names (`aliases`), so a type
/// with no app of its own borrows its parent's: a C source opens like text.
#[derive(Default)]
pub struct Lineage {
    parents: HashMap<String, Vec<String>>,
    aliases: HashMap<String, String>,
}

impl Lineage {
    /// Read the shared MIME database on a worker, never on the UI thread.
    pub fn load() -> Self {
        let mut lineage = Lineage::default();
        for dir in data_dirs() {
            let subclasses = std::fs::read_to_string(dir.join("mime/subclasses")).unwrap_or_default();
            let aliases = std::fs::read_to_string(dir.join("mime/aliases")).unwrap_or_default();
            lineage.merge(&subclasses, &aliases);
        }
        lineage
    }

    pub(crate) fn merge(&mut self, subclasses: &str, aliases: &str) {
        for (child, parent) in pairs(subclasses) {
            let parents = self.parents.entry(child.to_string()).or_default();
            if !parents.iter().any(|p| p == parent) {
                parents.push(parent.to_string());
            }
        }
        for (alias, canonical) in pairs(aliases) {
            self.aliases.entry(alias.to_string()).or_insert_with(|| canonical.to_string());
        }
    }

    /// Picker MIME matching includes implicit octet-stream ancestry and type wildcards.
    /// Unlike `chain`, this does not discard the generic "all files" type.
    pub fn is_a(&self, mime: &str, pattern: &str) -> bool {
        let pattern = self.aliases.get(pattern).map_or(pattern, String::as_str);
        if mime == pattern || matches!(pattern, "application/octet-stream" | "*/*") {
            return true;
        }
        self.chain(mime).iter().any(|ancestor| {
            ancestor == pattern
                || pattern
                    .strip_suffix("/*")
                    .is_some_and(|group| ancestor.split_once('/').is_some_and(|(kind, _)| kind == group))
        })
    }

    /// `mime` itself, then its ancestors nearest first; every `text/*` ends
    /// in `text/plain`. Never `application/octet-stream`: "any app" is no answer.
    pub fn chain(&self, mime: &str) -> Vec<String> {
        let start = self.aliases.get(mime).map_or(mime, String::as_str).to_string();
        let mut chain = vec![start];
        let mut i = 0;
        while i < chain.len() && chain.len() < 16 {
            let parents = self.parents.get(&chain[i]).cloned().unwrap_or_default();
            for parent in parents {
                if !chain.contains(&parent) {
                    chain.push(parent);
                }
            }
            i += 1;
        }
        if chain[0].starts_with("text/") && !chain.iter().any(|m| m == "text/plain") {
            chain.push("text/plain".to_string());
        }
        chain.retain(|m| m != "application/octet-stream");
        chain
    }
}

fn pairs(text: &str) -> impl Iterator<Item = (&str, &str)> {
    text.lines().filter(|l| !l.starts_with('#')).filter_map(|l| l.split_once(' '))
}

/// `$XDG_DATA_HOME`, then `$XDG_DATA_DIRS`, then the system flatpak
/// exports, each once.
pub fn data_dirs() -> Vec<PathBuf> {
    let home = std::env::var_os("HOME").map(PathBuf::from).unwrap_or_default();
    let data_home =
        std::env::var_os("XDG_DATA_HOME").map(PathBuf::from).unwrap_or_else(|| home.join(".local/share"));
    let dirs = std::env::var("XDG_DATA_DIRS").unwrap_or_else(|_| "/usr/local/share:/usr/share".to_string());
    let mut out: Vec<PathBuf> = Vec::new();
    let all = std::iter::once(data_home)
        .chain(dirs.split(':').filter(|d| !d.is_empty()).map(PathBuf::from))
        .chain([PathBuf::from("/var/lib/flatpak/exports/share")]);
    for dir in all {
        // "/usr/share/" and "/usr/share" are the same directory.
        let dir: PathBuf = dir.components().collect();
        if !out.contains(&dir) {
            out.push(dir);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn types_borrow_their_parents_app() {
        let mut lineage = Lineage::default();
        lineage.parents.insert("text/x-csrc".into(), vec!["text/plain".into()]);
        lineage.parents.insert(
            "application/x-shellscript".into(),
            vec!["text/plain".into(), "application/x-executable".into()],
        );
        lineage.aliases.insert("text/x-c".into(), "text/x-csrc".into());
        assert_eq!(lineage.chain("text/x-c"), ["text/x-csrc", "text/plain"]);
        assert_eq!(lineage.chain("text/x-log"), ["text/x-log", "text/plain"]);
        assert_eq!(lineage.chain("image/png"), ["image/png"]);
        assert_eq!(lineage.chain("application/x-shellscript")[1], "text/plain");
    }
}
