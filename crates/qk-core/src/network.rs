//! GVfs mount names and server addresses; paths retain their original bytes.
use std::ffi::OsString;
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::path::{Path, PathBuf};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NetKind {
    Smb,
    Sftp,
    Ftp,
    Dav,
    Mtp,
    Other,
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NetPlace {
    pub label: String,
    pub path: PathBuf,
    pub uri: String,
    pub kind: NetKind,
}
pub fn parse_gvfs(names: &[OsString]) -> Vec<NetPlace> {
    parse_at(&gvfs_dir(), names)
}
pub fn gvfs_dir() -> PathBuf {
    std::env::var_os("XDG_RUNTIME_DIR")
        .map(PathBuf::from)
        // SAFETY: getuid has no preconditions and cannot fail.
        .unwrap_or_else(|| PathBuf::from(format!("/run/user/{}", unsafe { libc::getuid() })))
        .join("gvfs")
}

/// A mount directory may contain arbitrary bytes; only labels use replacement characters.
fn parse_at(root: &Path, names: &[OsString]) -> Vec<NetPlace> {
    names
        .iter()
        .filter_map(|name| {
            let raw = name.as_bytes();
            if raw.contains(&b'/') || raw.contains(&0) {
                return None;
            }
            let colon = raw.iter().position(|b| *b == b':')?;
            let scheme = std::str::from_utf8(&raw[..colon]).ok()?;
            let fields = &raw[colon + 1..];
            // A comma inside a value (notably mtp's [usb:001,002]) is not a delimiter.
            let mut starts = vec![0];
            for (i, b) in fields.iter().enumerate() {
                if *b == b',' {
                    let next = &fields[i + 1..];
                    if next
                        .iter()
                        .position(|b| *b == b'=')
                        .is_some_and(|n| next[..n].iter().all(u8::is_ascii_alphabetic))
                    {
                        starts.push(i + 1);
                    }
                }
            }
            let get = |key: &[u8]| -> Option<Vec<u8>> {
                for (i, start) in starts.iter().enumerate() {
                    let end = starts.get(i + 1).map_or(fields.len(), |n| n - 1);
                    let part = &fields[*start..end];
                    if part.starts_with(key) && part.get(key.len()) == Some(&b'=') {
                        return decode(&part[key.len() + 1..]);
                    }
                }
                None
            };
            let host = get(if scheme == "smb-share" {
                b"server"
            } else {
                b"host"
            })?;
            if host.is_empty() {
                return None;
            }
            let user = get(b"user").unwrap_or_default();
            let share = get(b"share").unwrap_or_default();
            let host_label = String::from_utf8_lossy(&host);
            let user_label = String::from_utf8_lossy(&user);
            let (kind, protocol, label) = match scheme {
                "smb-share" if !share.is_empty() => (
                    NetKind::Smb,
                    "smb",
                    trf!("{} on {host_label}", "{} em {host_label}", String::from_utf8_lossy(&share)),
                ),
                "smb-share" => return None,
                "sftp" => (
                    NetKind::Sftp,
                    "sftp",
                    if user.is_empty() {
                        host_label.to_string()
                    } else {
                        format!("{user_label}@{host_label}")
                    },
                ),
                "ftp" => (NetKind::Ftp, "ftp", host_label.to_string()),
                "dav" => (
                    NetKind::Dav,
                    if get(b"ssl").as_deref() == Some(b"true") {
                        "davs"
                    } else {
                        "dav"
                    },
                    host_label.to_string(),
                ),
                "mtp" => (NetKind::Mtp, "mtp", host_label.replace('_', " ")),
                s if s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-') && !s.is_empty() => {
                    (NetKind::Other, s, host_label.to_string())
                }
                _ => return None,
            };
            let authority = if kind == NetKind::Mtp {
                // GIO's MTP authority is a USB address, not an RFC IP literal.
                host_label.to_string()
            } else {
                let host = std::str::from_utf8(&host).ok()?;
                if host
                    .chars()
                    .any(|c| c.is_control() || matches!(c, '/' | '@' | '?' | '#' | '%' | ' '))
                {
                    return None;
                }
                let host = if host.contains(':') && !host.starts_with('[') {
                    format!("[{host}]")
                } else {
                    host.to_string()
                };
                let mut auth = if user.is_empty() {
                    host
                } else {
                    format!("{}@{host}", encode(&user))
                };
                if let Some(port) = get(b"port") {
                    let port = std::str::from_utf8(&port).ok()?.parse::<u16>().ok()?;
                    if port == 0 {
                        return None;
                    }
                    auth.push_str(&format!(":{port}"));
                }
                auth
            };
            let tail = if kind == NetKind::Smb {
                encode(&share)
            } else if kind == NetKind::Dav {
                get(b"prefix")
                    .map(|p| {
                        p.split(|b| *b == b'/')
                            .map(encode)
                            .collect::<Vec<_>>()
                            .join("/")
                            .trim_start_matches('/')
                            .to_string()
                    })
                    .unwrap_or_default()
            } else {
                String::new()
            };
            Some(NetPlace {
                label,
                path: root.join(name),
                uri: format!("{protocol}://{authority}/{tail}"),
                kind,
            })
        })
        .collect()
}

