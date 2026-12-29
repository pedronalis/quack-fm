//! Thumbnails in the freedesktop cache (`$XDG_CACHE_HOME/thumbnails`), so the
//! ones Nautilus and Dolphin already made are reused and ours serve them too.
//!
//! [`Thumbnailer`] runs four light and two heavy decode threads; idle heavy
//! threads help with light work and classify requests outside queue locks.
//! Two cache workers only read cached PNGs and failure markers.
//! The UI hands it the requests for what is on screen;
//! that list replaces the queue, so cells
//! that scrolled away are dropped before anyone decodes them.

pub use crate::thumbnail_metadata::file_uri;
use crate::thumbnail_metadata::{hashed_name, mtime_secs, thumb_keys};

use std::collections::{HashMap, HashSet, VecDeque};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{
    Arc, Condvar, Mutex,
    atomic::{AtomicBool, Ordering},
};
use std::time::{Duration, SystemTime};
#[cfg(test)]
use std::time::UNIX_EPOCH;

use egui::ColorImage;
use gstreamer as gst;
use gstreamer::prelude::*;
use gstreamer_app::AppSink;
use gstreamer_video::VideoInfo;

/// Freedesktop sizes: longest side 128, 256 or 512 px, smallest first.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum ThumbSize {
    Normal,
    Large,
    XLarge,
}

impl ThumbSize {
    pub fn pixels(self) -> u32 {
        match self {
            Self::Normal => 128,
            Self::Large => 256,
            Self::XLarge => 512,
        }
    }

    /// The smallest size that covers a picture drawn `pixels` wide on screen.
    pub fn for_side(pixels: f32) -> Self {
        [Self::Normal, Self::Large].into_iter().find(|s| pixels <= s.pixels() as f32).unwrap_or(Self::XLarge)
    }

    fn dir(self) -> &'static str {
        match self {
            Self::Normal => "normal",
            Self::Large => "large",
            Self::XLarge => "x-large",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct ThumbRequest {
    pub path: PathBuf,
    pub mtime: SystemTime,
    pub size: ThumbSize,
}

pub struct ThumbReady {
    pub path: PathBuf,
    /// The request's mtime: an answer for an older version of the file is
    /// recognisable as such.
    pub mtime: SystemTime,
    pub size: ThumbSize,
    pub image: ColorImage,
    /// Running time of a video, for the badge on its frame.
    pub length_ms: Option<u64>,
}

pub struct ThumbFailed {
    pub path: PathBuf,
    pub mtime: SystemTime,
    /// Not the file's fault (a timeout, a missing tool): ask again later.
    pub transient: bool,
}

pub enum ThumbEvent {
    Ready(ThumbReady),
    /// The first lines of a text file: the UI draws the page itself.
    Text {
        path: PathBuf,
        mtime: SystemTime,
        excerpt: String,
    },
    /// The photos a folder shows on its icon, with their own mtimes: the UI
    /// asks for each like for any other picture.
    Folder {
        path: PathBuf,
        mtime: SystemTime,
        photos: Arc<[(PathBuf, SystemTime)]>,
    },
    Failed(ThumbFailed),
}

/// What a file's thumbnail is made from, by extension.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ThumbSource {
    Image,
    /// A picture only ImageMagick reads: HEIC, AVIF, JPEG XL, camera raw…
    Magick,
    Svg,
    Pdf,
    Video,
    OpenDocument,
    /// A comic book archive: its first page.
    Comic,
    /// An audio file with an embedded cover picture.
    Audio,
    /// An EPUB book with an embedded cover picture.
    Epub,
    Text,
    /// The photos inside. Not told by the name, but by what is on the disk.
    Folder,
}

pub fn source_for(path: &Path) -> Option<ThumbSource> {
    let ext = path.extension()?.to_string_lossy().to_ascii_lowercase();
    Some(match ext.as_str() {
        ext if is_native_picture(ext) => ThumbSource::Image,
        ext if is_magick_picture(ext) => ThumbSource::Magick,
        "svg" => ThumbSource::Svg,
        // Illustrator has saved PDF inside since CS; an older one fails as a PDF.
        "pdf" | "ai" => ThumbSource::Pdf,
        ext if qk_core::format::is_video(ext) => ThumbSource::Video,
        "cbz" | "cbr" => ThumbSource::Comic,
        "epub" => ThumbSource::Epub,
        ext if qk_core::is_audio(ext) => ThumbSource::Audio,
        "odt" | "ods" | "odp" | "odg" => ThumbSource::OpenDocument,
        "txt" | "md" | "markdown" | "csv" | "tsv" | "rs" | "py" | "sh" | "js" | "ts" | "json" | "toml"
        | "yaml" | "yml" | "go" | "dart" | "c" | "h" | "cpp" | "css" | "html" | "lua" | "log" | "ini"
        | "conf" | "xml" => ThumbSource::Text,
        _ => return None,
    })
}

// The picture lists live in qk-core, beside the actions that read them.
pub use qk_core::format::{is_magick_picture, is_native_picture};

/// Bytes of a text file read for its excerpt.
const EXCERPT_BYTES: usize = 2048;

// --- cache -------------------------------------------------------------------

/// `$XDG_CACHE_HOME/thumbnails`, or `~/.cache/thumbnails`.
pub fn default_cache_root() -> PathBuf {
    let base = std::env::var_os("XDG_CACHE_HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .unwrap_or_else(|| std::env::var_os("HOME").map(PathBuf::from).unwrap_or_default().join(".cache"));
    base.join("thumbnails")
}


pub fn cache_path(root: &Path, path: &Path, size: ThumbSize) -> PathBuf {
    root.join(size.dir()).join(hashed_name(&file_uri(path)))
}

/// Removes expired cache entries first, then oldest entries until total bytes fit `max_bytes`.
pub fn prune_cache_dir(root: &Path, max_bytes: u64, max_age: Duration) -> usize {
    let mut stack: Vec<PathBuf> = ["normal", "large", "x-large", "fail"]
        .into_iter()
        .map(|name| root.join(name))
        .collect();
    let now = SystemTime::now();
    let mut entries: Vec<(PathBuf, u64, SystemTime)> = Vec::new();
    let mut removed = 0usize;
    while let Some(dir) = stack.pop() {
        let Ok(read) = std::fs::read_dir(&dir) else { continue };
        for item in read.flatten() {
            let path = item.path();
            let Ok(meta) = item.metadata() else { continue };
            if meta.is_dir() {
                stack.push(path);
                continue;
            }
            if !meta.is_file() {
                continue;
            }
            let modified = meta.modified().unwrap_or(now);
            let expired = now.duration_since(modified).is_ok_and(|age| age > max_age);
            if expired {
                if std::fs::remove_file(&path).is_ok() {
                    removed += 1;
                }
            } else {
                entries.push((path, meta.len(), modified));
            }
        }
    }
    let mut total: u64 = entries.iter().map(|(_, len, _)| *len).sum();
    if total > max_bytes {
        entries.sort_by_key(|(_, _, modified)| *modified);
        for (path, len, _) in entries {
            if total <= max_bytes {
                break;
            }
            if std::fs::remove_file(&path).is_ok() {
                total = total.saturating_sub(len);
                removed += 1;
            }
        }
    }
    removed
}

fn fail_path(root: &Path, path: &Path) -> PathBuf {
    // 0.2: HEIC, AVIF, comics and Illustrator files read now; older failures retry.
    root.join("fail").join("quack-0.2").join(hashed_name(&file_uri(path)))
}


struct Cached {
    image: ColorImage,
    length_ms: Option<u64>,
}

/// A picture's size and a video's length, as far as they are known cheaply.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct MediaFacts {
    pub size: Option<(u32, u32)>,
    pub length_ms: Option<u64>,
}

/// What the thumbnail cache says about a file (its `Thumb::Image::*` and
/// `Thumb::Movie::Length` keys), and for a picture without them, its header.
/// Reads only PNG headers and the image's first bytes: worker threads only.
pub fn media_facts(root: &Path, path: &Path, mtime: SystemTime) -> Option<MediaFacts> {
    crate::listing_facts::read(root, path, mtime)
}


/// A cached thumbnail, when its `Thumb::URI` and `Thumb::MTime` still match.
fn read_cached(file: &Path, uri: &str, mtime: SystemTime) -> Option<Cached> {
    let mut decoder = png::Decoder::new(std::io::BufReader::new(std::fs::File::open(file).ok()?));
    decoder.set_transformations(png::Transformations::EXPAND | png::Transformations::ALPHA);
    let mut reader = decoder.read_info().ok()?;
    let info = reader.info();
    if info.width > 4096 || info.height > 4096 {
        return None;
    }
    let length_ms = thumb_keys(info, uri, mtime)?.length_ms;
    let buf_len = reader.output_buffer_size()?;
    if buf_len > 64 * 1024 * 1024 {
        return None;
    }
    let mut buffer = vec![0; buf_len];
    let frame = reader.next_frame(&mut buffer).ok()?;
    let bytes = &buffer[..frame.buffer_size()];
    let size = [frame.width as usize, frame.height as usize];
    let image = match (frame.color_type, frame.bit_depth) {
        (png::ColorType::Rgba, png::BitDepth::Eight) => ColorImage::from_rgba_unmultiplied(size, bytes),
        (png::ColorType::GrayscaleAlpha, png::BitDepth::Eight) => {
            let rgba: Vec<u8> = bytes.as_chunks::<2>().0.iter().flat_map(|p| [p[0], p[0], p[0], p[1]]).collect();
            ColorImage::from_rgba_unmultiplied(size, &rgba)
        }
        _ => return None,
    };
    Some(Cached { image, length_ms })
}

/// Writes the thumbnail with its spec keys, through a temporary file so a
/// reader never sees half a PNG.
fn write_cached(
    file: &Path,
    uri: &str,
    mtime: SystemTime,
    rgba: &image::RgbaImage,
    length_ms: Option<u64>,
    source_size: Option<[u32; 2]>,
) -> std::io::Result<()> {
    use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
    let dir = file.parent().unwrap_or(Path::new("."));
    std::fs::DirBuilder::new().recursive(true).mode(0o700).create(dir)?;
    let tmp = dir.join(format!(".quack-{}-{:?}.png", std::process::id(), std::thread::current().id()));
    let write_result = (|| -> std::io::Result<()> {
        use std::os::unix::fs::OpenOptionsExt;
        let file_out = std::fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(0o600)
            .open(&tmp)?;
        let out = std::io::BufWriter::new(file_out);
        let mut encoder = png::Encoder::new(out, rgba.width(), rgba.height());
        encoder.set_color(png::ColorType::Rgba);
        encoder.set_depth(png::BitDepth::Eight);
        encoder.set_compression(png::Compression::Fast);
        let text = |e: &mut png::Encoder<_>, key: &str, value: String| {
            e.add_text_chunk(key.to_string(), value).map_err(std::io::Error::other)
        };
        text(&mut encoder, "Thumb::URI", uri.to_string())?;
        text(&mut encoder, "Thumb::MTime", mtime_secs(mtime).to_string())?;
        text(&mut encoder, "Software", "Quack".to_string())?;
        if let Some([w, h]) = source_size {
            text(&mut encoder, "Thumb::Image::Width", w.to_string())?;
            text(&mut encoder, "Thumb::Image::Height", h.to_string())?;
        }
        if let Some(ms) = length_ms {
            text(&mut encoder, "Thumb::Movie::Length", (ms / 1000).to_string())?;
        }
        let mut writer = encoder.write_header().map_err(std::io::Error::other)?;
        writer.write_image_data(rgba.as_raw()).map_err(std::io::Error::other)?;
        writer.finish().map_err(std::io::Error::other)?;
        std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o600))?;
        std::fs::rename(&tmp, file)
    })();
    if write_result.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    write_result
}

// --- producing one ----------------------------------------------------------

fn render_regular_thumbnail(root: &Path, job: &Job, stop: &AtomicBool) -> ThumbEvent {
    let request = &job.request;
    let path = request.path.clone();
    let mtime = request.mtime;
    let Some(source) = job.source else {
        return failed_request(request);
    };
    if stop.load(Ordering::Relaxed) {
        return ThumbEvent::Failed(ThumbFailed {
            path,
            mtime,
            transient: true,
        });
    }
    if source == ThumbSource::Text {
        return match excerpt(&path) {
            Some(excerpt) => ThumbEvent::Text { path, mtime, excerpt },
            None => failed_request(request),
        };
    }
    if source == ThumbSource::Folder {
        let photos = folder_photos(&path);
        return if photos.is_empty() { failed_request(request) } else { ThumbEvent::Folder { path, mtime, photos } };
    }
    let uri = file_uri(&path);
    match render_apart(&path, source, request.size.pixels(), stop) {
        Rendered::Picture { image: rgba, length_ms, source_size } => {
            let file = cache_path(root, &path, request.size);
            let _ = write_cached(&file, &uri, mtime, &rgba, length_ms, source_size);
            let size = [rgba.width() as usize, rgba.height() as usize];
            ThumbEvent::Ready(ThumbReady {
                path,
                mtime,
                size: request.size,
                image: ColorImage::from_rgba_unmultiplied(size, rgba.as_raw()),
                length_ms,
            })
        }
        Rendered::Broken => {
            // A 1×1 marker in fail/, so the next visit does not try again.
            let _ = write_cached(
                &fail_path(root, &path),
                &uri,
                mtime,
                &image::RgbaImage::new(1, 1),
                None,
                None,
            );
            failed_request(request)
        }
        Rendered::Later => ThumbEvent::Failed(ThumbFailed {
            path,
            mtime,
            transient: true,
        }),
    }
}

/// The first photos of a folder by name, among the first entries it gives: a
/// folder with a hundred thousand files is not read to the end for its icon.
fn folder_photos(folder: &Path) -> Arc<[(PathBuf, SystemTime)]> {
    const LOOKED_AT: usize = 500;
    const SHOWN: usize = 2;
    let mut names: Vec<_> = std::fs::read_dir(folder)
        .into_iter()
        .flatten()
        .flatten()
        .take(LOOKED_AT)
        .map(|entry| entry.file_name())
        .filter(|name| !name.as_encoded_bytes().starts_with(b"."))
        .filter(|name| matches!(source_for(Path::new(name)), Some(ThumbSource::Image | ThumbSource::Magick)))
        .collect();
    names.sort_by(|a, b| qk_core::natural_cmp(&a.to_string_lossy(), &b.to_string_lossy()));
    let photo = |name| {
        let path = folder.join(name);
        let metadata = std::fs::metadata(&path).ok().filter(|md| md.is_file())?;
        Some((path, metadata.modified().ok()?))
    };
    names.into_iter().filter_map(photo).take(SHOWN).collect()
}

