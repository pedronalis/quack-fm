//! The pages of a comic book archive (`.cbz`, `.cbr`): its pictures in
//! reading order. Zip is read directly, RAR through `unrar` (Fedora's 7z has
//! no RAR codec). The container is told by its first bytes, not its name: a
//! `.cbr` is often a zip. Workers only.

use std::io::Read;
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::Duration;

/// A page larger than this is not read.
const PAGE_BYTES: u64 = 64 * 1024 * 1024;
/// Longest `unrar` may take to list, or to print one page: a solid archive
/// decodes every page before it.
const UNRAR_TIMEOUT: Duration = Duration::from_secs(20);

pub fn is_comic(path: &Path) -> bool {
    path.extension().is_some_and(|ext| ext.eq_ignore_ascii_case("cbz") || ext.eq_ignore_ascii_case("cbr"))
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Container {
    Zip,
    Rar,
}

fn container(path: &Path) -> Option<Container> {
    let mut magic = [0u8; 4];
    std::fs::File::open(path).ok()?.read_exact(&mut magic).ok()?;
    match &magic {
        b"PK\x03\x04" => Some(Container::Zip),
        b"Rar!" => Some(Container::Rar),
        _ => None,
    }
}

/// A picture the `image` crate decodes, outside a Mac's resource folders.
fn is_page(name: &str) -> bool {
    let file = name.rsplit('/').next().unwrap_or(name);
    let ext = file.rsplit_once('.').map(|(_, ext)| ext.to_ascii_lowercase()).unwrap_or_default();
    !file.starts_with('.')
        && !name.starts_with("__MACOSX/")
        && matches!(ext.as_str(), "jpg" | "jpeg" | "png" | "webp" | "gif" | "bmp")
}

/// Whether a comic archive failed permanently or only transiently (timeout,
/// missing `unrar`, or shutdown cancellation).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ComicErr {
    Broken,
    Later,
}

/// The pictures inside, in reading order; `None` when it cannot be read.
pub fn pages(path: &Path) -> Option<Vec<String>> {
    pages_with_stop(path, None).ok()
}

pub(crate) fn pages_with_stop(
    path: &Path,
    stop: Option<&std::sync::atomic::AtomicBool>,
) -> Result<Vec<String>, ComicErr> {
    let names: Vec<String> = match container(path).ok_or(ComicErr::Broken)? {
        Container::Zip => {
            let file = std::fs::File::open(path).map_err(|_| ComicErr::Broken)?;
            let archive = zip::ZipArchive::new(std::io::BufReader::new(file)).map_err(|_| ComicErr::Broken)?;
            archive.file_names().map(str::to_string).collect()
        }
        Container::Rar => {
            String::from_utf8_lossy(&unrar(path, &["lb"], None, 16 * 1024 * 1024, stop)?)
                .lines()
                .map(str::to_string)
                .collect()
        }
    };
    let mut pages: Vec<String> = names.into_iter().filter(|name| is_page(name)).collect();
    pages.sort_by(|a, b| qk_core::natural_cmp(a, b));
    Ok(pages)
}

/// The picture `name` (one of [`pages`]).
pub fn page(path: &Path, name: &str) -> Option<image::DynamicImage> {
    page_with_stop(path, name, None).ok()
}

