//! A .torrent's name, files, trackers and info hash, from its bencode.

use std::collections::BTreeMap;
use std::path::Path;

use qk_ui::{ArchiveEntry, PreviewBody, TorrentInfo};

use super::archive::MAX_ENTRIES;

pub const MAX_TRACKERS: usize = 256;

/// A .torrent is metadata: anything larger is not one.
const MAX_BYTES: u64 = 16 * 1024 * 1024;
/// Lists nested deeper than this are refused rather than followed.
const MAX_DEPTH: usize = 32;

#[derive(Debug, PartialEq)]
enum Value<'a> {
    Int(i64),
    Bytes(&'a [u8]),
    List(Vec<Value<'a>>),
    /// Keys in order, and where the dictionary sits in the input.
    Dict(BTreeMap<&'a [u8], Value<'a>>, std::ops::Range<usize>),
}

struct Parser<'a> {
    input: &'a [u8],
    at: usize,
}

impl<'a> Parser<'a> {
    fn value(&mut self, depth: usize) -> Option<Value<'a>> {
        if depth > MAX_DEPTH {
            return None;
        }
        let start = self.at;
        match *self.input.get(self.at)? {
            b'i' => {
                let end = self.find(b'e', self.at + 1)?;
                let number = std::str::from_utf8(&self.input[self.at + 1..end]).ok()?.parse().ok()?;
                self.at = end + 1;
                Some(Value::Int(number))
            }
            b'l' => {
                self.at += 1;
                let mut items = Vec::new();
                while *self.input.get(self.at)? != b'e' {
                    items.push(self.value(depth + 1)?);
                }
                self.at += 1;
                Some(Value::List(items))
            }
            b'd' => {
                self.at += 1;
                let mut map = BTreeMap::new();
                while *self.input.get(self.at)? != b'e' {
                    let Value::Bytes(key) = self.bytes()? else { return None };
                    let value = self.value(depth + 1)?;
                    map.insert(key, value);
                }
                self.at += 1;
                Some(Value::Dict(map, start..self.at))
            }
            b'0'..=b'9' => self.bytes(),
            _ => None,
        }
    }

    fn bytes(&mut self) -> Option<Value<'a>> {
        let colon = self.find(b':', self.at)?;
        let len: usize = std::str::from_utf8(&self.input[self.at..colon]).ok()?.parse().ok()?;
        let end = colon.checked_add(1)?.checked_add(len)?;
        let bytes = self.input.get(colon + 1..end)?;
        self.at = end;
        Some(Value::Bytes(bytes))
    }

    fn find(&self, byte: u8, from: usize) -> Option<usize> {
        self.input.get(from..)?.iter().position(|&b| b == byte).map(|p| from + p)
    }
}

impl<'a> Value<'a> {
    fn get(&self, key: &str) -> Option<&Value<'a>> {
        match self {
            Value::Dict(map, _) => map.get(key.as_bytes()),
            _ => None,
        }
    }

    fn text(&self) -> Option<String> {
        match self {
            Value::Bytes(b) => Some(String::from_utf8_lossy(b).into_owned()),
            _ => None,
        }
    }

    fn int(&self) -> Option<u64> {
        match self {
            Value::Int(n) => u64::try_from(*n).ok(),
            _ => None,
        }
    }
}

pub fn load(path: &Path) -> PreviewBody {
    use std::io::Read;
    let read = std::fs::File::open(path).and_then(|file| {
        let mut bytes = Vec::new();
        file.take(MAX_BYTES + 1).read_to_end(&mut bytes)?;
        if bytes.len() as u64 > MAX_BYTES {
            Err(std::io::Error::other(tr!("too large for a torrent", "grande demais para um torrent")))
        } else {
            Ok(bytes)
        }
    });
    match read {
        Ok(bytes) => match parse(&bytes) {
            Some(info) => PreviewBody::Torrent(std::sync::Arc::new(info)),
            None => PreviewBody::Nothing(tr!("This torrent is corrupted", "Este torrent está corrompido").to_string()),
        },
        Err(err) => PreviewBody::Nothing(trf!("Could not read the torrent: {err}", "Não foi possível ler o torrent: {err}")),
    }
}