/// Only cheap answers: never waits for a video frame, PDF page or image decode.
fn cached_thumbnail(root: &Path, request: &ThumbRequest) -> Option<ThumbEvent> {
    let uri = file_uri(&request.path);
    if let Some(cached) = read_cached(
        &cache_path(root, &request.path, request.size),
        &uri,
        request.mtime,
    ) {
        return Some(ThumbEvent::Ready(ThumbReady {
            path: request.path.clone(),
            mtime: request.mtime,
            size: request.size,
            image: cached.image,
            length_ms: cached.length_ms,
        }));
    }
    read_cached(&fail_path(root, &request.path), &uri, request.mtime)
        .map(|_| failed_request(request))
}

enum Rendered {
    Picture {
        image: image::RgbaImage,
        length_ms: Option<u64>,
        source_size: Option<[u32; 2]>,
    },
    /// The file itself cannot be read as what it claims to be.
    Broken,
    /// Timed out or missing a tool; not the file's fault.
    Later,
}

pub fn image_limits() -> image::Limits {
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(16_384);
    limits.max_image_height = Some(16_384);
    limits.max_alloc = Some(128 * 1024 * 1024);
    limits
}

/// Decodes an image file with bounded allocation and dimensions, applying EXIF orientation.
pub fn decode_image_path(path: &Path) -> Option<image::DynamicImage> {
    use image::ImageDecoder;
    let mut reader = image::ImageReader::open(path).ok()?.with_guessed_format().ok()?;
    reader.limits(image_limits());
    let mut decoder = reader.into_decoder().ok()?;
    let orientation = decoder.orientation().ok().unwrap_or(image::metadata::Orientation::NoTransforms);
    let mut image = image::DynamicImage::from_decoder(decoder).ok()?;
    image.apply_orientation(orientation);
    Some(image)
}

/// Decodes in-memory image bytes with bounded allocation and dimensions, applying EXIF orientation.
pub fn decode_image_bytes(bytes: &[u8]) -> Option<image::DynamicImage> {
    use image::ImageDecoder;
    let mut reader = image::ImageReader::new(std::io::Cursor::new(bytes)).with_guessed_format().ok()?;
    reader.limits(image_limits());
    let mut decoder = reader.into_decoder().ok()?;
    let orientation = decoder.orientation().ok().unwrap_or(image::metadata::Orientation::NoTransforms);
    let mut image = image::DynamicImage::from_decoder(decoder).ok()?;
    image.apply_orientation(orientation);
    Some(image)
}

/// Longer than any decoder's own limit, with room for a disk to wake up.
const WORKER_TIMEOUT: Duration = Duration::from_secs(60);
/// The job a worker does for [`render_apart`]; its argument is the longest side.
pub const WORKER_JOB: &str = "thumb";
/// How it ended (1), width, height (4 each), running time (8), the source's own size (4 each).
const ANSWER_HEADER: usize = 25;

/// [`render_with_stop`] in a confined process, wherever there is one.
fn render_apart(path: &Path, source: ThumbSource, max: u32, stop: &AtomicBool) -> Rendered {
    use crate::sandbox::{self, Outcome};
    if !sandbox::available() {
        return render_with_stop(path, source, max, Some(stop));
    }
    let largest = ANSWER_HEADER + (max * max * 4) as usize;
    match sandbox::run(&[WORKER_JOB.into(), max.to_string().into()], &[path], WORKER_TIMEOUT, largest, Some(stop)) {
        Outcome::Done(answer) => from_worker(&answer, max).unwrap_or(Rendered::Broken),
        Outcome::Crashed(_) => Rendered::Broken,
        Outcome::Stopped(_) => Rendered::Later,
    }
}

/// The picture that stands for a file, at most `max` pixels wide or tall; read apart, as the
/// thumbnails are. `None` for what has only an icon or a text.
pub fn picture(path: &Path, max: u32) -> Option<image::DynamicImage> {
    match render_apart(path, source_for(path)?, max, &AtomicBool::new(false)) {
        Rendered::Picture { image, .. } => Some(image.into()),
        _ => None,
    }
}

/// Worker side of [`render_apart`]: the header of the answer and its pixels.
pub fn worker_answer(path: &Path, max: u32) -> (Vec<u8>, Vec<u8>) {
    match source_for(path).map_or(Rendered::Broken, |source| render_with_stop(path, source, max, None)) {
        Rendered::Picture { image, length_ms, source_size } => {
            let [width, height] = source_size.unwrap_or_default();
            let mut header = vec![2];
            header.extend(image.width().to_le_bytes());
            header.extend(image.height().to_le_bytes());
            header.extend(length_ms.unwrap_or(u64::MAX).to_le_bytes());
            header.extend(width.to_le_bytes());
            header.extend(height.to_le_bytes());
            (header, image.into_raw())
        }
        Rendered::Later => (vec![1], Vec::new()),
        Rendered::Broken => (vec![0], Vec::new()),
    }
}

/// `None` when the answer does not add up. A side past `max` counts: no
/// graphics card takes any size, and one that is refused ends the app.
fn from_worker(answer: &[u8], max: u32) -> Option<Rendered> {
    match answer.first()? {
        0 => return Some(Rendered::Broken),
        1 => return Some(Rendered::Later),
        _ => {}
    }
    let (header, pixels) = answer.split_at_checked(ANSWER_HEADER)?;
    let int = |at: usize| u32::from_le_bytes(header[at..at + 4].try_into().unwrap_or_default());
    let length = u64::from_le_bytes(header[9..17].try_into().unwrap_or_default());
    let (width, height) = (int(1), int(5));
    let fits = |side: u32| (1..=max).contains(&side);
    if !fits(width) || !fits(height) || width as usize * height as usize * 4 != pixels.len() {
        return None;
    }
    Some(Rendered::Picture {
        image: image::RgbaImage::from_raw(width, height, pixels.to_vec())?,
        length_ms: (length != u64::MAX).then_some(length),
        source_size: Some([int(17), int(21)]).filter(|size| !size.contains(&0)),
    })
}

#[cfg(test)]
fn render(path: &Path, source: ThumbSource, max: u32) -> Rendered {
    render_with_stop(path, source, max, None)
}

fn render_with_stop(
    path: &Path,
    source: ThumbSource,
    max: u32,
    stop: Option<&AtomicBool>,
) -> Rendered {
    let picture = match source {
        // A file named for one format may hold another: ImageMagick tries it
        // only when its header looks like an actual image container.
        ThumbSource::Image => decode_image_path(path)
            .map(|p| (p, None, None))
            .ok_or(Rendered::Broken)
            .or_else(|_| {
                if looks_like_image_header(path) {
                    magick_render_with_stop(path, max, stop).map(|(p, sz)| (p, None, Some(sz)))
                } else {
                    Err(Rendered::Broken)
                }
            }),
        ThumbSource::Magick => magick_render_with_stop(path, max, stop).map(|(p, sz)| (p, None, Some(sz))),
        ThumbSource::Svg => svg(path, max).map(|p| (p, None, None)).ok_or(Rendered::Broken),
        ThumbSource::Pdf => pdf_with_stop(path, max, stop).map(|p| (p, None, None)),
        ThumbSource::OpenDocument => open_document(path)
            .map(|p| (p, None, None))
            .ok_or(Rendered::Broken),
        ThumbSource::Video => {
            if stop.is_some_and(|s| s.load(Ordering::Relaxed)) {
                Err(Rendered::Later)
            } else {
                video(path).map(|(p, len)| (p, len, None)).ok_or(Rendered::Later)
            }
        }
        ThumbSource::Comic => crate::comic::pages_with_stop(path, stop)
            .and_then(|pages| {
                let first = pages.first().ok_or(crate::comic::ComicErr::Broken)?;
                crate::comic::page_with_stop(path, first, stop)
            })
            .map(|p| (p, None, None))
            .map_err(|err| match err {
                crate::comic::ComicErr::Broken => Rendered::Broken,
                crate::comic::ComicErr::Later => Rendered::Later,
            }),
        ThumbSource::Audio => match crate::audio::audio_overview(path, 0) {
            None => Err(Rendered::Later),
            Some(overview) => overview
                .cover
                .and_then(|bytes| decode_image_bytes(&bytes))
                .map(|p| (p, None, None))
                .ok_or(Rendered::Broken),
        },
        ThumbSource::Epub => crate::epub::read(path)
            .ok()
            .and_then(|b| b.cover)
            .and_then(|bytes| decode_image_bytes(&bytes))
            .map(|p| (p, None, None))
            .ok_or(Rendered::Broken),
        ThumbSource::Text | ThumbSource::Folder => Err(Rendered::Broken),
    };
    match picture {
        Ok((picture, length_ms, explicit_size)) => {
            let source_size = explicit_size.or_else(|| Some([picture.width(), picture.height()]));
            let picture = if picture.width().max(picture.height()) > max {
                picture.thumbnail(max, max)
            } else {
                picture
            };
            Rendered::Picture {
                image: picture.to_rgba8(),
                length_ms,
                source_size,
            }
        }
        Err(why) => why,
    }
}

fn excerpt(path: &Path) -> Option<String> {
    let mut bytes = Vec::with_capacity(EXCERPT_BYTES);
    std::fs::File::open(path).ok()?.take(EXCERPT_BYTES as u64).read_to_end(&mut bytes).ok()?;
    if bytes.contains(&0) {
        return None;
    }
    let mut text = String::from_utf8_lossy(&bytes).into_owned();
    // A cut in the middle of a line would draw half a word.
    if bytes.len() == EXCERPT_BYTES {
        if let Some(end) = text.rfind('\n') {
            text.truncate(end);
        }
    }
    Some(text)
}

/// System fonts, loaded once: a scan takes longer than most renders.
fn font_db() -> std::sync::Arc<resvg::usvg::fontdb::Database> {
    static DB: std::sync::OnceLock<std::sync::Arc<resvg::usvg::fontdb::Database>> =
        std::sync::OnceLock::new();
    DB.get_or_init(|| {
        let mut db = resvg::usvg::fontdb::Database::new();
        db.load_system_fonts();
        // fontdb's generic names (Arial, Times New Roman…) are rarely installed
        // on Linux; point them at what fontconfig would pick.
        let pick = |generic: &str| {
            let out = Command::new("fc-match").args(["-f", "%{family[0]}", generic]).output().ok()?;
            Some(String::from_utf8_lossy(&out.stdout).trim().to_string()).filter(|name| !name.is_empty())
        };
        if let Some(name) = pick("sans-serif") {
            db.set_sans_serif_family(name);
        }
        if let Some(name) = pick("serif") {
            db.set_serif_family(name);
        }
        if let Some(name) = pick("monospace") {
            db.set_monospace_family(name);
        }
        std::sync::Arc::new(db)
    })
    .clone()
}

/// Warms the shared SVG font database from the startup worker.
pub(super) fn warm_up_fonts() {
    let _ = font_db();
}

/// An SVG file larger than this is not drawn.
const MAX_SVG_BYTES: u64 = 32 * 1024 * 1024;

/// An SVG drawn with its longest side `max` pixels.
pub fn svg(path: &Path, max: u32) -> Option<image::DynamicImage> {
    svg_file(path, max).map(|(image, _)| image)
}

/// [`svg_data`] for a file, refused past `MAX_SVG_BYTES`.
pub fn svg_file(path: &Path, max: u32) -> Option<(image::DynamicImage, [f32; 2])> {
    let meta = std::fs::metadata(path).ok()?;
    if !meta.is_file() || meta.len() > MAX_SVG_BYTES {
        return None;
    }
    svg_data(&std::fs::read(path).ok()?, max)
}

/// An SVG drawn with its longest side `max` pixels, and the size it declares
/// for itself. Pictures inside it come only from the drawing (data URLs): an
/// `href` to another file or to the network is never followed.
pub fn svg_data(data: &[u8], max: u32) -> Option<(image::DynamicImage, [f32; 2])> {
    if !needs_fonts(data) {
        return svg_data_without_fonts(data, max);
    }
    svg_data_with_fonts(data, max, font_db())
}

/// Whether an SVG may hold text. A scan of the system's fonts costs more than
/// most drawings, and a compressed or embedded one cannot be looked into.
fn needs_fonts(data: &[u8]) -> bool {
    data.starts_with(&[0x1f, 0x8b])
        || [&b"<text"[..], b":text", b"data:image/svg"].iter().any(|mark| data.windows(mark.len()).any(|at| at == *mark))
}

/// Renders embedded path-only artwork without scanning system fonts. SVGs that
/// contain text must use `svg_data` instead so their font fallback is preserved.
pub fn svg_data_without_fonts(data: &[u8], max: u32) -> Option<(image::DynamicImage, [f32; 2])> {
    svg_data_with_fonts(data, max, std::sync::Arc::new(resvg::usvg::fontdb::Database::new()))
}

fn svg_data_with_fonts(
    data: &[u8],
    max: u32,
    fontdb: std::sync::Arc<resvg::usvg::fontdb::Database>,
) -> Option<(image::DynamicImage, [f32; 2])> {
    use resvg::{tiny_skia, usvg};
    let image_href_resolver = usvg::ImageHrefResolver {
        resolve_data: usvg::ImageHrefResolver::default_data_resolver(),
        resolve_string: Box::new(|_, _| None),
    };
    let options = usvg::Options { fontdb, image_href_resolver, ..usvg::Options::default() };
    let tree = usvg::Tree::from_data(data, &options).ok()?;
    let size = tree.size();
    let (sw, sh) = (size.width(), size.height());
    if !sw.is_finite() || !sh.is_finite() || sw <= 0.0 || sh <= 0.0 {
        return None;
    }
    let scale = max as f32 / sw.max(sh).max(1.0);
    if !scale.is_finite() || scale <= 0.0 {
        return None;
    }
    let width = (sw * scale).round().clamp(1.0, 16_384.0) as u32;
    let height = (sh * scale).round().clamp(1.0, 16_384.0) as u32;
    let mut pixmap = tiny_skia::Pixmap::new(width, height)?;
    resvg::render(&tree, tiny_skia::Transform::from_scale(scale, scale), &mut pixmap.as_mut());
    // tiny-skia keeps premultiplied alpha; the PNG wants it straight.
    let mut rgba = Vec::with_capacity((width * height * 4) as usize);
    for pixel in pixmap.pixels() {
        let c = pixel.demultiply();
        rgba.extend_from_slice(&[c.red(), c.green(), c.blue(), c.alpha()]);
    }
    let image = image::RgbaImage::from_raw(width, height, rgba).map(image::DynamicImage::ImageRgba8)?;
    Some((image, [size.width(), size.height()]))
}