pub(crate) fn page_with_stop(
    path: &Path,
    name: &str,
    stop: Option<&std::sync::atomic::AtomicBool>,
) -> Result<image::DynamicImage, ComicErr> {
    let bytes = match container(path).ok_or(ComicErr::Broken)? {
        Container::Zip => {
            let file = std::fs::File::open(path).map_err(|_| ComicErr::Broken)?;
            let mut archive = zip::ZipArchive::new(std::io::BufReader::new(file)).map_err(|_| ComicErr::Broken)?;
            let entry = archive.by_name(name).map_err(|_| ComicErr::Broken)?;
            if entry.size() > PAGE_BYTES {
                return Err(ComicErr::Broken);
            }
            let mut bytes = Vec::with_capacity((entry.size() as usize).min(1024 * 1024));
            entry.take(PAGE_BYTES + 1).read_to_end(&mut bytes).map_err(|_| ComicErr::Broken)?;
            if bytes.len() as u64 > PAGE_BYTES {
                return Err(ComicErr::Broken);
            }
            bytes
        }
        // shortcut: unrar reads `*` and `?` in a name as a mask; no page
        // seen so far has them. Upgrade to `unrar x` into a scratch folder if one does.
        Container::Rar => unrar(path, &["p", "-inul"], Some(name), PAGE_BYTES, stop)?,
    };
    crate::thumb::decode_image_bytes(&bytes).ok_or(ComicErr::Broken)
}

/// Reads `unrar <command>` stdout through a bounded pipe (never filling
/// `/run/user/$UID` tmpfs) and kills its process group on cap overflow or timeout.
fn unrar(
    path: &Path,
    command: &[&str],
    name: Option<&str>,
    max_bytes: u64,
    stop: Option<&std::sync::atomic::AtomicBool>,
) -> Result<Vec<u8>, ComicErr> {
    use std::sync::{Arc, Mutex};
    let mut unrar = Command::new("unrar");
    qk_core::procutil::die_with_parent(&mut unrar);
    qk_core::procutil::own_group(&mut unrar);
    let mut child = unrar
        .args(command)
        .args(["-p-", "-c-", "-@", "-cfg-", "--"])
        .arg(path)
        .args(name)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|_| ComicErr::Later)?;
    let pgid = child.id() as libc::pid_t;
    let reaped = Arc::new(Mutex::new(false));
    let reaped_reader = Arc::clone(&reaped);
    let stdout = child.stdout.take().ok_or(ComicErr::Later)?;
    let reader = std::thread::spawn(move || {
        let mut bytes = Vec::new();
        let overflow = stdout.take(max_bytes.saturating_add(1)).read_to_end(&mut bytes).is_err()
            || bytes.len() as u64 > max_bytes;
        if overflow {
            let done = reaped_reader.lock().unwrap_or_else(|e| e.into_inner());
            if !*done {
                // SAFETY: `reaped` is held false, so `pgid` has not been waited on or recycled.
                unsafe { libc::kill(-pgid, libc::SIGKILL) };
            }
            None
        } else {
            Some(bytes)
        }
    });
    let status = crate::thumb::wait_group_with_timeout_cancel(&mut child, UNRAR_TIMEOUT, stop);
    *reaped.lock().unwrap_or_else(|e| e.into_inner()) = true;
    let bytes = reader.join().ok().flatten();
    match status {
        Some(s) if s.success() => bytes.ok_or(ComicErr::Broken),
        Some(_) => Err(ComicErr::Broken),
        None => Err(ComicErr::Later),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    #[test]
    fn pages_are_pictures_in_reading_order_whatever_the_name_says() {
        let dir = std::env::temp_dir().join(format!("quack-comic-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let mut png = Vec::new();
        image::RgbaImage::from_pixel(30, 40, image::Rgba([10, 200, 30, 255]))
            .write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png)
            .unwrap();
        // A zip named .cbr, as many are.
        let path = dir.join("volume.cbr");
        let mut zip = zip::ZipWriter::new(std::fs::File::create(&path).unwrap());
        for name in ["p10.png", "p2.png", "notes.txt", "__MACOSX/._p2.png", "p1.png"] {
            zip.start_file(name, zip::write::SimpleFileOptions::default()).unwrap();
            zip.write_all(&png).unwrap();
        }
        zip.finish().unwrap();
        assert!(is_comic(&path));
        let pages = pages(&path).unwrap();
        assert_eq!(pages, ["p1.png", "p2.png", "p10.png"]);
        let first = page(&path, &pages[0]).unwrap();
        assert_eq!((first.width(), first.height()), (30, 40));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