fn encode(bytes: &[u8]) -> String {
    let mut out = String::new();
    for b in bytes {
        if b.is_ascii_alphanumeric() || b"-._~".contains(b) {
            out.push(*b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}
fn decode(bytes: &[u8]) -> Option<Vec<u8>> {
    let mut out = Vec::new();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            let digits = std::str::from_utf8(bytes.get(i + 1..i + 3)?).ok()?;
            out.push(u8::from_str_radix(digits, 16).ok()?);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    (!out.contains(&0)).then_some(out)
}

/// Only network protocols, never embedded passwords, options or terminal controls.
pub fn server_uri(text: &str) -> Result<String, String> {
    let text = text.trim();
    let invalid =
        || tr!("Use smb://, sftp://, ftp://, dav:// or davs://, with no password in the address", "Use smb://, sftp://, ftp://, dav:// ou davs:// sem senha no endereço").to_string();
    if text.len() > 2048 || text.chars().any(char::is_control) || text.contains('\\') {
        return Err(invalid());
    }
    let url = url::Url::parse(text).map_err(|_| invalid())?;
    if !matches!(url.scheme(), "smb" | "sftp" | "ftp" | "dav" | "davs")
        || url.host_str().is_none_or(str::is_empty)
        || url.password().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
    {
        return Err(invalid());
    }
    // Validate before URL normalization, which would otherwise erase literal '..'.
    let tail = text
        .split_once("://")
        .and_then(|(_, rest)| rest.split_once('/'))
        .map_or("", |(_, tail)| tail);
    for segment in tail.split('/') {
        let bytes = decode(segment.as_bytes()).ok_or_else(invalid)?;
        if bytes == b".." || bytes.contains(&b'/') {
            return Err(invalid());
        }
    }
    Ok(url.to_string())
}

/// Update only on successful connection; history never accepts a password.
pub fn remember(servers: &mut Vec<String>, uri: &str) {
    let Ok(uri) = server_uri(uri) else { return };
    servers.retain(|old| old != &uri && server_uri(old).is_ok());
    servers.insert(0, uri);
    servers.truncate(10);
}

/// Resolve the longest mounted URI prefix without converting path bytes to text.
pub fn mounted_path(uri: &str, places: &[NetPlace]) -> Option<PathBuf> {
    let request = url::Url::parse(&server_uri(uri).ok()?).ok()?;
    let port = |u: &url::Url| {
        u.port().or(match u.scheme() {
            "smb" => Some(445),
            "sftp" => Some(22),
            "ftp" => Some(21),
            "dav" => Some(80),
            "davs" => Some(443),
            _ => None,
        })
    };
    let mut matches = Vec::new();
    for place in places {
        let Ok(base) = url::Url::parse(&place.uri) else {
            continue;
        };
        let same_host = match (base.host_str(), request.host_str()) {
            (Some(a), Some(b)) => a.eq_ignore_ascii_case(b),
            (None, None) => true,
            _ => false,
        };
        if base.scheme() != request.scheme()
            || !same_host
            || port(&base) != port(&request)
            || (!request.username().is_empty() && base.username() != request.username())
        {
            continue;
        }
        let segments = |url: &url::Url| -> Option<Vec<Vec<u8>>> {
            url.path()
                .trim_matches('/')
                .split('/')
                .filter(|p| !p.is_empty())
                .map(|p| decode(p.as_bytes()))
                .collect()
        };
        let want = segments(&request)?;
        let Some(root) = segments(&base) else {
            continue;
        };
        if !want.starts_with(&root) {
            continue;
        }
        let mut path = place.path.clone();
        for part in &want[root.len()..] {
            if part == b".." || part.contains(&b'/') {
                return None;
            }
            path.push(OsString::from_vec(part.clone()));
        }
        matches.push((root.len(), path));
    }
    matches
        .into_iter()
        .max_by_key(|(len, _)| *len)
        .map(|(_, p)| p)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::ffi::OsStringExt;
    #[test]
    fn server_history_is_bounded_and_rejects_credentials_and_traversal() {
        for bad in [
            "file:///tmp",
            "-u",
            "smb://u:secret@nas/share",
            "smb://nas/a/../b",
            "smb://nas/%2e%2e",
            "sftp://h/a%2Fb",
            "ftp://h/%00",
            "smb://nas/a?password=x",
        ] {
            assert!(server_uri(bad).is_err(), "{bad}");
        }
        let mut history = Vec::new();
        for n in 0..12 {
            remember(&mut history, &format!("sftp://h{n}/"));
        }
        remember(&mut history, "sftp://h9/");
        remember(&mut history, "smb://u:secret@nas/share");
        assert_eq!(history.len(), 10);
        assert_eq!(history[0], "sftp://h9/");
        assert_eq!(history.iter().filter(|s| *s == "sftp://h9/").count(), 1);
    }
    #[test]
    fn mounted_resolution_matches_host_share_user_port_and_raw_subpath() {
        let places = parse_at(
            Path::new("/gvfs"),
            &[
                "smb-share:server=nas,share=fotos".into(),
                "sftp:host=h,user=u,port=2222".into(),
            ],
        );
        assert_eq!(
            mounted_path("smb://nas/fotos/caf%FF", &places),
            Some(places[0].path.join(OsString::from_vec(b"caf\xff".to_vec())))
        );
        assert_eq!(
            mounted_path("sftp://u@h:2222/home", &places),
            Some(places[1].path.join("home"))
        );
        for missing in [
            "smb://outro/fotos",
            "smb://nas/fotos2",
            "sftp://v@h:2222/",
            "sftp://u@h/",
        ] {
            assert!(mounted_path(missing, &places).is_none(), "{missing}");
        }
    }
    #[test]
    fn gvfs_labels_kinds_and_mount_paths() {
        let names: Vec<OsString> = [
            "smb-share:server=nas,share=fotos",
            "sftp:host=h,user=u,port=2222",
            "ftp:host=ftp.local",
            "dav:host=cloud,ssl=true,prefix=%2Fdocs",
            "mtp:host=Meu_Telefone",
        ]
        .map(Into::into)
        .to_vec();
        let places = parse_at(Path::new("/sandbox/gvfs"), &names);
        assert_eq!(places.len(), 5);
        assert_eq!(
            places.iter().map(|p| p.label.as_str()).collect::<Vec<_>>(),
            ["fotos on nas", "u@h", "ftp.local", "cloud", "Meu Telefone"]
        );
        assert_eq!(
            places.iter().map(|p| p.kind).collect::<Vec<_>>(),
            [
                NetKind::Smb,
                NetKind::Sftp,
                NetKind::Ftp,
                NetKind::Dav,
                NetKind::Mtp
            ]
        );
        assert_eq!(places[0].uri, "smb://nas/fotos");
        assert_eq!(places[1].uri, "sftp://u@h:2222/");
        assert_eq!(places[3].uri, "davs://cloud/docs");
        for (p, name) in places.iter().zip(&names) {
            assert_eq!(p.path, Path::new("/sandbox/gvfs").join(name));
        }
    }
    #[test]
    fn gvfs_raw_names_escaping_and_usb_commas_survive() {
        let raw = OsString::from_vec(b"smb-share:server=nas,share=caf\xff".to_vec());
        let places = parse_at(
            Path::new("/gvfs"),
            &[
                raw.clone(),
                "mtp:host=[usb:001,002]".into(),
                "smb-share:server=nas,share=Ol%C3%A1%20%23".into(),
            ],
        );
        assert_eq!(places.len(), 3);
        assert_eq!(places[0].path, Path::new("/gvfs").join(raw));
        assert_eq!(places[0].uri, "smb://nas/caf%FF");
        assert_eq!(places[1].uri, "mtp://[usb:001,002]/");
        assert_eq!(places[2].label, "Olá # on nas");
        assert!(parse_at(
            Path::new("/gvfs"),
            &[
                "/etc".into(),
                "..".into(),
                "smb-share:server=nas".into(),
                "sftp:host=".into()
            ]
        )
        .is_empty());
    }
}