/// A private `0o700` scratch directory for one render; removed on drop so no
/// predictable filename in `/tmp` is ever shared across users or leaked.
pub(crate) struct ScratchDir(PathBuf);

impl ScratchDir {
    /// Where these folders go, the preferred place first.
    pub(crate) fn bases() -> Vec<PathBuf> {
        let mut bases: Vec<PathBuf> = std::env::var_os("XDG_RUNTIME_DIR").into_iter().map(PathBuf::from).collect();
        bases.push(std::env::temp_dir());
        bases.dedup();
        bases
    }

    pub(crate) fn new(kind: &str) -> Option<Self> {
        use std::os::unix::ffi::{OsStrExt, OsStringExt};
        for base in Self::bases() {
            let template = base.join(format!("quack-{kind}-XXXXXX"));
            let mut bytes = template.as_os_str().as_bytes().to_vec();
            bytes.push(0);
            // SAFETY: bytes is a valid NUL-terminated mutable buffer with 6 trailing X's.
            let ptr = unsafe { libc::mkdtemp(bytes.as_mut_ptr() as *mut libc::c_char) };
            if !ptr.is_null() {
                bytes.pop();
                return Some(Self(PathBuf::from(std::ffi::OsString::from_vec(bytes))));
            }
        }
        None
    }

    pub(crate) fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for ScratchDir {
    fn drop(&mut self) {
        remove_scratch(&self.0);
    }
}

/// A worker may leave folders that nobody can enter: those are opened first.
pub(crate) fn remove_scratch(dir: &Path) {
    use std::os::unix::fs::PermissionsExt;
    if std::fs::remove_dir_all(dir).is_ok() {
        return;
    }
    let mut folders = vec![dir.to_path_buf()];
    while let Some(folder) = folders.pop() {
        let _ = std::fs::set_permissions(&folder, std::fs::Permissions::from_mode(0o700));
        let entries = std::fs::read_dir(&folder).into_iter().flatten().flatten();
        folders.extend(entries.filter(|entry| entry.file_type().is_ok_and(|kind| kind.is_dir())).map(|entry| entry.path()));
    }
    let _ = std::fs::remove_dir_all(dir);
}

/// Longest a single page render may take.
const PDF_TIMEOUT: Duration = Duration::from_secs(15);

fn pdf_with_stop(path: &Path, max: u32, stop: Option<&AtomicBool>) -> Result<image::DynamicImage, Rendered> {
    let dir = ScratchDir::new("pdf").ok_or(Rendered::Later)?;
    let prefix = dir.path().join("page");
    let mut command = Command::new("pdftoppm");
    qk_core::procutil::die_with_parent(&mut command);
    qk_core::procutil::own_group(&mut command);
    let mut child = command
        .args([
            "-png",
            "-singlefile",
            "-f",
            "1",
            "-l",
            "1",
            "-scale-to",
            &max.to_string(),
            "--",
        ])
        .arg(path)
        .arg(&prefix)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .map_err(|_| Rendered::Later)?;
    let status = wait_group_with_timeout_cancel(&mut child, PDF_TIMEOUT, stop);
    let png = prefix.with_extension("png");
    match status {
        Some(status) if status.success() => image::open(&png).map_err(|_| Rendered::Broken),
        Some(_) => Err(Rendered::Broken),
        None => Err(Rendered::Later),
    }
}

/// Longest one ImageMagick conversion may take; a big raw needs a few seconds.
const MAGICK_TIMEOUT: Duration = Duration::from_secs(20);

/// `path`'s first frame decoded by ImageMagick, upright, its longest side at
/// most `max`, with the size the file itself has. Workers only.
pub fn magick(path: &Path, max: u32) -> Option<(image::DynamicImage, [u32; 2])> {
    magick_render_with_stop(path, max, None).ok()
}

/// Restrictive ImageMagick policy denying dangerous coders and path reads.
const MAGICK_POLICY_XML: &str = r#"<policymap>
  <policy domain="coder" rights="none" pattern="{MVG,MSL,SVG,URL,HTTP,HTTPS,FTP,FILE,EPHEMERAL,TEXT,LABEL,CAPTION,PANGO,SHOW,WIN,X,VID,PLT,HTML,XPS}" />
  <policy domain="path" rights="none" pattern="@*" />
  <policy domain="path" rights="none" pattern="|*" />
</policymap>
"#;

/// Sniffs magic bytes so misnamed non-image files never trigger ImageMagick fallback.
pub fn looks_like_image_header(path: &Path) -> bool {
    let mut buf = [0u8; 16];
    let Ok(mut file) = std::fs::File::open(path) else { return false };
    let Ok(n) = file.read(&mut buf) else { return false };
    let b = &buf[..n];
    b.starts_with(b"\x89PNG\r\n\x1a\n")
        || b.starts_with(b"\xff\xd8\xff")
        || b.starts_with(b"GIF87a")
        || b.starts_with(b"GIF89a")
        || (b.len() >= 12 && &b[..4] == b"RIFF" && &b[8..12] == b"WEBP")
        || b.starts_with(b"BM")
        || b.starts_with(b"II*\x00")
        || b.starts_with(b"MM\x00*")
        || b.starts_with(b"8BPS")
        || b.starts_with(b"qoif")
        || b.starts_with(b"\xff\x0a")
        || (b.len() >= 12 && &b[4..8] == b"ftyp")
        || (b.len() >= 12 && b.starts_with(b"\x00\x00\x00\x0cJXL "))
        || b.starts_with(b"\x00\x00\x01\x00")
        || b.starts_with(b"\x00\x00\x02\x00")
        || b.starts_with(b"v/1\x01")
        || b.starts_with(b"gimp xcf ")
        || b.starts_with(b"DDS ")
        || b.starts_with(b"#?RADIANCE")
        || b.starts_with(b"P1")
        || b.starts_with(b"P2")
        || b.starts_with(b"P3")
        || b.starts_with(b"P4")
        || b.starts_with(b"P5")
        || b.starts_with(b"P6")
        || b.starts_with(b"P7")
}

fn magick_render_with_stop(
    path: &Path,
    max: u32,
    stop: Option<&AtomicBool>,
) -> Result<(image::DynamicImage, [u32; 2]), Rendered> {
    let dir = ScratchDir::new("magick").ok_or(Rendered::Later)?;
    let ext = path.extension().map(|ext| ext.to_string_lossy().to_ascii_lowercase()).unwrap_or_default();
    let safe_ext: String = ext.chars().filter(|c| c.is_ascii_alphanumeric()).take(8).collect();
    let input_link = if safe_ext.is_empty() {
        dir.path().join("input")
    } else {
        dir.path().join(format!("input.{safe_ext}"))
    };
    // Isolate untrusted filenames (leading '-', 'ephemeral:', '@file') behind a clean symlink.
    std::os::unix::fs::symlink(path, &input_link).map_err(|_| Rendered::Broken)?;
    let (png, size_file) = (dir.path().join("out.png"), dir.path().join("size.txt"));
    // A GIMP file keeps no merged picture: all its layers, flattened.
    let layers = safe_ext == "xcf";
    // `[0]`: only the first frame or layer; a stack of them is not one picture.
    let mut source = input_link.as_os_str().to_os_string();
    if !layers {
        source.push("[0]");
    }
    let mut info = std::ffi::OsString::from("info:");
    info.push(&size_file);
    let mut out = std::ffi::OsString::from("png:");
    out.push(&png);
    // PostScript is drawn at 72 dpi unless told otherwise: blurry at Quick Look's size.
    let density: &[&str] = if safe_ext == "eps" { &["-density", "300"] } else { &[] };
    let flatten: &[&str] = if layers { &["-background", "none", "-flatten"] } else { &[] };
    let policy_path = dir.path().join("policy.xml");
    let _ = std::fs::write(&policy_path, MAGICK_POLICY_XML);
    let mut command = Command::new(qk_core::actions::magick_path());
    qk_core::procutil::die_with_parent(&mut command);
    qk_core::procutil::own_group(&mut command);
    let mut child = command
        .env("MAGICK_CONFIGURE_PATH", dir.path())
        .args([
            "-limit", "memory", "512MiB",
            "-limit", "map", "512MiB",
            "-limit", "disk", "1GiB",
            "-limit", "time", "20",
            "-limit", "width", "32768",
            "-limit", "height", "32768",
        ])
        .args(density)
        .arg(source)
        .args(flatten)
        .args(["-auto-orient", "-format", "%w %h", "-write"])
        .arg(info)
        .args(["-resize", &format!("{max}x{max}>"), "-depth", "8", "-define", "png:compression-level=1"])
        .arg(out)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .map_err(|_| Rendered::Later)?;
    let status = wait_group_with_timeout_cancel(&mut child, MAGICK_TIMEOUT, stop);
    match status {
        Some(status) if status.success() => image::open(&png).map_err(|_| Rendered::Broken).map(|picture| {
            let declared = std::fs::read_to_string(&size_file).ok().and_then(|text| {
                let mut parts = text.split_whitespace().map(|n| n.parse::<u32>().ok());
                Some([parts.next()??, parts.next()??])
            });
            let size = declared.unwrap_or([picture.width(), picture.height()]);
            (picture, size)
        }),
        Some(_) => Err(Rendered::Broken),
        None => Err(Rendered::Later),
    }
}

/// Like `wait_with_timeout`, but for children spawned with `.process_group(0)`:
/// kills the entire process group on timeout or when `stop` becomes `true` so
/// helper subprocesses never linger.
pub(crate) fn wait_group_with_timeout_cancel(
    child: &mut std::process::Child,
    timeout: Duration,
    stop: Option<&AtomicBool>,
) -> Option<std::process::ExitStatus> {
    wait_with_timeout_using(child, timeout, true, true, stop)
}

/// A pidfd becomes readable when the child exits. Polling that descriptor is a
/// blocking, timed kernel wait; the child is always killed/reaped on timeout.
#[cfg(test)]
pub(crate) fn wait_with_timeout(
    child: &mut std::process::Child,
    timeout: Duration,
) -> Option<std::process::ExitStatus> {
    wait_with_timeout_using(child, timeout, true, false, None)
}

fn wait_with_timeout_using(
    child: &mut std::process::Child,
    timeout: Duration,
    use_pidfd: bool,
    kill_group: bool,
    stop: Option<&AtomicBool>,
) -> Option<std::process::ExitStatus> {
    use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
    // SAFETY: pidfd_open takes a live child PID and no pointers. We keep the
    // child unreaped until after poll, so its PID cannot be recycled here.
    let raw = if use_pidfd { unsafe { libc::syscall(libc::SYS_pidfd_open, child.id() as libc::pid_t, 0u32) } } else { -1 };
    let result = if raw >= 0 {
        // SAFETY: the successful syscall returned a new, uniquely owned fd.
        let fd = unsafe { OwnedFd::from_raw_fd(raw as i32) };
        let mut poll = libc::pollfd {
            fd: fd.as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        };
        let deadline = std::time::Instant::now() + timeout;
        loop {
            if stop.is_some_and(|s| s.load(Ordering::Relaxed)) {
                break None;
            }
            let remaining = deadline.saturating_duration_since(std::time::Instant::now());
            let capped = if stop.is_some() {
                remaining.min(Duration::from_millis(50))
            } else {
                remaining
            };
            let millis = capped
                .as_millis()
                .saturating_add(u128::from(capped.subsec_nanos() % 1_000_000 != 0));
            // SAFETY: poll points at one initialized descriptor for the entire call.
            let status = unsafe { libc::poll(&mut poll, 1, millis.min(i32::MAX as u128) as i32) };
            if status > 0 {
                if kill_group {
                    // SAFETY: nobody reaped the child yet, so the group id is still its own.
                    // What it left running has nobody to answer to.
                    unsafe { libc::kill(-(child.id() as libc::pid_t), libc::SIGKILL) };
                }
                break child.wait().ok();
            }
            if status == 0 {
                if std::time::Instant::now() < deadline {
                    continue;
                }
                break None;
            }
            if std::io::Error::last_os_error().kind() != std::io::ErrorKind::Interrupted {
                break None;
            }
        }
    } else {
        return wait_without_pidfd(child, timeout, kill_group, stop);
    };
    if result.is_none() {
        if kill_group {
            // SAFETY: pgid is the live, unreaped child's process group from `.process_group(0)`.
            unsafe { libc::kill(-(child.id() as libc::pid_t), libc::SIGKILL) };
        }
        qk_core::procutil::end(child);
    }
    result
}

/// Prefer a non-reaping wait, keeping the child's PID until the owner handles
/// the deadline. If waitid is unavailable, fall back to Child::wait on a helper.
/// A confined process never gets here: a kernel with Landlock has pidfd_open.
fn wait_without_pidfd(
    child: &mut std::process::Child,
    timeout: Duration,
    kill_group: bool,
    stop: Option<&AtomicBool>,
) -> Option<std::process::ExitStatus> {
    wait_without_pidfd_using(child, timeout, kill_group, stop, |pid| {
        // SAFETY: info is valid; WNOWAIT keeps ownership of the child's PID.
        let mut info = unsafe { std::mem::zeroed::<libc::siginfo_t>() };
        // SAFETY: `pid` is our live unreaped child and `info` is valid writable storage.
        let status = unsafe { libc::waitid(libc::P_PID, pid, &mut info, libc::WEXITED | libc::WNOWAIT) };
        if status == 0 { Ok(()) } else { Err(std::io::Error::last_os_error()) }
    })
}

fn wait_without_pidfd_using(
    child: &mut std::process::Child,
    timeout: Duration,
    kill_group: bool,
    stop: Option<&AtomicBool>,
    waitid: impl Fn(u32) -> std::io::Result<()> + Send,
) -> Option<std::process::ExitStatus> {
    let pid = child.id();
    let deadline = std::time::Instant::now() + timeout;
    let completed = std::thread::scope(|scope| {
        let (tx, rx) = mpsc::channel();
        scope.spawn(move || {
            loop {
                match waitid(pid) {
                    Ok(()) => { let _ = tx.send(true); break; }
                    Err(error) if error.kind() == std::io::ErrorKind::Interrupted => continue,
                    Err(_) => { let _ = tx.send(false); break; }
                }
            }
        });
        loop {
            if stop.is_some_and(|s| s.load(Ordering::Relaxed)) {
                if kill_group {
                    // SAFETY: pid is the live, unreaped child's process group from `.process_group(0)`.
                    unsafe { libc::kill(-(pid as libc::pid_t), libc::SIGKILL) };
                } else {
                    let _ = child.kill();
                }
                break None;
            }
            let remaining = deadline.saturating_duration_since(std::time::Instant::now());
            let wait = if stop.is_some() {
                remaining.min(Duration::from_millis(50))
            } else {
                remaining
            };
            match rx.recv_timeout(wait) {
                Ok(completed) => break Some(completed),
                Err(_) if std::time::Instant::now() < deadline => continue,
                Err(_) => {
                    if kill_group {
                        // SAFETY: pid is the live, unreaped child's process group from `.process_group(0)`.
                        unsafe { libc::kill(-(pid as libc::pid_t), libc::SIGKILL) };
                    } else {
                        let _ = child.kill();
                    }
                    break None;
                }
            }
        }
    });
    match completed {
        Some(true) => {
            if kill_group {
                // SAFETY: waitid left the child unreaped, so the group id is still its own.
                unsafe { libc::kill(-(pid as libc::pid_t), libc::SIGKILL) };
            }
            child.wait().ok()
        }
        None => { let _ = child.wait(); None }
        Some(false) => {
            // Some kernels/sandboxes reject waitid even though waitpid works.
            // Keep the original deadline and let Child::wait reap on a helper.
            let finished = Mutex::new(false);
            std::thread::scope(|scope| {
                let (tx, rx) = mpsc::channel();
                // Synchronize completion with timeout signalling. try_wait on
                // timeout is unnecessary: only this helper owns the wait.
                let finished_ref = &finished;
                scope.spawn(move || {
                    let status = child.wait().ok();
                    let mut done = finished_ref.lock().unwrap_or_else(|e| e.into_inner());
                    *done = true;
                    let _ = tx.send(status);
                });
                loop {
                    if stop.is_some_and(|s| s.load(Ordering::Relaxed)) {
                        let done = finished.lock().unwrap_or_else(|e| e.into_inner());
                        if !*done {
                            if kill_group {
                                // SAFETY: pid is the live child's process group from `.process_group(0)`.
                                unsafe { libc::kill(-(pid as libc::pid_t), libc::SIGKILL) };
                            } else {
                                // SAFETY: pid identifies our child.
                                unsafe { libc::kill(pid as libc::pid_t, libc::SIGKILL); }
                            }
                        }
                        drop(done);
                        let _ = rx.recv();
                        break None;
                    }
                    let remaining = deadline.saturating_duration_since(std::time::Instant::now());
                    let wait = if stop.is_some() {
                        remaining.min(Duration::from_millis(50))
                    } else {
                        remaining
                    };
                    match rx.recv_timeout(wait) {
                        Ok(status) => break status,
                        Err(_) if std::time::Instant::now() < deadline => continue,
                        Err(_) => {
                            let done = finished.lock().unwrap_or_else(|e| e.into_inner());
                            if !*done {
                                if kill_group {
                                    // SAFETY: pid is the live child's process group from `.process_group(0)`.
                                    unsafe { libc::kill(-(pid as libc::pid_t), libc::SIGKILL) };
                                } else {
                                    // SAFETY: pid identifies our child. A signal at the
                                    // deadline terminates the blocking wait helper.
                                    unsafe { libc::kill(pid as libc::pid_t, libc::SIGKILL); }
                                }
                            }
                            drop(done);
                            let _ = rx.recv();
                            break None;
                        }
                    }
                }
            })
        }
    }
}

/// OpenDocument files carry their own preview at `Thumbnails/thumbnail.png`.
fn open_document(path: &Path) -> Option<image::DynamicImage> {
    let mut archive = zip::ZipArchive::new(std::fs::File::open(path).ok()?).ok()?;
    let entry = archive.by_name("Thumbnails/thumbnail.png").ok()?;
    // A real one is a few KB; anything past this is not a thumbnail.
    const LIMIT: u64 = 4 * 1024 * 1024;
    if entry.size() > LIMIT {
        return None;
    }
    let mut bytes = Vec::with_capacity((entry.size() as usize).min(1024 * 1024));
    entry.take(LIMIT + 1).read_to_end(&mut bytes).ok()?;
    if bytes.len() as u64 > LIMIT {
        return None;
    }
    decode_image_bytes(&bytes)
}

/// How long a video frame grab may take before the file counts as failed.
const VIDEO_TIMEOUT: Duration = Duration::from_secs(8);

/// A frame a tenth of the way in (the first second is often black), and the
/// running time.
/// A frame from the video at `path`, at its own size: the pane's picture.
pub fn video_frame(path: &Path) -> Option<image::DynamicImage> {
    video(path).map(|(frame, _)| frame)
}

fn video(path: &Path) -> Option<(image::DynamicImage, Option<u64>)> {
    if !crate::warm_up() {
        return None;
    }
    let pipeline = gst::parse::launch(
        "uridecodebin name=src ! videoconvert ! videoscale ! video/x-raw,format=RGBA,pixel-aspect-ratio=1/1 ! \
         appsink name=sink max-buffers=1 drop=false sync=false",
    )
    .ok()?
    .downcast::<gst::Pipeline>()
    .ok()?;
    let guard = crate::PipelineGuard(pipeline);
    let pipeline = &guard.0;
    let grab = || -> Option<(image::DynamicImage, Option<u64>)> {
        pipeline.by_name("src")?.set_property("uri", file_uri(path));
        let sink = pipeline.by_name("sink")?.downcast::<AppSink>().ok()?;
        pipeline.set_state(gst::State::Paused).ok()?;
        let timeout = gst::ClockTime::from_mseconds(VIDEO_TIMEOUT.as_millis() as u64);
        let (result, _, _) = pipeline.state(timeout);
        result.ok()?;
        let length = pipeline.query_duration::<gst::ClockTime>().map(|d| d.mseconds());
        if let Some(total) = length.filter(|ms| *ms > 2_000) {
            let at = gst::ClockTime::from_mseconds((total / 10).max(1_000));
            if pipeline.seek_simple(gst::SeekFlags::FLUSH | gst::SeekFlags::KEY_UNIT, at).is_ok() {
                let _ = pipeline.state(timeout);
            }
        }
        let sample = sink.try_pull_preroll(timeout)?;
        let info = VideoInfo::from_caps(sample.caps()?).ok()?;
        let buffer = sample.buffer()?.map_readable().ok()?;
        let (width, height) = (info.width(), info.height());
        if width == 0 || height == 0 || width > 16_384 || height > 16_384 {
            return None;
        }
        let stride = usize::try_from(*info.stride().first()?).ok()?;
        let row = usize::try_from(width).ok()?.checked_mul(4)?;
        if stride < row {
            return None;
        }
        let total = row.checked_mul(usize::try_from(height).ok()?)?;
        let data = buffer.as_slice();
        let mut rgba = Vec::with_capacity(total);
        for y in 0..height as usize {
            let start = y.checked_mul(stride)?;
            let end = start.checked_add(row)?;
            rgba.extend_from_slice(data.get(start..end)?);
        }
        let frame = image::RgbaImage::from_raw(width, height, rgba)?;
        Some((image::DynamicImage::ImageRgba8(frame), length))
    };
    grab()
}

// --- the worker --------------------------------------------------------------

const LIGHT_DECODERS: usize = 4;
const HEAVY_DECODERS: usize = 2;
const SLOW_DECODERS: usize = 2;
// File size is a cheap, conservative proxy; never open a header to classify.
const LARGE_IMAGE_BYTES: u64 = 24_000_000;
const MOUNT_REFRESH: Duration = Duration::from_secs(5);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Speed { Fast, Slow }

/// Device speeds from mountinfo, with aliases for btrfs subvolumes whose st_dev
/// differs from the mount's third field. Requests need no ancestor inspection.
#[derive(Clone)]
struct Disks {
    devices: HashMap<u64, Speed>,
    mounts: Vec<(PathBuf, Speed, bool)>,
    refreshed: std::time::Instant,
}

impl Disks {
    fn load() -> Self {
        Self::from_mountinfo(&std::fs::read("/proc/self/mountinfo").unwrap_or_default(), Path::new("/sys/class/block"))
    }

