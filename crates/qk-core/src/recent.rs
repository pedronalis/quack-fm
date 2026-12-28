//! Read-only GTK recent-file bookmarks, and Quack's own list of items taken
//! out of Recents. Call from a worker: existence checks do IO.
use std::collections::HashMap;
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::path::PathBuf;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

#[derive(Clone, Debug)]
pub struct RecentItem {
    pub path: PathBuf,
    pub visited: SystemTime,
    pub app: Option<String>,
}

/// Local, existing bookmarks in visit order, with at most one row per path.
/// XML entities are decoded before URI bytes; external entities are not resolved.
pub fn parse_xbel(text: &str) -> Vec<RecentItem> {
    let Ok(doc) = roxmltree::Document::parse(text) else { return Vec::new() };
    if !doc.root_element().has_tag_name("xbel") { return Vec::new(); }
    let mut items: Vec<_> = doc.root_element().children().filter(|n| n.has_tag_name("bookmark"))
        .filter_map(|bookmark| {
            let path = crate::paths::uri_to_path(bookmark.attribute("href")?)?;
            let visited = ["visited", "modified", "added"].into_iter()
                .filter_map(|name| bookmark.attribute(name))
                .find_map(|date| chrono::DateTime::parse_from_rfc3339(date).ok())?;
            if !path.exists() { return None; }
            let app = bookmark.descendants()
                .find(|n| n.has_tag_name(("http://www.freedesktop.org/standards/desktop-bookmarks", "application")))
                .and_then(|n| n.attribute("name")).map(str::to_owned);
            Some(RecentItem { path, visited: visited.into(), app })
        }).collect();
    items.sort_by_key(|item| std::cmp::Reverse(item.visited));
    let mut seen = std::collections::HashSet::new();
    items.retain(|item| seen.insert(item.path.clone()));
    items.truncate(200);
    items
}

/// Most items the hidden list keeps; the oldest hidings drop off first.
pub const HIDDEN_KEPT: usize = 200;

/// The hidden list: each path with when it was hidden. A record is
/// `<unix seconds>\0<raw path bytes>\0`, so any file name survives. A broken
/// record is skipped, and so is a last one cut short; a path hidden twice
/// keeps the later time.
pub fn parse_hidden(bytes: &[u8]) -> HashMap<PathBuf, SystemTime> {
    let mut hidden = HashMap::new();
    let whole = bytes.iter().rposition(|&b| b == 0).map_or(0, |end| end + 1);
    let mut fields = bytes[..whole].split(|&b| b == 0);
    while let (Some(secs), Some(path)) = (fields.next(), fields.next()) {
        let Some(secs) = std::str::from_utf8(secs).ok().and_then(|s| s.parse::<u64>().ok()) else { continue };
        if path.first() != Some(&b'/') { continue; }
        let Some(at) = UNIX_EPOCH.checked_add(Duration::from_secs(secs)) else { continue };
        let path = PathBuf::from(std::ffi::OsString::from_vec(path.to_vec()));
        hidden.entry(path).and_modify(|t: &mut SystemTime| *t = (*t).max(at)).or_insert(at);
    }
    hidden
}

/// The newest [`HIDDEN_KEPT`] records, newest first. Times round up to the
/// second, so a visit made before the hiding never outlives it.
pub fn encode_hidden(hidden: &HashMap<PathBuf, SystemTime>) -> Vec<u8> {
    let mut records: Vec<(u64, &PathBuf)> = hidden.iter().map(|(path, at)| {
        let since = at.duration_since(UNIX_EPOCH).unwrap_or_default();
        (since.as_secs() + u64::from(since.subsec_nanos() > 0), path)
    }).collect();
    records.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(b.1)));
    records.truncate(HIDDEN_KEPT);
    let mut out = Vec::new();
    for (secs, path) in records {
        out.extend_from_slice(secs.to_string().as_bytes());
        out.push(0);
        out.extend_from_slice(path.as_os_str().as_bytes());
        out.push(0);
    }
    out
}