fn parse(bytes: &[u8]) -> Option<TorrentInfo> {
    let mut parser = Parser { input: bytes, at: 0 };
    let root = parser.value(0)?;
    let info = root.get("info")?;
    let Value::Dict(_, span) = info else { return None };
    let info_hash: [u8; 20] = qk_core::digest::sha1(&bytes[span.clone()]);
    let name = info.get("name.utf-8").or_else(|| info.get("name")).and_then(Value::text)?;

    let mut files = Vec::new();
    let mut total = 0u64;
    let mut count = 0usize;
    match info.get("files") {
        Some(Value::List(list)) => {
            for file in list {
                let size = file.get("length").and_then(Value::int).unwrap_or(0);
                // The torrent's word: a made-up length must not overflow.
                total = total.saturating_add(size);
                count += 1;
                let parts = file.get("path.utf-8").or_else(|| file.get("path"));
                let Some(Value::List(parts)) = parts else { continue };
                let path = parts.iter().filter_map(Value::text).collect::<Vec<_>>().join("/");
                if files.len() < MAX_ENTRIES {
                    files.push(ArchiveEntry { path, size, dir: false });
                }
            }
        }
        _ => {
            total = info.get("length").and_then(Value::int).unwrap_or(0);
            count = 1;
            files.push(ArchiveEntry { path: name.clone(), size: total, dir: false });
        }
    }

    let mut trackers: Vec<String> = Vec::new();
    if let Some(Value::List(tiers)) = root.get("announce-list") {
        'tiers: for tier in tiers {
            if let Value::List(urls) = tier {
                for url in urls.iter().filter_map(Value::text) {
                    if trackers.len() >= MAX_TRACKERS {
                        break 'tiers;
                    }
                    trackers.push(url);
                }
            }
        }
    }
    if let Some(first) = root.get("announce").and_then(Value::text) {
        if !trackers.contains(&first) {
            if trackers.len() >= MAX_TRACKERS {
                trackers.pop();
            }
            trackers.insert(0, first);
        }
    }
    Some(TorrentInfo { name, total, files: super::archive::arrange(files), trackers, count, info_hash })
}


#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_a_torrent_with_many_files() {
        let info = b"d5:filesld6:lengthi1000e4:pathl4:docs8:leia.txteed6:lengthi24e4:pathl5:a.isoeee4:name6:distro12:piece lengthi16384e6:pieces0:e";
        let mut torrent = b"d8:announce20:http://t.example/ann13:announce-listll20:http://t.example/annel19:udp://t2.example:80ee4:info".to_vec();
        torrent.extend_from_slice(info);
        torrent.push(b'e');
        let parsed = parse(&torrent).unwrap();
        assert_eq!(parsed.name, "distro");
        assert_eq!(parsed.total, 1024);
        assert_eq!(parsed.count, 2);
        // In tree order, with the folder the paths imply.
        let paths: Vec<&str> = parsed.files.iter().map(|f| f.path.as_str()).collect();
        assert_eq!(paths, ["a.iso", "docs", "docs/leia.txt"]);
        assert_eq!(parsed.files[2], ArchiveEntry { path: "docs/leia.txt".into(), size: 1000, dir: false });
        assert_eq!(parsed.trackers, vec!["http://t.example/ann", "udp://t2.example:80"]);
        let want: [u8; 20] = qk_core::digest::sha1(info);
        assert_eq!(parsed.info_hash, want);
        assert_eq!(parsed.hash_hex().len(), 40);
    }

    #[test]
    fn a_single_file_torrent_and_broken_ones() {
        let one = b"d4:infod6:lengthi7e4:name5:a.txtee";
        let parsed = parse(one).unwrap();
        assert_eq!((parsed.total, parsed.files.len()), (7, 1));
        assert!(parsed.trackers.is_empty());
        assert!(parse(b"d4:infod6:lengthi7e4:name5:a.t").is_none());
        assert!(parse(b"d4:info99999999999999999999:x").is_none());
        assert!(parse(b"le").is_none());
        let huge = b"d4:infod5:filesld6:lengthi9000000000000000000e4:pathl1:aeed6:lengthi9000000000000000000e4:pathl1:beed6:lengthi9000000000000000000e4:pathl1:ceee4:name1:xee";
        assert_eq!(parse(huge).unwrap().total, u64::MAX);
        let deep = "l".repeat(100);
        assert!(parse(deep.as_bytes()).is_none());
    }

    #[test]
    fn torrent_caps_tracker_count() {
        let mut t = b"d13:announce-listl".to_vec();
        for i in 0..400 {
            let url = format!("http://t{i}.example/a");
            t.extend_from_slice(format!("l{}:{url}e", url.len()).as_bytes());
        }
        t.extend_from_slice(b"e4:infod6:lengthi1e4:name5:a.txtee");
        let parsed = parse(&t).unwrap();
        assert_eq!(parsed.trackers.len(), 256);
    }
}