    fn from_mountinfo(info: &[u8], sysfs: &Path) -> Self {
        let mut disks = HashMap::new();
        let mut mounts = Vec::new();
        for line in info.split(|&b| b == b'\n') {
            let fields: Vec<_> = line.split(u8::is_ascii_whitespace).filter(|s| !s.is_empty()).collect();
            let Some(separator) = fields.iter().position(|&s| s == b"-") else { continue };
            if separator < 6 || fields.len() < separator + 4 { continue; }
            let Some(device) = std::str::from_utf8(fields[2]).ok().and_then(|s| s.split_once(':'))
                .and_then(|(major, minor)| Some(libc::makedev(major.parse().ok()?, minor.parse().ok()?))) else { continue };
            // Bind mounts have the same device and need no further sysfs IO.
            let filesystem = fields[separator + 1];
            let speed = *disks.entry(device).or_insert_with(|| {
                if matches!(filesystem, b"tmpfs" | b"ramfs") { return Speed::Fast; }
                if matches!(filesystem, b"nfs" | b"nfs4" | b"cifs" | b"smb3" | b"sshfs" | b"fuse" | b"fuseblk")
                    || filesystem.starts_with(b"fuse.") { return Speed::Slow; }
                let source = mount_path(fields[separator + 2]);
                if !source.starts_with("/dev") { return Speed::Slow; }
                let source = std::fs::canonicalize(&source).unwrap_or(source);
                let Some(name) = source.file_name() else { return Speed::Slow };
                let node = sysfs.join(name);
                let node = std::fs::canonicalize(&node).unwrap_or(node);
                let flag = std::fs::read_to_string(node.join("queue/rotational")).or_else(|_| {
                    std::fs::read_to_string(node.parent().unwrap_or(&node).join("queue/rotational"))
                });
                if flag.is_ok_and(|value| value.trim() == "0") { Speed::Fast } else { Speed::Slow }
            });
            mounts.push((mount_path(fields[4]), speed, filesystem == b"btrfs"));
        }
        mounts.sort_by_key(|(path, _, _)| std::cmp::Reverse(path.components().count()));
        Self { devices: disks, mounts, refreshed: std::time::Instant::now() }
    }

    fn speed(&mut self, device: u64, path: &Path) -> Speed {
        if let Some(&speed) = self.devices.get(&device) { return speed; }
        // Longest containing mount wins, including overmounts. Only btrfs
        // anonymous subvolume devices inherit their mount's source speed.
        let speed = self.mounts.iter().find(|(mount, _, _)| path.starts_with(mount))
            .filter(|(_, _, btrfs)| *btrfs && libc::major(device) == 0).map_or(Speed::Slow, |(_, speed, _)| *speed);
        self.devices.insert(device, speed);
        speed
    }
}

fn disk_speed(disks: &Mutex<Disks>, device: u64, path: &Path) -> Speed {
    let refresh = {
        let mut table = disks.lock().unwrap_or_else(|e| e.into_inner());
        let refresh = !table.devices.contains_key(&device) && table.refreshed.elapsed() >= MOUNT_REFRESH;
        if refresh { table.refreshed = std::time::Instant::now(); }
        refresh
    };
    if refresh {
        // No IO under any mutex. Reserving the refresh time above makes this
        // snapshot shared by all six decoders, at most once every five seconds.
        let fresh = Disks::load();
        let mut table = disks.lock().unwrap_or_else(|e| e.into_inner());
        table.devices.extend(fresh.devices);
        table.mounts = fresh.mounts;
    }
    disks.lock().unwrap_or_else(|e| e.into_inner()).speed(device, path)

}

fn mount_path(escaped: &[u8]) -> PathBuf {
    use std::os::unix::ffi::OsStringExt;
    let mut bytes = Vec::with_capacity(escaped.len());
    let mut i = 0;
    while i < escaped.len() {
        if escaped[i] == b'\\' && i + 3 < escaped.len()
            && escaped[i + 1..i + 4].iter().all(|b| (b'0'..=b'7').contains(b)) {
            let octal = &escaped[i + 1..i + 4];
            bytes.push(((octal[0] - b'0') as u16 * 64 + (octal[1] - b'0') as u16 * 8 + (octal[2] - b'0') as u16) as u8);
            i += 4;
        } else {
            bytes.push(escaped[i]);
            i += 1;
        }
    }
    std::ffi::OsString::from_vec(bytes).into()
}

struct Job {
    request: ThumbRequest,
    source: Option<ThumbSource>,
    disk: Option<(u64, Speed)>,
}

impl Job {
    fn new(request: ThumbRequest) -> Self {
        Self { source: source_for(&request.path), request, disk: None }
    }
}

#[derive(Default)]
struct Requests {
    wanted: HashMap<ThumbRequest, usize>,
    working: HashSet<ThumbRequest>,
    cache: VecDeque<Job>,
    light: VecDeque<Job>,
    heavy: VecDeque<Job>,
    active_disks: HashMap<u64, usize>,
    closed: bool,
}

#[derive(Default)]
struct Scheduler {
    requests: Mutex<Requests>,
    ready: Condvar,
    stop: AtomicBool,
}

impl Scheduler {
    fn replace(&self, list: Vec<ThumbRequest>) {
        let mut state = self.requests.lock().unwrap_or_else(|e| e.into_inner());
        let mut ranks = HashMap::new();
        for request in list {
            let next = ranks.len();
            ranks.entry(request).or_insert(next);
        }
        let Requests { light, heavy, working, .. } = &mut *state;
        for jobs in [light, heavy] {
            jobs.retain(|job| {
                if ranks.contains_key(&job.request) { return true; }
                working.remove(&job.request);
                false
            });
            jobs.make_contiguous().sort_by_key(|job| (job.source != Some(ThumbSource::Text), ranks[&job.request]));
        }
        state.cache.clear();
        let mut list: Vec<_> = ranks.keys().cloned().collect();
        list.sort_by_key(|request| ranks[request]);
        for request in list {
            if state.working.contains(&request) { continue; }
            let job = Job::new(request);
            if job.source == Some(ThumbSource::Text) {
                state.working.insert(job.request.clone());
                state.light.push_back(job);
            } else { state.cache.push_back(job); }
        }
        // Insert texts as one stable block, preserving their screen order.
        state.light.make_contiguous().sort_by_key(|job| (job.source != Some(ThumbSource::Text), ranks[&job.request]));
        state.wanted = ranks;
        self.ready.notify_all();
    }