/// Whether the hidden list still covers this visit: only a later one brings it back.
pub fn is_hidden(hidden: &HashMap<PathBuf, SystemTime>, item: &RecentItem) -> bool {
    hidden.get(&item.path).is_some_and(|at| item.visited <= *at)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::paths::path_to_uri;

    #[test]
    fn hidden_list_round_trips_raw_bytes_and_newlines() {
        let raw = PathBuf::from(std::ffi::OsString::from_vec(b"/d/raw-\xff.txt".to_vec()));
        let newline = PathBuf::from("/d/two\nlines.txt");
        let at = UNIX_EPOCH + Duration::from_secs(1_800_000_000);
        let hidden = HashMap::from([(raw.clone(), at), (newline.clone(), at + Duration::from_secs(5))]);
        let bytes = encode_hidden(&hidden);
        assert_eq!(parse_hidden(&bytes), hidden);
        // Newest first.
        assert!(bytes.starts_with(b"1800000005\0/d/two\nlines.txt\0"));
    }

    #[test]
    fn hidden_list_skips_broken_records_keeps_the_later_time_and_the_newest_200() {
        let bytes = b"10\x00/a\x00x\x00/b\x00 20\x00/c\x0030\x00/a\x005\x00relative\x0040\x00/cut";
        let hidden = parse_hidden(bytes);
        assert_eq!(hidden.len(), 1);
        assert_eq!(hidden[&PathBuf::from("/a")], UNIX_EPOCH + Duration::from_secs(30));

        let many: HashMap<_, _> = (0..250u64)
            .map(|n| (PathBuf::from(format!("/f/{n}")), UNIX_EPOCH + Duration::from_secs(n)))
            .collect();
        let kept = parse_hidden(&encode_hidden(&many));
        assert_eq!(kept.len(), HIDDEN_KEPT);
        assert!(kept.contains_key(&PathBuf::from("/f/249")));
        assert!(!kept.contains_key(&PathBuf::from("/f/49")));
        // A hiding in the middle of a second rounds up.
        let half = UNIX_EPOCH + Duration::from_millis(7_500);
        let item = RecentItem { path: "/h".into(), visited: half, app: None };
        assert!(is_hidden(&parse_hidden(&encode_hidden(&HashMap::from([(item.path.clone(), half)]))), &item));
    }

    #[test]
    fn parses_local_existing_files_with_accents_and_xml_entities_newest_first() {
        let dir = tempfile::tempdir().unwrap();
        let old = dir.path().join("Relatório & revisão.txt");
        let new = dir.path().join("ação.txt");
        std::fs::write(&old, b"old").unwrap();
        std::fs::write(&new, b"new").unwrap();
        let xbel = format!(r#"<?xml version="1.0"?><xbel xmlns:bookmark="http://www.freedesktop.org/standards/desktop-bookmarks">
          <bookmark href="{}" visited="2026-10-20T12:00:00Z"><info><metadata><bookmark:applications><bookmark:application name="Editor &amp; Notas"/></bookmark:applications></metadata></info></bookmark>
          <bookmark href="https://example.org/" visited="2026-10-22T12:00:00Z"/>
          <bookmark href="{}" visited="2026-10-21T12:00:00.123456Z"/>
          <bookmark href="{}" visited="2026-10-23T12:00:00Z"/>
        </xbel>"#, path_to_uri(&old), path_to_uri(&new), path_to_uri(&dir.path().join("apagado.txt")));
        let items = parse_xbel(&xbel);
        assert_eq!(items.len(), 2);
        assert_eq!(items[0].path, new);
        assert_eq!(items[1].path, old);
        assert!(items[0].visited > items[1].visited);
        assert_eq!(items[1].app.as_deref(), Some("Editor & Notas"));
    }

    #[test]
    fn preserves_raw_path_bytes_deduplicates_and_limits_after_sorting() {
        use std::os::unix::ffi::OsStringExt;
        let dir = tempfile::tempdir().unwrap();
        let raw = dir.path().join(std::ffi::OsString::from_vec(b"raw-\xff.txt".to_vec()));
        std::fs::write(&raw, b"raw").unwrap();
        let mut xbel = format!(r#"<xbel><bookmark href="{}" visited="2026-10-22T12:00:00Z"/><bookmark href="{}" visited="2026-10-20T12:00:00Z"/>"#, path_to_uri(&raw), path_to_uri(&raw));
        for n in 0..205 {
            let file = dir.path().join(format!("{n}.txt"));
            std::fs::write(&file, b"x").unwrap();
            xbel.push_str(&format!(r#"<bookmark href="{}" visited="2026-10-21T12:00:00Z"/>"#, path_to_uri(&file)));
        }
        xbel.push_str("</xbel>");
        let items = parse_xbel(&xbel);
        assert_eq!(items.len(), 200);
        assert_eq!(items[0].path, raw);
        assert_eq!(items.iter().filter(|i| i.path == raw).count(), 1);
    }

    #[test]
    fn handles_fallback_dates_and_rejects_invalid_documents_and_remote_hosts() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("ok.txt");
        std::fs::write(&file, b"x").unwrap();
        let uri = path_to_uri(&file);
        let items = parse_xbel(&format!(r#"<xbel><bookmark href="{uri}" visited="invalid" modified="2026-10-21T09:00:00-03:00"/><bookmark href="file://remote{0}" visited="2026-10-22T12:00:00Z"/><bookmark href="{uri}"/></xbel>"#, file.display()));
        assert_eq!(items.len(), 1);
        let expected: SystemTime = chrono::DateTime::parse_from_rfc3339("2026-10-21T12:00:00Z").unwrap().into();
        assert_eq!(items[0].visited, expected);
        assert!(parse_xbel("<xbel><bookmark").is_empty());
        assert!(parse_xbel("<other/>").is_empty());
    }
}