    fn next_cache(&self) -> Option<Job> {
        let mut state = self.requests.lock().unwrap_or_else(|e| e.into_inner());
        loop {
            if state.closed { return None; }
            if let Some(job) = state.cache.pop_front() {
                state.working.insert(job.request.clone());
                return Some(job);
            }
            state = self.ready.wait(state).unwrap_or_else(|e| e.into_inner());
        }
    }

    fn complete(&self, request: &ThumbRequest, event: ThumbEvent, events: &Sender<ThumbEvent>, wake: &dyn Fn()) {
        let mut state = self.requests.lock().unwrap_or_else(|e| e.into_inner());
        state.working.remove(request);
        let wanted = state.wanted.contains_key(request);
        drop(state);
        if wanted && events.send(event).is_ok() { wake(); }
    }

    fn release(&self, job: &Job) {
        if let Some((device, Speed::Slow)) = job.disk {
            let mut state = self.requests.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(count) = state.active_disks.get_mut(&device) {
                *count -= 1;
                if *count == 0 { state.active_disks.remove(&device); }
            }
            self.ready.notify_all();
        }
    }

    fn enqueue(state: &mut Requests, job: Job, heavy: bool) {
        if !state.wanted.contains_key(&job.request) {
            state.working.remove(&job.request);
            return;
        }
        let jobs = if heavy { &mut state.heavy } else { &mut state.light };
        let key = |job: &Job| (job.source != Some(ThumbSource::Text), state.wanted[&job.request]);
        let rank = key(&job);
        let position = jobs.iter().position(|queued| key(queued) > rank).unwrap_or(jobs.len());
        jobs.insert(position, job);
    }

    fn take(&self, heavy: bool) -> Option<Job> {
        let mut state = self.requests.lock().unwrap_or_else(|e| e.into_inner());
        loop {
            if state.closed { return None; }
            let Requests { light, heavy: heavy_jobs, active_disks, .. } = &mut *state;
            if heavy {
                if let Some(job) = Self::take_from(heavy_jobs, active_disks) { return Some(job); }
            }
            if let Some(job) = Self::take_from(light, active_disks) { return Some(job); }
            state = self.ready.wait(state).unwrap_or_else(|e| e.into_inner());
        }
    }

    fn take_from(jobs: &mut VecDeque<Job>, active: &mut HashMap<u64, usize>) -> Option<Job> {
        let position = jobs.iter().position(|job| match job.disk {
            Some((device, Speed::Slow)) => active.get(&device).copied().unwrap_or(0) < SLOW_DECODERS,
            _ => true,
        })?;
        let job = jobs.remove(position)?;
        if let Some((device, Speed::Slow)) = job.disk { *active.entry(device).or_default() += 1; }
        Some(job)
    }
}

pub struct Thumbnailer {
    wanted: Option<Sender<Vec<ThumbRequest>>>,
    events: Receiver<ThumbEvent>,
    shared: Arc<Scheduler>,
    threads: Vec<std::thread::JoinHandle<()>>,
}

type Renderer = dyn Fn(&Path, &Job, &AtomicBool) -> ThumbEvent + Send + Sync;

impl Thumbnailer {
    /// `wake` runs after every answer, so the UI repaints without polling.
    pub fn spawn(root: PathBuf, wake: impl Fn() + Send + Sync + 'static) -> Self {
        let backend: (Option<Disks>, Arc<Renderer>) = (None, Arc::new(render_regular_thumbnail));
        #[cfg(test)]
        let backend = scheduler_tests::BACKEND.with(|slot| slot.borrow_mut().take()).unwrap_or(backend);
        Self::start(root, Arc::new(wake), backend.0, backend.1)
    }

    // Shared by every caller of spawn. Boundary fixtures never replace cache,
    // classification, queueing or disk admission.
    fn start(root: PathBuf, wake: Arc<dyn Fn() + Send + Sync>, disks: Option<Disks>, render: Arc<Renderer>) -> Self {
        let (wanted, wanted_rx) = mpsc::channel::<Vec<ThumbRequest>>();
        let (events_tx, events) = mpsc::channel();
        let shared = Arc::new(Scheduler::default());
        let mut threads = Vec::new();
        if cfg!(not(test)) {
            let prune_root = root.clone();
            let _ = std::thread::Builder::new().name("quack-thumb-prune".into()).spawn(move || {
                let _ = prune_cache_dir(&prune_root, 512 * 1024 * 1024, Duration::from_secs(30 * 24 * 3600));
            });
        }
        let control = shared.clone();
        threads.push(std::thread::Builder::new().name("quack-thumbs".into()).spawn(move || {
            for mut list in &wanted_rx {
                // Skip superseded screens already in the channel.
                for newer in wanted_rx.try_iter() { list = newer; }
                control.replace(list);
            }
            control.requests.lock().unwrap_or_else(|e| e.into_inner()).closed = true;
            control.ready.notify_all();
        }).expect("thumbnail dispatcher"));

        for index in 0..2 {
            let shared = shared.clone();
            let events = events_tx.clone();
            let root = root.clone();
            let wake = wake.clone();
            threads.push(std::thread::Builder::new().name(format!("quack-thumb-cache-{index}"))
                .spawn(move || cache_loop(&root, &shared, &events, &*wake))
                .expect("thumbnail cache worker"));
        }
        let tables = std::sync::OnceLock::new();
        if let Some(disks) = disks { let _ = tables.set(Mutex::new(disks)); }
        let disks = Arc::new(tables);
        #[cfg(test)]
        let metadata = scheduler_tests::METADATA.with(|slot| slot.borrow().clone());
        for (heavy, count) in [(false, LIGHT_DECODERS), (true, HEAVY_DECODERS)] {
            for index in 0..count {
                let shared = shared.clone();
                let events = events_tx.clone();
                let root = root.clone();
                let wake = wake.clone();
                let render = render.clone();
                let disks = disks.clone();
                #[cfg(test)]
                let metadata = metadata.clone();
                threads.push(std::thread::Builder::new().name(format!("quack-thumb-{}-{index}", if heavy { "heavy" } else { "light" }))
                    .spawn(move || {
                        #[cfg(test)]
                        scheduler_tests::METADATA.with(|slot| *slot.borrow_mut() = metadata);
                        decode_loop(&root, &shared, heavy, &events, &*wake, &*render, &disks)
                    })
                    .expect("thumbnail decoder"));
            }
        }
        Self { wanted: Some(wanted), events, shared, threads }
    }

    /// Replaces the queue with what is on screen now, most wanted first.
    pub fn want(&self, requests: Vec<ThumbRequest>) {
        if let Some(wanted) = &self.wanted {
            let _ = wanted.send(requests);
        }
    }

    /// Stops dispatcher and worker threads and joins them.
    pub fn shutdown(mut self) {
        self.wanted.take();
        self.shared.stop.store(true, Ordering::Relaxed);
        {
            let mut state = self.shared.requests.lock().unwrap_or_else(|e| e.into_inner());
            state.closed = true;
            state.cache.clear();
            state.light.clear();
            state.heavy.clear();
            self.shared.ready.notify_all();
        }
        for handle in self.threads.drain(..) {
            let _ = handle.join();
        }
    }

    pub fn drain(&self) -> impl Iterator<Item = ThumbEvent> + '_ {
        self.events.try_iter()
    }
}

fn failed_request(request: &ThumbRequest) -> ThumbEvent {
    ThumbEvent::Failed(ThumbFailed { path: request.path.clone(), mtime: request.mtime, transient: false })
}

/// The cache lane never stats, opens or classifies the source file.
fn cache_loop(root: &Path, shared: &Scheduler, events: &Sender<ThumbEvent>, wake: &dyn Fn()) {
    while let Some(job) = shared.next_cache() {
        let request = &job.request;
        let event = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| cached_thumbnail(root, request)))
            .unwrap_or_else(|_| Some(failed_request(request)));
        if let Some(event) = event {
            shared.complete(request, event, events, wake);
        } else {
            let mut state = shared.requests.lock().unwrap_or_else(|e| e.into_inner());
            Scheduler::enqueue(&mut state, job, false);
            shared.ready.notify_all();
        }
    }
}

fn source_metadata(path: &Path) -> std::io::Result<std::fs::Metadata> {
    #[cfg(test)]
    if let Some(hook) = scheduler_tests::METADATA.with(|slot| slot.borrow().clone()) { return hook(path); }
    std::fs::metadata(path)
}

#[allow(clippy::too_many_arguments)]
fn decode_loop(root: &Path, shared: &Scheduler, heavy: bool, events: &Sender<ThumbEvent>, wake: &dyn Fn(), render: &Renderer, disks: &std::sync::OnceLock<Mutex<Disks>>) {
    let disks = disks.get_or_init(|| Mutex::new(Disks::load()));
    use std::os::unix::fs::MetadataExt;
    while let Some(mut job) = shared.take(heavy) {
        if job.disk.is_none() {
            // Each decoder classifies its own job, with one stat and no mutex.
            let Some(metadata) = source_metadata(&job.request.path).ok().filter(|md| md.is_file() || md.is_dir()) else {
                shared.complete(&job.request, failed_request(&job.request), events, wake);
                continue;
            };
            if metadata.is_dir() { job.source = Some(ThumbSource::Folder); }
            let device = metadata.dev();
            job.disk = Some((device, disk_speed(disks, device, &job.request.path)));
            let needs_heavy = matches!(job.source, Some(ThumbSource::Video | ThumbSource::Audio | ThumbSource::Pdf | ThumbSource::OpenDocument | ThumbSource::Magick | ThumbSource::Comic | ThumbSource::Epub))
                || (job.source == Some(ThumbSource::Image) && metadata.len() > LARGE_IMAGE_BYTES);
            let mut state = shared.requests.lock().unwrap_or_else(|e| e.into_inner());
            let full = job.disk.is_some_and(|(dev, speed)| speed == Speed::Slow && state.active_disks.get(&dev).copied().unwrap_or(0) >= SLOW_DECODERS);
            if (needs_heavy && !heavy) || full {
                Scheduler::enqueue(&mut state, job, needs_heavy);
                shared.ready.notify_all();
                continue;
            }
            if let Some((device, Speed::Slow)) = job.disk { *state.active_disks.entry(device).or_default() += 1; }
        }
        let wanted = {
            let mut state = shared.requests.lock().unwrap_or_else(|e| e.into_inner());
            let wanted = state.wanted.contains_key(&job.request);
            if !wanted { state.working.remove(&job.request); }
            wanted
        };
        let event = wanted.then(|| std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| render(root, &job, &shared.stop)))
            .unwrap_or_else(|_| failed_request(&job.request)));
        shared.release(&job);
        if let Some(event) = event { shared.complete(&job.request, event, events, wake); }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn magick_reads_pictures_image_cannot_and_reports_their_size() {
        let program = qk_core::actions::magick_path();
        if Command::new(&program).arg("-version").output().is_err() {
            return;
        }
        let dir = std::env::temp_dir().join(format!("quack-magick-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let png = dir.join("base.png");
        image::RgbaImage::from_pixel(300, 120, image::Rgba([200, 30, 30, 255])).save(&png).unwrap();
        for ext in ["heic", "avif", "jxl", "psd"] {
            let file = dir.join(format!("a.{ext}"));
            let made = Command::new(&program).arg(&png).arg(&file).status().unwrap();
            if !made.success() {
                continue;
            }
            assert_eq!(source_for(&file), Some(ThumbSource::Magick));
            let (picture, size) = magick(&file, 100).unwrap_or_else(|| panic!("{ext} unread"));
            assert_eq!(size, [300, 120], "{ext}");
            assert_eq!(picture.width(), 100, "{ext}");
        }
        // A broken file is refused, not hung on.
        let broken = dir.join("broken.heic");
        std::fs::write(&broken, b"not a picture").unwrap();
        assert!(magick(&broken, 100).is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }
    use std::collections::HashSet;

    pub(super) fn answer(root: &Path, request: &ThumbRequest) -> ThumbEvent {
        let worker = Thumbnailer::spawn(root.to_path_buf(), || {});
        worker.want(vec![request.clone()]);
        worker.events.recv_timeout(Duration::from_secs(30)).expect("thumbnail response")
    }

    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("quack-thumb-test-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn a_folder_answers_with_its_first_photos() {
        // The folder's own name says nothing, even when it ends like a picture's.
        let dir = scratch("folder.png");
        let folder = |path: &Path| ThumbRequest {
            path: path.into(),
            mtime: std::fs::metadata(path).unwrap().modified().unwrap(),
            size: ThumbSize::Normal,
        };
        assert!(matches!(answer(&dir.join("cache"), &folder(&dir)), ThumbEvent::Failed(f) if !f.transient));
        for name in ["10.png", "2.jpg", "3.JPEG", ".0.png", "1.txt", "1.svg"] {
            std::fs::write(dir.join(name), b"x").unwrap();
        }
        std::fs::create_dir(dir.join("1.png")).unwrap();
        let ThumbEvent::Folder { path, photos, .. } = answer(&dir.join("cache"), &folder(&dir)) else { panic!("no photos") };
        assert_eq!(path, dir);
        assert_eq!(photos.iter().map(|(p, _)| p.file_name().unwrap().to_str().unwrap()).collect::<Vec<_>>(), ["2.jpg", "3.JPEG"]);
        assert_eq!(photos[0].1, std::fs::metadata(dir.join("2.jpg")).unwrap().modified().unwrap());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn thumb_uri_escapes_like_the_spec() {
        assert_eq!(file_uri(Path::new("/home/a b/ção#1.png")), "file:///home/a%20b/%C3%A7%C3%A3o%231.png");
    }

    #[test]
    fn the_size_asked_covers_the_picture_on_screen() {
        assert_eq!(ThumbSize::for_side(26.0), ThumbSize::Normal);
        assert_eq!(ThumbSize::for_side(128.0), ThumbSize::Normal);
        assert_eq!(ThumbSize::for_side(192.0), ThumbSize::Large);
        assert_eq!(ThumbSize::for_side(264.0), ThumbSize::XLarge);
        assert_eq!(ThumbSize::for_side(3000.0), ThumbSize::XLarge);
        assert!(ThumbSize::XLarge > ThumbSize::Large && ThumbSize::Large > ThumbSize::Normal);
    }

    #[test]
    fn thumb_name_is_the_md5_of_the_uri() {
        let file = cache_path(Path::new("/c"), Path::new("/tmp/a.png"), ThumbSize::Large);
        assert_eq!(file, PathBuf::from("/c/large/a04bfd79b77efaccf5f6adb271b86f1e.png"));
    }

    #[test]
    fn thumb_of_an_image_is_cached_and_reused() {
        let dir = scratch("image");
        let picture = dir.join("foto.png");
        image::RgbaImage::from_pixel(600, 300, image::Rgba([200, 10, 10, 255])).save(&picture).unwrap();
        let mtime = std::fs::metadata(&picture).unwrap().modified().unwrap();
        let root = dir.join("cache");
        let request = ThumbRequest { path: picture.clone(), mtime, size: ThumbSize::Large };
        let ThumbEvent::Ready(first) = answer(&root, &request) else { panic!("no thumbnail") };
        assert_eq!(first.image.size, [256, 128]);
        let cached = cache_path(&root, &picture, ThumbSize::Large);
        assert!(cached.exists());
        // The cached copy answers while the source stays the same...
        std::fs::write(&picture, b"not a png anymore").unwrap();
        let ThumbEvent::Ready(again) = answer(&root, &request) else { panic!("cache ignored") };
        assert_eq!(again.image.size, [256, 128]);
        // ...and a newer mtime makes it stale.
        let newer = ThumbRequest { mtime: mtime + Duration::from_secs(5), ..request };
        assert!(matches!(answer(&root, &newer), ThumbEvent::Failed(_)));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn thumb_failure_is_remembered() {
        let dir = scratch("fail");
        let broken = dir.join("quebrada.png");
        std::fs::write(&broken, b"nope").unwrap();
        let mtime = std::fs::metadata(&broken).unwrap().modified().unwrap();
        let root = dir.join("cache");
        let request = ThumbRequest { path: broken.clone(), mtime, size: ThumbSize::Large };
        assert!(matches!(answer(&root, &request), ThumbEvent::Failed(_)));
        assert!(fail_path(&root, &broken).exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn thumb_of_text_is_an_excerpt_and_touches_no_cache() {
        let dir = scratch("text");
        let notes = dir.join("notas.md");
        std::fs::write(&notes, "# Título\n- item\n").unwrap();
        let mtime = std::fs::metadata(&notes).unwrap().modified().unwrap();
        let root = dir.join("cache");
        let request = ThumbRequest { path: notes, mtime, size: ThumbSize::Large };
        match answer(&root, &request) {
            ThumbEvent::Text { excerpt, .. } => assert_eq!(excerpt, "# Título\n- item\n"),
            _ => panic!("expected text"),
        }
        assert!(!root.exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn thumb_of_an_svg_renders() {
        let dir = scratch("svg");
        let logo = dir.join("logo.svg");
        let svg = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 100 50"><rect width="100" height="50" fill="#333"/></svg>"##;
        std::fs::write(&logo, svg).unwrap();
        let mtime = std::fs::metadata(&logo).unwrap().modified().unwrap();
        let request = ThumbRequest { path: logo, mtime, size: ThumbSize::Normal };
        let ThumbEvent::Ready(ready) = answer(&dir.join("cache"), &request) else { panic!("no svg") };
        assert_eq!(ready.image.size, [128, 64]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn thumb_of_a_video_is_a_frame_with_its_length() {
        let dir = scratch("video");
        let clip = dir.join("clip.mp4");
        let made = Command::new("ffmpeg")
            .args([
                "-loglevel",
                "error",
                "-y",
                "-f",
                "lavfi",
                "-i",
                "testsrc=size=320x180:duration=3:rate=10",
            ])
            .args(["-pix_fmt", "yuv420p"])
            .arg(&clip)
            .status()
            .is_ok_and(|s| s.success());
        if !made {
            eprintln!("no ffmpeg: video test skipped");
            return;
        }
        let mtime = std::fs::metadata(&clip).unwrap().modified().unwrap();
        let request = ThumbRequest { path: clip, mtime, size: ThumbSize::Large };
        // A loaded machine can push the first GStreamer preroll past its timeout.
        let ready = (0..3)
            .find_map(|_| match answer(&dir.join("cache"), &request) {
                ThumbEvent::Ready(ready) => Some(ready),
                _ => None,
            })
            .expect("no frame");
        assert_eq!(ready.image.size, [256, 144]);
        assert!(ready.length_ms.is_some_and(|ms| (2_900..=3_100).contains(&ms)), "{:?}", ready.length_ms);
        // The cached copy keeps the length, in whole seconds.
        let ThumbEvent::Ready(again) = answer(&dir.join("cache"), &request) else { panic!("no cache") };
        assert_eq!(again.length_ms, Some(3_000));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn thumb_never_opens_a_fifo() {
        let dir = scratch("fifo");
        let pipe = dir.join("saida.txt");
        assert!(Command::new("mkfifo").arg(&pipe).status().is_ok_and(|s| s.success()));
        let request = ThumbRequest { path: pipe, mtime: SystemTime::now(), size: ThumbSize::Large };
        // Would block forever if it tried to read the excerpt.
        assert!(matches!(answer(&dir.join("cache"), &request), ThumbEvent::Failed(_)));
        let alias = dir.join("alias.txt");
        std::os::unix::fs::symlink(&request.path, &alias).unwrap();
        let alias = ThumbRequest { path: alias, ..request };
        assert!(matches!(answer(&dir.join("cache"), &alias), ThumbEvent::Failed(_)));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_scratch_folder_goes_whatever_was_left_in_it() {
        use std::os::unix::fs::PermissionsExt;
        let dir = ScratchDir::new("scratch-test").unwrap();
        let (path, closed) = (dir.path().to_path_buf(), dir.path().join("a/b"));
        std::fs::create_dir_all(closed.join("c")).unwrap();
        for folder in [&closed, &path] {
            std::fs::set_permissions(folder, std::fs::Permissions::from_mode(0o000)).unwrap();
        }
        drop(dir);
        assert!(!path.exists());
    }

    #[test]
    fn a_worker_cannot_answer_more_than_it_was_asked() {
        let answer = |width: u32, height: u32, pixels: usize| {
            let mut answer = vec![2];
            answer.extend(width.to_le_bytes());
            answer.extend(height.to_le_bytes());
            answer.resize(ANSWER_HEADER + pixels, 0);
            from_worker(&answer, 256)
        };
        assert!(matches!(answer(256, 1, 1024), Some(Rendered::Picture { .. })));
        // The first has the bytes of a 256 × 256, and a side no graphics card takes.
        for (width, height, pixels) in [(65536, 1, 262_144), (1, 257, 1028), (0, 1, 0), (2, 2, 15)] {
            assert!(answer(width, height, pixels).is_none(), "{width} × {height}");
        }
    }

    #[test]
    fn thumb_worker_answers_what_is_wanted() {
        let dir = scratch("worker");
        let mut requests = Vec::new();
        for i in 0..6 {
            let file = dir.join(format!("{i}.txt"));
            std::fs::write(&file, format!("arquivo {i}\n")).unwrap();
            let mtime = std::fs::metadata(&file).unwrap().modified().unwrap();
            requests.push(ThumbRequest { path: file, mtime, size: ThumbSize::Large });
        }
        let worker = Thumbnailer::spawn(dir.join("cache"), || {});
        worker.want(requests.clone());
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        let mut seen = HashSet::new();
        while seen.len() < requests.len() && std::time::Instant::now() < deadline {
            for event in worker.drain() {
                if let ThumbEvent::Text { path, .. } = event {
                    seen.insert(path);
                }
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(seen.len(), requests.len());
        let _ = std::fs::remove_dir_all(&dir);
    }
}

#[cfg(test)]
mod fontless_tests {
    use super::*;

    #[test]
    fn duck_mark_matches_the_font_aware_renderer_at_each_scale() {
        let svg = include_bytes!("../../../assets/brand/quack-mark.svg");
        assert!(!std::str::from_utf8(svg).unwrap().contains("<text"));
        for px in [22, 44, 88] {
            let (expected, size) = svg_data(svg, px).unwrap();
            let (actual, actual_size) = svg_data_without_fonts(svg, px).unwrap();
            assert_eq!(size, actual_size);
            assert_eq!(expected.to_rgba8(), actual.to_rgba8());
        }
    }
}

#[cfg(test)]
mod process_tests {
    use super::*;
    use super::tests::answer;
    #[test]
    fn child_wait_preserves_exit_status_and_kills_and_reaps_at_deadline() {
        let mut child = Command::new("sh").args(["-c", "exit 7"]).spawn().unwrap();
        assert_eq!(
            wait_with_timeout(&mut child, Duration::from_secs(2))
                .unwrap()
                .code(),
            Some(7)
        );
        let mut child = Command::new("sleep").arg("30").spawn().unwrap();
        let start = std::time::Instant::now();
        assert!(wait_with_timeout(&mut child, Duration::from_millis(40)).is_none());
        assert!(start.elapsed() < Duration::from_secs(2));
        assert!(child.try_wait().unwrap().is_some());
    }

    #[test]
    fn waitid_error_falls_back_to_wait_and_preserves_the_deadline() {
        let mut child = Command::new("sh").args(["-c", "sleep 0.05; exit 9"]).spawn().unwrap();
        let error = |_: u32| Err(std::io::Error::from_raw_os_error(libc::EINVAL));
        assert_eq!(wait_without_pidfd_using(&mut child, Duration::from_secs(2), false, None, error).and_then(|s| s.code()), Some(9));
        let mut child = Command::new("sleep").arg("30").spawn().unwrap();
        let start = std::time::Instant::now();
        assert!(wait_without_pidfd_using(&mut child, Duration::from_millis(40), false, None, error).is_none());
        assert!(start.elapsed() < Duration::from_secs(2));
        assert!(child.try_wait().unwrap().is_some());
    }

    #[test]
    fn corrupt_jpeg_records_failure() {
        let dir =
            std::env::temp_dir().join(format!("quack-thumb-broken-jpeg-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("broken.jpg");
        std::fs::write(&path, [0xff, 0xd8, 0xff, 0xe0, 0, 16, 0, 0]).unwrap();
        let request = ThumbRequest {
            mtime: std::fs::metadata(&path).unwrap().modified().unwrap(),
            path,
            size: ThumbSize::Large,
        };
        let root = dir.join("cache");
        assert!(matches!(
            answer(&root, &request),
            ThumbEvent::Failed(ThumbFailed {
                transient: false,
                ..
            })
        ));
        assert!(fail_path(&root, &request.path).exists());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn child_wait_without_pidfd_waits_for_completion() {
        let mut child = Command::new("sh").args(["-c", "sleep 0.05; exit 7"]).spawn().unwrap();
        assert_eq!(wait_with_timeout_using(&mut child, Duration::from_secs(2), false, false, None).and_then(|s| s.code()), Some(7));
        let mut child = Command::new("sleep").arg("30").spawn().unwrap();
        let start = std::time::Instant::now();
        assert!(wait_with_timeout_using(&mut child, Duration::from_millis(40), false, false, None).is_none());
        assert!(start.elapsed() < Duration::from_secs(2));
        assert!(child.try_wait().unwrap().is_some());
    }

}

#[cfg(test)]
mod scheduler_tests {
    use super::*;
    use std::os::unix::fs::{symlink, MetadataExt};

    const DEADLINE: Duration = Duration::from_secs(5);
    // Per-test-thread boundary injection; all tests enter through public spawn.
    // No alternate scheduler or process-global environment changes are needed.
    type MetadataHook = dyn Fn(&Path) -> std::io::Result<std::fs::Metadata> + Send + Sync;
    thread_local! {
        pub(super) static METADATA: std::cell::RefCell<Option<Arc<MetadataHook>>> = const { std::cell::RefCell::new(None) };
        pub(super) static BACKEND: std::cell::RefCell<Option<(Option<Disks>, Arc<Renderer>)>> = const { std::cell::RefCell::new(None) };
    }

    struct Fixture(PathBuf);
    impl Fixture {
        fn new(name: &str) -> Self {
            let path = std::env::temp_dir().join(format!("quack-3d-{}-{name}", std::process::id()));
            std::fs::create_dir_all(&path).unwrap();
            Self(path)
        }
        fn file(&self, name: &str) -> ThumbRequest {
            let path = self.0.join(name);
            if path.extension().is_some_and(|ext| ext == "png") {
                image::RgbaImage::new(10, 10).save(&path).unwrap();
            } else { std::fs::write(&path, "excerpt").unwrap(); }
            ThumbRequest { path, mtime: UNIX_EPOCH, size: ThumbSize::Large }
        }
    }
    impl Drop for Fixture {
        fn drop(&mut self) { let _ = std::fs::remove_dir_all(&self.0); }
    }

    #[derive(Default)]
    struct Gate {
        state: Mutex<(bool, HashSet<PathBuf>)>,
        changed: Condvar,
    }
    impl Gate {
        fn release(&self, path: &Path) {
            self.state.lock().unwrap_or_else(|e| e.into_inner()).1.insert(path.to_path_buf());
            self.changed.notify_all();
        }
        fn open(&self) {
            self.state.lock().unwrap_or_else(|e| e.into_inner()).0 = true;
            self.changed.notify_all();
        }
    }
    struct Probe {
        gate: Arc<Gate>,
        entered: Receiver<(PathBuf, String)>,
    }
    impl Drop for Probe { fn drop(&mut self) { self.gate.open(); } }
    impl Probe {
        fn start(f: &Fixture, disks: Option<Disks>) -> (Thumbnailer, Self) {
            let gate = Arc::new(Gate::default());
            let hold = gate.clone();
            let (tx, entered) = mpsc::channel();
            let render = Arc::new(move |_: &Path, job: &Job, _: &AtomicBool| {
                let request = &job.request;
                tx.send((request.path.clone(), std::thread::current().name().unwrap().to_owned())).unwrap();
                if request.path.file_name().unwrap().to_string_lossy().starts_with("hold") {
                    let mut state = hold.state.lock().unwrap_or_else(|e| e.into_inner());
                    while !state.0 && !state.1.contains(&request.path) {
                        state = hold.changed.wait(state).unwrap_or_else(|e| e.into_inner());
                    }
                }
                failed_request(request)
            });
            // The machine's own disk may be a slow one, which decodes fewer files at a time.
            let disks = disks.unwrap_or_else(|| {
                let mut disks = Disks::load();
                disks.devices.insert(device(&f.0), Speed::Fast);
                disks
            });
            BACKEND.with(|slot| *slot.borrow_mut() = Some((Some(disks), render)));
            let worker = Thumbnailer::spawn(f.0.join("cache"), || {});
            (worker, Self { gate, entered })
        }
        fn next(&self) -> (PathBuf, String) { self.entered.recv_timeout(DEADLINE).expect("decoder did not progress") }
    }
    fn event(worker: &Thumbnailer) -> ThumbEvent {
        worker.events.recv_timeout(DEADLINE).expect("pipeline did not answer")
    }
    fn device(path: &Path) -> u64 { std::fs::metadata(path).unwrap().dev() }

    #[test]
    fn mountinfo_maps_anonymous_devices_and_partition_parent_flags() {
        let f = Fixture::new("mounts");
        let sys = f.0.join("sys");
        for (name, rotational) in [("nvme0n1", "0"), ("sda", "1")] {
            let node = sys.join(name);
            std::fs::create_dir_all(node.join("queue")).unwrap();
            std::fs::write(node.join("queue/rotational"), rotational).unwrap();
            std::fs::create_dir(node.join(format!("{name}p3"))).unwrap();
            symlink(node.join(format!("{name}p3")), sys.join(format!("{name}p3"))).unwrap();
        }
        let info = b"30 1 0:54 / /home rw - btrfs /dev/nvme0n1p3 rw\n31 1 8:3 / /hdd rw - ext4 /dev/sdap3 rw\n32 1 0:55 / /ram rw - tmpfs tmpfs rw\n33 1 0:56 / /net rw - fuse.sshfs host:/ rw\n34 1 0:57 / /unknown rw - overlay overlay rw\n35 1 0:58 / /ram2 rw - ramfs ramfs rw\n";
        let mut disks = Disks::from_mountinfo(info, &sys);
        for (major, minor, expected) in [(0,54,Speed::Fast),(8,3,Speed::Slow),(0,55,Speed::Fast),(0,56,Speed::Slow),(0,57,Speed::Slow),(0,58,Speed::Fast)] {
            assert_eq!(disks.speed(libc::makedev(major, minor), Path::new("/")), expected, "{major}:{minor}");
        }
        // A known device never triggers another snapshot or sysfs lookup.
        std::fs::remove_dir_all(sys).unwrap();
        assert_eq!(disks.speed(libc::makedev(0,54), Path::new("/")), Speed::Fast);
        assert_eq!(disks.speed(libc::makedev(4095,4095), Path::new("/")), Speed::Slow);
    }

    #[test]
    fn btrfs_subvolume_device_can_differ_from_mountinfos_third_field() {
        let f = Fixture::new("btrfs-alias");
        let sys = f.0.join("sys");
        std::fs::create_dir_all(sys.join("sda/queue")).unwrap();
        std::fs::write(sys.join("sda/queue/rotational"), "1").unwrap();
        let reported = libc::makedev(0, 4094);
        let actual = device(&f.0);
        assert_ne!(reported, actual);
        let info = format!("10 1 0:4094 / {} rw - btrfs /dev/sda rw\n", f.0.display());
        let mut disks = Disks::from_mountinfo(info.as_bytes(), &sys);
        assert_eq!(disks.devices.get(&reported), Some(&Speed::Slow));
        assert_eq!(disks.speed(actual, &f.0.join("child.jpg")), Speed::Slow);
    }

    #[test]
    fn saturated_disk_keeps_skipped_jobs_in_their_original_positions() {
        let f = Fixture::new("stable-skip");
        let mut jobs: VecDeque<_> = (0..4).map(|i| Job {
            request: f.file(&format!("{i}.png")), source: Some(ThumbSource::Image), disk: Some((if i == 2 { 2 } else { 1 }, Speed::Slow)),
        }).collect();
        let expected: Vec<_> = [0, 1, 3].map(|i| f.0.join(format!("{i}.png"))).into();
        let mut active = HashMap::from([(1, SLOW_DECODERS)]);
        assert_eq!(Scheduler::take_from(&mut jobs, &mut active).unwrap().disk.unwrap().0, 2);
        assert_eq!(jobs.iter().map(|j| j.request.path.clone()).collect::<Vec<_>>(), expected);
    }

    #[test]
    fn idle_heavy_threads_help_six_light_jobs_concurrently() {
        let f = Fixture::new("idle-heavy");
        let light: Vec<_> = (0..6).map(|i| f.file(&format!("hold-light-{i}.png"))).collect();
        let disks = Disks { devices: HashMap::from([(device(&f.0), Speed::Fast)]), mounts: vec![], refreshed: std::time::Instant::now() };
        let (worker, probe) = Probe::start(&f, Some(disks));
        worker.want(light.clone());
        let mut threads = HashSet::new();
        let mut paths = HashSet::new();
        for _ in 0..6 {
            let (path, thread) = probe.next();
            assert!(light.iter().any(|request| request.path == path));
            threads.insert(thread);
            paths.insert(path);
        }
        assert_eq!(paths.len(), 6);
        assert_eq!(threads.len(), 6);
        assert_eq!(threads.iter().filter(|name| name.contains("heavy")).count(), 2);
        assert_eq!(threads.iter().filter(|name| name.contains("light")).count(), 4);
        probe.gate.open();
        for _ in 0..6 { event(&worker); }
    }

    fn queued(worker: &Thumbnailer, predicate: impl Fn(&Requests) -> bool) {
        let deadline = std::time::Instant::now() + DEADLINE;
        let mut state = worker.shared.requests.lock().unwrap_or_else(|e| e.into_inner());
        while !predicate(&state) {
            let remaining = deadline.saturating_duration_since(std::time::Instant::now());
            assert!(!remaining.is_zero(), "queue did not reach expected state");
            state = worker.shared.ready.wait_timeout(state, remaining).unwrap_or_else(|e| e.into_inner()).0;
        }
    }

    #[test]
    fn heavy_thread_prefers_queued_heavy_work_before_helping_light() {
        let f = Fixture::new("heavy-priority");
        let hold: Vec<_> = ["hold-0.pdf", "hold-1.pdf", "hold-0.png", "hold-1.png", "hold-2.png", "hold-3.png"].map(|name| f.file(name)).into();
        let (worker, probe) = Probe::start(&f, None);
        worker.want(hold[..2].to_vec());
        for _ in 0..2 { assert!(probe.next().1.contains("heavy")); }
        worker.want(hold.clone());
        for _ in 0..4 { assert!(probe.next().1.contains("light")); }
        let light = f.file("hold-backlog.png");
        let heavy = f.file("hold-priority.pdf");
        let later = f.file("hold-later.png");
        worker.want(hold.iter().cloned().chain([heavy.clone(), light.clone(), later.clone()]).collect());
        queued(&worker, |s| s.light.iter().any(|j| j.request == heavy) && s.light.iter().any(|j| j.request == light));
        // A light worker classifies the PDF, queues it heavy, then holds the image.
        probe.gate.release(&hold[2].path);
        assert_eq!(probe.next().0, light.path);
        event(&worker);
        queued(&worker, |s| s.heavy.iter().any(|j| j.request == heavy));
        queued(&worker, |s| s.light.iter().any(|j| j.request == later));
        probe.gate.release(&hold[0].path);
        let (path, thread) = probe.next();
        assert_eq!(path, heavy.path, "heavy worker took light work ahead of queued heavy work");
        assert!(thread.contains("heavy"));
        probe.gate.release(&heavy.path);
        let next = probe.next();
        assert_eq!(next.0, later.path);
        assert_eq!(next.1, thread);
        probe.gate.open();
        for _ in 0..8 { event(&worker); }
    }

    #[test]
    fn heavy_backlog_does_not_occupy_any_of_the_four_light_threads() {
        let f = Fixture::new("lanes");
        let heavy: Vec<_> = ["hold-0.pdf", "hold-1.mp4", "hold-2.odt", "hold-3.pdf"].map(|name| f.file(name)).into();
        let (worker, probe) = Probe::start(&f, None);
        worker.want(heavy.clone());
        for _ in 0..2 { assert!(probe.next().1.contains("heavy")); }
        let light: Vec<_> = (0..4).map(|i| f.file(&format!("hold-light-{i}.png"))).collect();
        worker.want(heavy.iter().chain(&light).cloned().collect());
        let mut threads = HashSet::new();
        for _ in 0..4 {
            let (path, thread) = probe.next();
            assert!(light.iter().any(|r| r.path == path));
            assert!(thread.contains("light"));
            threads.insert(thread);
        }
        assert_eq!(threads.len(), 4);
        assert!(probe.entered.try_recv().is_err(), "more than two heavy decodes started");
        probe.gate.open();
        for _ in 0..8 { event(&worker); }
    }

    #[test]
    fn slow_device_budget_spans_both_lanes_and_other_devices_keep_progressing() {
        let f = Fixture::new("slow");
        let slow: Vec<_> = ["hold-0.pdf", "hold-1.png", "hold-2.png", "hold-3.pdf", "hold-4.png"].map(|name| f.file(name)).into();
        // /dev/shm is a second real st_dev. Reach it through an alias in the
        // slow directory: metadata must budget the target, never its ancestor.
        let fast_dir = PathBuf::from(format!("/dev/shm/quack-3d-{}", std::process::id()));
        std::fs::create_dir_all(&fast_dir).unwrap();
        let fast_fixture = Fixture(fast_dir);
        assert_ne!(device(&f.0), device(&fast_fixture.0));
        let fast = fast_fixture.file("fast.txt");
        let alias = f.0.join("alias.txt");
        symlink(&fast.path, &alias).unwrap();
        let alias = ThumbRequest { path: alias, ..fast };
        let sys = f.0.join("sys");
        std::fs::create_dir_all(sys.join("sda/queue")).unwrap();
        std::fs::write(sys.join("sda/queue/rotational"), "1").unwrap();
        let fast_device = device(&fast_fixture.0);
        let info = format!("10 1 0:4094 / {} rw - btrfs /dev/sda rw\n11 1 {}:{} / {} rw - tmpfs tmpfs rw\n", f.0.display(), libc::major(fast_device), libc::minor(fast_device), fast_fixture.0.display());
        let disks = Disks::from_mountinfo(info.as_bytes(), &sys);
        let (worker, probe) = Probe::start(&f, Some(disks));
        worker.want(slow.clone());
        let first = probe.next().0;
        let second = probe.next().0;
        assert_ne!(first, second);
        assert!(probe.entered.try_recv().is_err());
        worker.want(slow.iter().cloned().chain([alias.clone()]).collect());
        assert_eq!(probe.next().0, alias.path, "slow disk occupied another available worker");
        event(&worker);
        assert!(probe.entered.try_recv().is_err(), "slow device exceeded two decodes");
        // Completion must notify both lanes, even with no new screen arriving.
        probe.gate.release(&first);
        event(&worker);
        let third = probe.next().0;
        assert!(slow.iter().any(|r| r.path == third));
        assert!(probe.entered.try_recv().is_err());
        probe.gate.open();
        for _ in 0..4 { event(&worker); }
    }

    #[test]
    fn replaced_screen_discards_queued_versions_and_text_precedes_images() {
        let f = Fixture::new("replace");
        let hold: Vec<_> = (0..6).map(|i| f.file(&format!("hold-{i}.png"))).collect();
        let (worker, probe) = Probe::start(&f, None);
        worker.want(hold.clone());
        for _ in 0..6 { probe.next(); }
        let old = f.file("old.txt");
        let image = f.file("backlog.png");
        worker.want(hold.iter().cloned().chain([old.clone(), image.clone()]).collect());
        queued(&worker, |s| s.light.iter().any(|j| j.request == image));
        let newer = ThumbRequest { mtime: UNIX_EPOCH + Duration::from_secs(1), ..old.clone() };
        let text = f.file("priority.txt");
        let last = f.file("last.txt");
        worker.want(hold.iter().cloned().chain([image.clone(), text.clone(), newer.clone(), last.clone()]).collect());
        queued(&worker, |s| s.wanted.contains_key(&last));
        probe.gate.release(&hold[0].path);
        event(&worker);
        for expected in [&text, &newer, &last, &image] { assert_eq!(probe.next().0, expected.path); }
        let mut versions = Vec::new();
        for _ in 0..4 {
            if let ThumbEvent::Failed(failed) = event(&worker) {
                if failed.path == old.path { versions.push(failed.mtime); }
            }
        }
        assert_eq!(versions, vec![newer.mtime]);
        assert!(probe.entered.try_recv().is_err(), "obsolete version was decoded");
        probe.gate.open();
        for _ in 0..5 { event(&worker); }
    }

    #[test]
    fn slow_metadata_does_not_block_another_device() {
        let f = Fixture::new("metadata");
        let slow = f.file("hold-stat.png");
        let fast_fixture = Fixture(PathBuf::from(format!("/dev/shm/quack-3f-meta-{}", std::process::id())));
        std::fs::create_dir_all(&fast_fixture.0).unwrap();
        assert_ne!(device(&f.0), device(&fast_fixture.0));
        let fast = fast_fixture.file("fast.png");
        let gate = Arc::new(Gate::default());
        let hold = gate.clone();
        let blocked = slow.path.clone();
        let (tx, entered) = mpsc::channel();
        METADATA.with(|slot| *slot.borrow_mut() = Some(Arc::new(move |path| {
            if path == blocked {
                let _ = tx.send(());
                let mut state = hold.state.lock().unwrap_or_else(|e| e.into_inner());
                while !state.0 { state = hold.changed.wait(state).unwrap_or_else(|e| e.into_inner()); }
            }
            std::fs::metadata(path)
        })));
        let (worker, probe) = Probe::start(&f, None);
        METADATA.with(|slot| *slot.borrow_mut() = None);
        // Always release the stat gate, even if the progress assertion panics.
        struct Release(Arc<Gate>);
        impl Drop for Release { fn drop(&mut self) { self.0.open(); } }
        let _release = Release(gate);
        worker.want(vec![slow.clone()]);
        entered.recv_timeout(DEADLINE).expect("metadata not entered");
        worker.want(vec![slow, fast.clone()]);
        assert_eq!(probe.next().0, fast.path, "slow metadata held up another disk");
        event(&worker);
    }

    #[test]
    fn mount_snapshot_keeps_unknowns_and_resolves_longest_btrfs_mount() {
        let f = Fixture::new("mount-refresh");
        let sys = f.0.join("sys");
        std::fs::create_dir_all(sys.join("nvme0n1/queue")).unwrap();
        std::fs::write(sys.join("nvme0n1/queue/rotational"), "0").unwrap();
        let info = b"10 1 0:1 / /home rw - btrfs /dev/nvme0n1 rw\n11 1 0:2 / /home/net rw - nfs server:/ rw\n";
        let mut disks = Disks::from_mountinfo(info, &sys);
        assert_eq!(disks.speed(libc::makedev(0, 1048575), Path::new("/home/subvol/a.jpg")), Speed::Fast);
        assert_eq!(disks.speed(libc::makedev(4095, 998), Path::new("/home/net/a.jpg")), Speed::Slow);
        let shared = Mutex::new(disks);
        let stamp = shared.lock().unwrap_or_else(|e| e.into_inner()).refreshed;
        for device in [libc::makedev(4095, 1000), libc::makedev(4095, 1001), libc::makedev(4095, 1000), libc::makedev(4095, 1001)] { assert_eq!(disk_speed(&shared, device, Path::new("/unknown/a")), Speed::Slow); }
        let disks = shared.lock().unwrap_or_else(|e| e.into_inner());
        assert_eq!(disks.refreshed, stamp, "mountinfo refreshed inside the five-second window");
        for device in [libc::makedev(4095, 998), libc::makedev(4095, 1000), libc::makedev(4095, 1001)] { assert_eq!(disks.devices.get(&device), Some(&Speed::Slow)); }
        drop(disks);
        shared.lock().unwrap_or_else(|e| e.into_inner()).refreshed -= MOUNT_REFRESH;
        assert_eq!(disk_speed(&shared, libc::makedev(4095, 1002), Path::new("/unknown/a")), Speed::Slow);
        let disks = shared.lock().unwrap_or_else(|e| e.into_inner());
        for device in [libc::makedev(4095, 998), libc::makedev(4095, 1000), libc::makedev(4095, 1001), libc::makedev(4095, 1002)] { assert_eq!(disks.devices.get(&device), Some(&Speed::Slow)); }
    }

    #[test]
    fn cache_and_failure_markers_answer_with_every_decoder_occupied() {
        let f = Fixture::new("cache");
        let hold: Vec<_> = ["hold-0.pdf", "hold-1.pdf", "hold-0.png", "hold-1.png", "hold-2.png", "hold-3.png"].map(|name| f.file(name)).into();
        let (worker, probe) = Probe::start(&f, None);
        worker.want(hold[..2].to_vec());
        for _ in 0..2 { assert!(probe.next().1.contains("heavy")); }
        worker.want(hold.clone());
        for _ in 0..4 { assert!(probe.next().1.contains("light")); }
        let cached = f.file("cached.png");
        let failed = f.file("failed.png");
        for (request, file) in [(&cached, cache_path(&f.0.join("cache"), &cached.path, cached.size)), (&failed, fail_path(&f.0.join("cache"), &failed.path))] {
            write_cached(&file, &file_uri(&request.path), request.mtime, &image::RgbaImage::new(1, 1), None, None).unwrap();
            std::fs::remove_file(&request.path).unwrap();
        }
        worker.want(hold.iter().cloned().chain([cached.clone(), failed.clone()]).collect());
        let answers = [event(&worker), event(&worker)];
        assert!(answers.iter().any(|e| matches!(e, ThumbEvent::Ready(ready) if ready.path == cached.path)));
        assert!(answers.iter().any(|e| matches!(e, ThumbEvent::Failed(ready) if ready.path == failed.path)));
        assert!(probe.entered.try_recv().is_err(), "a cache hit touched the renderer");
        probe.gate.open();
        for _ in 0..6 { event(&worker); }
    }

    #[test]
    fn large_image_uses_heavy_lane_and_decoder_panic_releases_disk_slot() {
        let f = Fixture::new("large");
        let picture = f.0.join("large.jpg");
        let file = std::fs::File::create(&picture).unwrap();
        file.set_len(LARGE_IMAGE_BYTES + 1).unwrap();
        let large = ThumbRequest { path: picture, mtime: UNIX_EPOCH, size: ThumbSize::Normal };
        let (worker, probe) = Probe::start(&f, None);
        worker.want(vec![large]);
        assert!(probe.next().1.contains("heavy"));
        event(&worker);
        // Repeated panics exercise the same renderer boundary as production.
        let render = Arc::new(|_: &Path, _: &Job, _: &AtomicBool| -> ThumbEvent { panic!("decoder failure") });
        let disks = Disks { devices: HashMap::from([(device(&f.0), Speed::Slow)]), mounts: vec![], refreshed: std::time::Instant::now() };
        BACKEND.with(|slot| *slot.borrow_mut() = Some((Some(disks), render)));
        let worker = Thumbnailer::spawn(f.0.join("panic-cache"), || {});
        let requests: Vec<_> = (0..8).map(|i| f.file(&format!("panic-{i}.txt"))).collect();
        worker.want(requests);
        for _ in 0..8 { assert!(matches!(event(&worker), ThumbEvent::Failed(_))); }
    }

    #[test]
    fn epub_and_audio_covers_render_to_thumbnails() {
        use std::io::Write;
        let f = Fixture::new("covers");
        let mut png_bytes = Vec::new();
        let img = image::RgbaImage::from_pixel(4, 4, image::Rgba([200, 40, 40, 255]));
        image::DynamicImage::ImageRgba8(img)
            .write_to(&mut std::io::Cursor::new(&mut png_bytes), image::ImageFormat::Png)
            .unwrap();

        // EPUB with embedded PNG cover
        let epub_path = f.0.join("capa.epub");
        {
            let mut zip = ::zip::ZipWriter::new(std::fs::File::create(&epub_path).unwrap());
            let opts = ::zip::write::SimpleFileOptions::default();
            zip.start_file("mimetype", opts).unwrap();
            zip.write_all(b"application/epub+zip").unwrap();
            zip.start_file("META-INF/container.xml", opts).unwrap();
            zip.write_all(br#"<?xml version="1.0"?><container xmlns="urn:oasis:names:tc:opendocument:xmlns:container"><rootfiles><rootfile full-path="content.opf"/></rootfiles></container>"#).unwrap();
            zip.start_file("content.opf", opts).unwrap();
            zip.write_all(br#"<?xml version="1.0"?><package xmlns="http://www.idpf.org/2007/opf" version="3.0"><manifest><item id="c" href="cover.png" properties="cover-image" media-type="image/png"/></manifest></package>"#).unwrap();
            zip.start_file("cover.png", opts).unwrap();
            zip.write_all(&png_bytes).unwrap();
            zip.finish().unwrap();
        }
        assert_eq!(source_for(&epub_path), Some(ThumbSource::Epub));
        match render(&epub_path, ThumbSource::Epub, 128) {
            Rendered::Picture { image: rgba, length_ms: None, .. } => assert_eq!((rgba.width(), rgba.height()), (4, 4)),
            _ => panic!("expected EPUB cover thumbnail"),
        }

        // MP3 with ID3v2.3 APIC cover frame + real MPEG frames via GStreamer
        let raw_mp3 = f.0.join("raw.mp3");
        gst::init().unwrap();
        let make = gst::parse::launch(
            "audiotestsrc num-buffers=5 samplesperbuffer=1152 ! lamemp3enc ! filesink name=file",
        )
        .unwrap()
        .downcast::<gst::Pipeline>()
        .unwrap();
        make.by_name("file").unwrap().set_property("location", &raw_mp3);
        make.set_state(gst::State::Playing).unwrap();
        let msg = make
            .bus()
            .unwrap()
            .timed_pop_filtered(gst::ClockTime::from_seconds(10), &[gst::MessageType::Eos, gst::MessageType::Error])
            .unwrap();
        assert!(matches!(msg.view(), gst::MessageView::Eos(..)), "{msg:?}");
        make.set_state(gst::State::Null).unwrap();
        let mpeg_body = std::fs::read(&raw_mp3).unwrap();

        let mp3_path = f.0.join("capa.mp3");
        {
            let mut apic = Vec::new();
            apic.push(0); // ISO-8859-1 encoding
            apic.extend_from_slice(b"image/png\0");
            apic.push(3); // Front cover
            apic.push(0); // Empty description
            apic.extend_from_slice(&png_bytes);
            let mut body = Vec::new();
            body.extend_from_slice(b"APIC");
            body.extend_from_slice(&(apic.len() as u32).to_be_bytes());
            body.extend_from_slice(&[0, 0]);
            body.extend_from_slice(&apic);
            let sz = body.len() as u32;
            let syncsafe = [
                ((sz >> 21) & 0x7f) as u8,
                ((sz >> 14) & 0x7f) as u8,
                ((sz >> 7) & 0x7f) as u8,
                (sz & 0x7f) as u8,
            ];
            let mut mp3 = Vec::new();
            mp3.extend_from_slice(b"ID3\x03\x00\x00");
            mp3.extend_from_slice(&syncsafe);
            mp3.extend_from_slice(&body);
            mp3.extend_from_slice(&mpeg_body);
            std::fs::write(&mp3_path, mp3).unwrap();
        }
        assert_eq!(source_for(&mp3_path), Some(ThumbSource::Audio));
        match render(&mp3_path, ThumbSource::Audio, 128) {
            Rendered::Picture { image: rgba, length_ms: None, .. } => assert_eq!((rgba.width(), rgba.height()), (4, 4)),
            _ => panic!("expected audio ID3 cover thumbnail"),
        }
    }

    #[test]
    fn prunes_expired_and_oversized_thumbnails() {
        let root = std::env::temp_dir().join(format!("quack-thumb-test-{}-prune", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let normal = root.join("normal");
        let fail = root.join("fail/quack-0.2");
        std::fs::create_dir_all(&normal).unwrap();
        std::fs::create_dir_all(&fail).unwrap();
        let now = SystemTime::now();
        let set_mtime = |p: &Path, t: SystemTime| {
            std::fs::File::options().write(true).open(p).unwrap().set_times(std::fs::FileTimes::new().set_modified(t)).unwrap();
        };
        let expired = fail.join("old.png");
        let oldest = normal.join("oldest.png");
        let newer = normal.join("newer.png");
        std::fs::write(&expired, vec![1u8; 64]).unwrap();
        std::fs::write(&oldest, vec![2u8; 100]).unwrap();
        std::fs::write(&newer, vec![3u8; 100]).unwrap();
        set_mtime(&expired, now - Duration::from_secs(40 * 24 * 3600));
        set_mtime(&oldest, now - Duration::from_secs(200));
        set_mtime(&newer, now - Duration::from_secs(10));

        let removed = prune_cache_dir(&root, 120, Duration::from_secs(30 * 24 * 3600));
        assert_eq!(removed, 2);
        assert!(!expired.exists(), "expired fail entry must be removed");
        assert!(!oldest.exists(), "oldest entry must be evicted to fit max_bytes");
        assert!(newer.exists(), "newest entry must be retained");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn write_cached_persists_original_image_dimensions() {
        let f = Fixture::new("dims");
        let out = f.0.join("thumb.png");
        let src = f.0.join("photo.png");
        let uri = file_uri(&src);
        let mtime = UNIX_EPOCH + Duration::from_secs(42);
        write_cached(&out, &uri, mtime, &image::RgbaImage::new(12, 8), None, Some([4000, 3000])).unwrap();
        let facts = crate::thumbnail_metadata::cached_facts(&out, &uri, mtime).unwrap();
        assert_eq!(facts.size, Some((4000, 3000)));
    }

    #[test]
    fn shutdown_interrupts_slow_render_promptly() {
        let f = Fixture::new("shutdown-stop");
        let req = f.file("slow.bin");
        let (entered_tx, entered_rx) = mpsc::channel();
        let render = Arc::new(move |_: &Path, _: &Job, stop: &AtomicBool| {
            let _ = entered_tx.send(());
            let start = std::time::Instant::now();
            while !stop.load(Ordering::Relaxed) && start.elapsed() < Duration::from_secs(5) {
                std::thread::sleep(Duration::from_millis(5));
            }
            ThumbEvent::Failed(ThumbFailed { path: PathBuf::new(), mtime: UNIX_EPOCH, transient: true })
        });
        BACKEND.with(|slot| *slot.borrow_mut() = Some((None, render)));
        let worker = Thumbnailer::spawn(f.0.join("cache"), || {});
        worker.want(vec![req]);
        entered_rx.recv_timeout(DEADLINE).expect("worker never entered render");
        let start = std::time::Instant::now();
        worker.shutdown();
        assert!(start.elapsed() < Duration::from_millis(500), "shutdown took {:?}", start.elapsed());
    }
}
