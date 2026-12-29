//! Decoding what the pane and Quick Look show. Runs on the preview worker only.

pub mod apart;
mod archive;
mod csv;
mod epub;
mod font;
mod markdown;
use qk_core::apps::mime;
mod office;
mod office_text;
mod sheet;
mod torrent;

use std::collections::HashMap;
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{Duration, Instant, SystemTime};

use egui::ColorImage;
use qk_core::EntryKind;
use qk_ui::{AudioFacts, FileFacts, Preview, PreviewBody};

/// Longest side of a decoded picture at 100 %: enough for a full-window
/// Quick Look. It grows with the screen's scale, up to `MAX_SIDE_SCALED`.
const MAX_SIDE: u32 = 2048;
const MAX_SIDE_SCALED: u32 = 4096;
/// Longest side of the reduced copy the pane and the gallery stage draw.
const SMALL_SIDE: u32 = 768;

/// Physical pixels per point of the window, as `f32` bits; the interface
/// stores it, the workers read it.
pub static SCREEN_PPP: AtomicU32 = AtomicU32::new(0x3f80_0000);

fn max_side() -> u32 {
    let ppp = f32::from_bits(SCREEN_PPP.load(Ordering::Relaxed));
    ((MAX_SIDE as f32 * ppp.clamp(1.0, 4.0)).round() as u32).min(MAX_SIDE_SCALED)
}
/// Bars in Quick Look's wave.
const WAVE_BARS: usize = 110;
/// A song's cover is never shown larger than this.
const COVER_SIDE: u32 = 512;
/// Text previews stop here.
const TEXT_LIMIT: usize = 512 * 1024;

/// Seconds `pdftoppm` gets for one page.
const PDF_SECS: u64 = 20;

/// Which preview worker takes a file.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Queue {
    Fast,
    /// May take long: archives (read through, or listed by another program),
    /// PDFs (two programs), office files (a big spreadsheet), pictures
    /// ImageMagick decodes (a camera raw takes seconds). A big file never
    /// holds up the previews of everything else.
    Slow,
    /// GStreamer reads the tracks of a video or a song: never behind a
    /// folder summing its videos' lengths (that one is Slow).
    Media,
}

pub fn queue(path: &Path, kind: EntryKind) -> Queue {
    let ext = extension(path);
    if qk_core::format::is_video(&ext) || qk_core::is_audio(&ext) {
        Queue::Media
    } else if kind == EntryKind::Dir
        || path.file_name().is_some_and(|name| qk_core::archive_kind(name).is_some())
        || ext == "pdf"
        || ext == "ai"
        || office::is_office(&ext)
        || qk_media::thumb::is_magick_picture(&ext)
    {
        Queue::Slow
    } else {
        Queue::Fast
    }
}

/// Runs `command` to the end, or kills it after `secs`. Its output is read
/// meanwhile, so a chatty program never blocks on a full pipe.
/// The program runs in a group of its own, and the whole group is stopped:
/// a launcher's children never outlive it.
pub fn run_with_timeout(command: Command, secs: u64) -> io::Result<Output> {
    run_with_timeout_cancel(command, secs, None)
}

/// Like [`run_with_timeout`], but stops the child process group early when
/// `cancel_flag` flips to `true`.
pub fn run_with_timeout_cancel(
    mut command: Command,
    secs: u64,
    cancel_flag: Option<&std::sync::atomic::AtomicBool>,
) -> io::Result<Output> {
    use std::os::unix::net::UnixStream;
    let (cancel, cancelled) = UnixStream::pair()?;
    let cancelled_out = cancelled.try_clone()?;
    qk_core::procutil::die_with_parent(&mut command);
    qk_core::procutil::own_group(&mut command);
    let mut child = command.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn()?;
    // Closing this socket interrupts both pipe readers without polling. Even
    // a detached descendant retaining a pipe cannot exceed our deadline.
    let out = drain_output(child.stdout.take().expect("piped stdout"), cancelled_out);
    let err = drain_output(child.stderr.take().expect("piped stderr"), cancelled);
    // On Unix Child's id came from pid_t, which is signed on Linux.
    let group = child.id() as libc::pid_t;
    let reaped = Arc::new(std::sync::Mutex::new(false));
    let waiter_reaped = reaped.clone();
    let (tx, rx) = std::sync::mpsc::channel();
    let waiter = std::thread::spawn(move || {
        // Observe exit without releasing the PID. A launcher may exit before
        // its descendants close our pipes; until timeout decides what to kill,
        // its group id must not be recycled for an unrelated process.
        let exited = loop {
            let mut info = std::mem::MaybeUninit::<libc::siginfo_t>::uninit();
            // SAFETY: the child id belongs to this waiter; waitid initializes
            // the valid output buffer. WNOWAIT leaves reaping to Child::wait.
            let result = unsafe { libc::waitid(libc::P_PID, group as libc::id_t, info.as_mut_ptr(), libc::WEXITED | libc::WNOWAIT) };
            if result == 0 { break Ok(()); }
            let error = io::Error::last_os_error();
            if error.kind() != io::ErrorKind::Interrupted { break Err(error); }
        };
        let stdout = out.join().unwrap_or_default();
        let stderr = err.join().unwrap_or_default();
        let mut identity = waiter_reaped.lock().unwrap_or_else(|e| e.into_inner());
        let status = exited.and_then(|()| child.wait());
        *identity = true;
        drop(identity);
        let _ = tx.send(status.map(|status| Output { status, stdout, stderr }));
    });
    let deadline = Instant::now() + Duration::from_secs(secs);
    loop {
        if cancel_flag.is_some_and(|flag| flag.load(std::sync::atomic::Ordering::Relaxed)) {
            let identity = reaped.lock().unwrap_or_else(|e| e.into_inner());
            if !*identity {
                // SAFETY: kill(2) on the process group created above.
                unsafe { libc::kill(-group, libc::SIGKILL) };
            }
            drop(identity);
            drop(cancel);
            return Err(io::Error::new(io::ErrorKind::Interrupted, tr!("canceled", "cancelado")));
        }
        let left = deadline.saturating_duration_since(Instant::now());
        let wait = if cancel_flag.is_some() {
            left.min(Duration::from_millis(50))
        } else {
            left
        };
        match rx.recv_timeout(wait) {
            Ok(result) => {
                let _ = waiter.join();
                return result;
            }
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
                if Instant::now() < deadline {
                    continue;
                }
                // SAFETY: kill(2) on the process group created above. Kill its
                // descendants too, even if the launcher has already exited.
                let identity = reaped.lock().unwrap_or_else(|e| e.into_inner());
                // SAFETY: `reaped` is held false, so `group` belongs to our live unreaped child.
                if !*identity { unsafe { libc::kill(-group, libc::SIGKILL) }; }
                drop(identity);
                drop(cancel);
                // The waiter reaps the process and joins the interrupted readers.
                // It is deliberately detached: no wait after the deadline.
                return Err(io::Error::new(io::ErrorKind::TimedOut, tr!("it took too long", "demorou demais")));
            }
            Err(_) => return Err(io::Error::other("process waiter disconnected")),
        }
    }
}

fn drain_output(
    mut pipe: impl Read + std::os::fd::AsRawFd + Send + 'static,
    cancel: std::os::unix::net::UnixStream,
) -> std::thread::JoinHandle<Vec<u8>> {
    use std::os::fd::AsRawFd;
    std::thread::spawn(move || {
        let mut polls = [
            libc::pollfd { fd: pipe.as_raw_fd(), events: libc::POLLIN, revents: 0 },
            libc::pollfd { fd: cancel.as_raw_fd(), events: libc::POLLIN, revents: 0 },
        ];
        let mut bytes = Vec::new();
        let mut buffer = [0; 16384];
        const MAX_OUTPUT_BYTES: usize = 16 * 1024 * 1024;
        loop {
            // SAFETY: both descriptors are owned by this thread and remain
            // valid for the blocking poll. There are no other pipe readers.
            let ready = unsafe { libc::poll(polls.as_mut_ptr(), polls.len() as libc::nfds_t, -1) };
            if ready < 0 {
                if io::Error::last_os_error().kind() == io::ErrorKind::Interrupted { continue; }
                break;
            }
            if polls[1].revents != 0 { break; }
            match pipe.read(&mut buffer) {
                Ok(0) => break,
                Ok(n) => {
                    let room = MAX_OUTPUT_BYTES.saturating_sub(bytes.len());
                    if room == 0 {
                        break;
                    }
                    bytes.extend_from_slice(&buffer[..n.min(room)]);
                    if bytes.len() >= MAX_OUTPUT_BYTES {
                        break;
                    }
                }
                Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
                Err(_) => break,
            }
        }
        bytes
    })
}

/// Per-worker memory of "which app opens this type".
#[derive(Default)]
pub struct Openers {
    mime: mime::MimeCache,
    /// Owner and group names by id, asked once each.
    names: HashMap<(&'static str, u32), String>,
    pdf: HashMap<PathBuf, PdfInfo>,
    comics: HashMap<ComicKey, Arc<Vec<String>>>,
}

type ComicKey = (PathBuf, Option<SystemTime>, u64);

fn comic_key(path: &Path) -> Option<ComicKey> {
    std::fs::metadata(path).ok().map(|md| (path.to_path_buf(), md.modified().ok(), md.len()))
}

impl Openers {
    fn remember_comic(&mut self, key: ComicKey, names: Arc<Vec<String>>) {
        if self.comics.len() >= 64 {
            if let Some(evict) = self.comics.keys().next().cloned() {
                self.comics.remove(&evict);
            }
        }
        self.comics.insert(key, names);
    }

    fn remember_pdf(&mut self, path: &Path, pages: u32, paper: Option<String>) {
        remember_pdf(&mut self.pdf, path, PdfInfo { identity: PdfIdentity::read(path), pages, paper });
    }
}

pub fn load(path: &Path, kind: EntryKind, page: u32, openers: &mut Openers) -> Preview {
    let mut facts = facts(path, openers);
    if kind == EntryKind::Dir {
        if page == 0 {
            crate::preview_details::folder(path, &mut facts);
        }
        return Preview { body: PreviewBody::Folder, facts, small: None };
    }
    facts.open_with = openers.lookup(path);
    let (body, small) = if !std::fs::metadata(path).is_ok_and(|md| md.is_file()) {
        (PreviewBody::Nothing(tr!("Special file — no preview", "Arquivo especial — sem prévia").to_string()), None)
    } else if qk_media::sandbox::available() {
        apart::decode(path, page, &mut facts, openers)
    } else {
        decode(path, page, &mut facts, openers)
    };
    Preview { body, facts, small }
}

/// All that comes from inside a file: its body, what `facts` says of it and
/// the reduced picture. Behind [`apart`] wherever a process can be confined.
fn decode(path: &Path, page: u32, facts: &mut FileFacts, openers: &mut Openers) -> (PreviewBody, Option<Arc<ColorImage>>) {
    let body = body(path, page, facts, openers);
    // The pane's sections, once per file (later pages are Quick Look's).
    if page == 0 {
        details(path, &body, facts);
    }
    let small = match &body {
        PreviewBody::Image { image: Some(image), .. } | PreviewBody::Pdf { image: Some(image), .. } => reduced(image, SMALL_SIDE),
        PreviewBody::Animated { frames: Some(frames), .. } => frames.first().and_then(|(image, _)| reduced(image, SMALL_SIDE)),
        // The pane shows a frame; Quick Look plays the video itself.
        PreviewBody::Video if page == 0 => qk_media::thumb::video_frame(path).map(|frame| Arc::new(fit(frame, SMALL_SIDE))),
        _ => None,
    };
    (body, small)
}

fn details(path: &Path, body: &PreviewBody, facts: &mut FileFacts) {
    use crate::preview_details as d;
    let ext = extension(path);
    match body {
        // A book's cover or a font's sample is no photo.
        PreviewBody::Image { image: Some(image), source } if facts.about.is_none() => {
            facts.histogram = Some(Arc::new(d::histogram(image)));
            d::picture(path, *source, facts);
        }
        PreviewBody::Animated { frames, source, .. } => {
            if let Some((first, _)) = frames.as_ref().and_then(|f| f.first()) {
                facts.histogram = Some(Arc::new(d::histogram(first)));
            }
            d::picture(path, *source, facts);
        }
        PreviewBody::Video | PreviewBody::Audio(_) => d::media(path, &ext, facts),
        PreviewBody::Text { .. } => d::text(path, facts),
        PreviewBody::Markdown(_) if !office::is_office(&ext) => d::text(path, facts),
        _ => {}
    }
}

fn facts(path: &Path, openers: &mut Openers) -> FileFacts {
    use std::os::unix::fs::MetadataExt;
    let Ok(md) = std::fs::metadata(path) else { return FileFacts::default() };
    FileFacts {
        bytes: md.is_file().then_some(md.len()),
        created: md.created().ok(),
        modified: md.modified().ok(),
        accessed: md.accessed().ok(),
        open_with: None,
        mode: Some(md.mode() & 0o7777),
        owner: Some(openers.name("passwd", md.uid())),
        group: Some(openers.name("group", md.gid())),
        color: None,
        about: None,
        ..FileFacts::default()
    }
}

/// "RGBA · 8 bits", "Grayscale · 16 bits".
fn color_line(color: image::ColorType) -> String {
    let model = match color.channel_count() {
        1 => tr!("Grayscale", "Tons de cinza"),
        2 => tr!("Grayscale with alpha", "Tons de cinza com alfa"),
        3 => "RGB",
        _ => "RGBA",
    };
    let depth = color.bits_per_pixel() / u16::from(color.channel_count());
    format!("{model} · {depth} bits")
}

fn extension(path: &Path) -> String {
    path.extension().map(|ext| ext.to_string_lossy().to_ascii_lowercase()).unwrap_or_default()
}

fn body(path: &Path, page: u32, facts: &mut FileFacts, openers: &mut Openers) -> PreviewBody {
    // A comic with no picture to show is listed like any archive.
    if let Some(body) = qk_media::comic::is_comic(path).then(|| comic(path, page, openers)).flatten() {
        return body;
    }
    if path.file_name().and_then(qk_core::archive_kind).is_some() {
        return archive::load(path);
    }
    match extension(path).as_str() {
        "torrent" => torrent::load(path),
        "gif" => animated_gif(path, facts).unwrap_or_else(|| native_picture(path, facts)),
        "png" => animated_apng(path, facts).unwrap_or_else(|| native_picture(path, facts)),
        "webp" => animated_webp(path, facts).unwrap_or_else(|| native_picture(path, facts)),
        ext if qk_media::thumb::is_native_picture(ext) => native_picture(path, facts),
        ext if qk_media::thumb::is_magick_picture(ext) => {
            magick_picture(path).unwrap_or_else(|| PreviewBody::Nothing(tr!("Could not open the image", "Não foi possível abrir a imagem").to_string()))
        }
        "pdf" => pdf(path, page, &mut openers.pdf),
        // Illustrator saves a PDF inside; anything else named .ai falls through.
        "ai" if starts_with(path, b"%PDF") => pdf(path, page, &mut openers.pdf),
        ext if office::is_office(ext) => match office::read(path) {
            Ok(doc) => PreviewBody::Markdown(Arc::new(doc)),
            Err(message) => PreviewBody::Nothing(message),
        },
        "svg" => match qk_media::thumb::svg_file(path, max_side()) {
            // The size the drawing declares, not the one it was drawn at.
            Some((image, [w, h])) => {
                let source = [w.round() as usize, h.round() as usize];
                PreviewBody::Image { image: Some(Arc::new(to_color_image(image))), source }
            }
            None => PreviewBody::Nothing(tr!("Could not draw the SVG", "Não foi possível desenhar o SVG").to_string()),
        },
        "epub" => book(path, facts),
        "ttf" | "otf" | "ttc" => font_sample(path, facts),
        "md" | "markdown" => match read_text(path) {
            Ok((source, _)) => PreviewBody::Markdown(Arc::new(markdown::parse(source))),
            Err(err) => PreviewBody::Nothing(trf!("Could not read the file: {err}", "Não foi possível ler o arquivo: {err}")),
        },
        "csv" | "tsv" => csv::load(path),
        "txt" | "toml" | "json" | "yaml" | "yml" | "rs" | "sh" | "py" | "js" | "ts"
        | "css" | "html" | "c" | "h" | "cpp" | "go" | "lua" | "conf" | "ini" | "log"
        | "xml" | "dart" => text(path),
        ext if qk_core::format::is_video(ext) => PreviewBody::Video,
        ext if qk_core::is_audio(ext) => audio(path, page > 0),
        // Any other name: shown as text when its start reads as text.
        _ if looks_like_text(path) => text(path),
        _ => PreviewBody::Nothing(String::new()),
    }
}

fn native_picture(path: &Path, facts: &mut FileFacts) -> PreviewBody {
    if let Some(image) = qk_media::thumb::decode_image_path(path) {
        facts.color = Some(color_line(image.color()));
        let source = [image.width() as usize, image.height() as usize];
        return PreviewBody::Image { image: Some(Arc::new(to_color_image(image))), source };
    }
    // A file named for one format may hold another: sniff magic bytes first.
    if qk_media::thumb::looks_like_image_header(path) {
        if let Some(body) = magick_picture(path) {
            return body;
        }
    }
    PreviewBody::Nothing(tr!("Could not open the image", "Não foi possível abrir a imagem").to_string())
}

const MAX_GIF_FRAMES: usize = 120;
const MAX_GIF_BYTES: usize = 32 * 1024 * 1024;
const GIF_SIDE: u32 = SMALL_SIDE;

fn collect_frames<'a>(
    frames: image::Frames<'a>,
    facts: &mut FileFacts,
) -> Option<PreviewBody> {
    let mut frames_out: Vec<(Arc<ColorImage>, Duration)> = Vec::new();
    let mut source = None;
    let mut total_bytes = 0usize;
    for frame in frames.take(MAX_GIF_FRAMES) {
        let Ok(frame) = frame else { break };
        let (numer, denom) = frame.delay().numer_denom_ms();
        let ms = (f64::from(numer) / f64::from(denom.max(1))).round() as u64;
        let delay = Duration::from_millis(if ms == 0 { 100 } else { ms.max(20) });
        let buf = frame.into_buffer();
        source.get_or_insert([buf.width() as usize, buf.height() as usize]);
        let img = fit(image::DynamicImage::ImageRgba8(buf), GIF_SIDE);
        let frame_bytes = img.pixels.len() * std::mem::size_of::<egui::Color32>();
        if !frames_out.is_empty() && total_bytes + frame_bytes > MAX_GIF_BYTES {
            break;
        }
        total_bytes += frame_bytes;
        frames_out.push((Arc::new(img), delay));
    }
    if frames_out.len() <= 1 {
        return None;
    }
    facts.color = Some("RGBA · 8 bits".into());
    let delays = frames_out.iter().map(|(_, d)| *d).collect();
    Some(PreviewBody::Animated {
        frames: Some(Arc::new(frames_out)),
        delays,
        source: source.unwrap_or([0, 0]),
    })
}

fn animated_gif(path: &Path, facts: &mut FileFacts) -> Option<PreviewBody> {
    use image::AnimationDecoder;
    let file = std::fs::File::open(path).ok()?;
    let decoder = image::codecs::gif::GifDecoder::new(std::io::BufReader::new(file)).ok()?;
    collect_frames(decoder.into_frames(), facts)
}

fn animated_apng(path: &Path, facts: &mut FileFacts) -> Option<PreviewBody> {
    use image::AnimationDecoder;
    let file = std::fs::File::open(path).ok()?;
    let decoder = image::codecs::png::PngDecoder::new(std::io::BufReader::new(file)).ok()?;
    if !decoder.is_apng().unwrap_or(false) {
        return None;
    }
    collect_frames(decoder.apng().ok()?.into_frames(), facts)
}

fn animated_webp(path: &Path, facts: &mut FileFacts) -> Option<PreviewBody> {
    use image::AnimationDecoder;
    let file = std::fs::File::open(path).ok()?;
    let decoder = image::codecs::webp::WebPDecoder::new(std::io::BufReader::new(file)).ok()?;
    if !decoder.has_animation() {
        return None;
    }
    collect_frames(decoder.into_frames(), facts)
}

/// A comic book page by page, the way a PDF is shown.
fn comic(path: &Path, page: u32, openers: &mut Openers) -> Option<PreviewBody> {
    let key = comic_key(path);
    let pages = match key.as_ref().and_then(|key| openers.comics.get(key)) {
        Some(cached) => Arc::clone(cached),
        None => {
            let list = Arc::new(qk_media::comic::pages(path)?);
            if let Some(key) = key {
                openers.remember_comic(key, Arc::clone(&list));
            }
            list
        }
    };
    let count = u32::try_from(pages.len()).ok().filter(|n| *n > 0)?;
    let page = page.min(count - 1);
    let image = qk_media::comic::page(path, &pages[page as usize])?;
    Some(PreviewBody::Pdf { image: Some(Arc::new(to_color_image(image))), page, pages: count, paper: None })
}

fn starts_with(path: &Path, magic: &[u8]) -> bool {
    let mut head = vec![0; magic.len()];
    std::fs::File::open(path).and_then(|mut file| file.read_exact(&mut head)).is_ok() && head == magic
}

/// A picture only ImageMagick reads, at Quick Look's size.
fn magick_picture(path: &Path) -> Option<PreviewBody> {
    let (image, [w, h]) = qk_media::thumb::magick(path, max_side())?;
    let source = [w as usize, h as usize];
    Some(PreviewBody::Image { image: Some(Arc::new(to_color_image(image))), source })
}

/// A song's tags, cover and format; its wave too when `wave` (Quick Look
/// asks for it as page 1, since reading it decodes the whole file).
fn audio(path: &Path, wave: bool) -> PreviewBody {
    let name = || path.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
    let Some(overview) = qk_media::audio_overview(path, if wave { WAVE_BARS } else { 0 }) else {
        return PreviewBody::Audio(Box::new(AudioFacts { title: name(), ..AudioFacts::default() }));
    };
    let by = [overview.artist, overview.album].into_iter().flatten().collect::<Vec<_>>().join(" · ");
    let cover = overview
        .cover
        .and_then(|bytes| image::load_from_memory(&bytes).ok())
        .map(|image| Arc::new(fit(image, COVER_SIDE)));
    PreviewBody::Audio(Box::new(AudioFacts {
        peaks: overview.peaks,
        duration_ms: overview.duration_ms,
        title: overview.title.unwrap_or_else(name),
        by: (!by.is_empty()).then_some(by),
        rate: overview.rate,
        // Lossy files have no depth of their own, only the decoder's.
        bits: overview.bits.filter(|_| qk_core::is_lossless_audio(&extension(path))),
        cover,
    }))
}

fn to_color_image(image: image::DynamicImage) -> ColorImage {
    fit(image, max_side())
}

/// `image` with its longest side `side`, filtered properly; `None` when it
/// is that small already.
fn reduced(image: &ColorImage, side: u32) -> Option<Arc<ColorImage>> {
    let [w, h] = image.size;
    if w.max(h) as u32 <= side {
        return None;
    }
    // Premultiplied, as egui keeps it: filtering it this way is correct.
    let rgba = image::RgbaImage::from_raw(w as u32, h as u32, image.as_raw().to_vec())?;
    let small = image::DynamicImage::ImageRgba8(rgba).resize(side, side, image::imageops::FilterType::CatmullRom);
    let size = [small.width() as usize, small.height() as usize];
    Some(Arc::new(ColorImage::from_rgba_premultiplied(size, small.to_rgba8().as_raw())))
}

fn fit(image: image::DynamicImage, side: u32) -> ColorImage {
    let image = if image.width().max(image.height()) > side {
        image.resize(side, side, image::imageops::FilterType::Triangle)
    } else {
        image
    };
    let rgba = image.to_rgba8();
    let size = [rgba.width() as usize, rgba.height() as usize];
    ColorImage::from_rgba_unmultiplied(size, rgba.as_raw())
}

/// The first `TEXT_LIMIT` bytes as text, and whether there was more.
fn read_text(path: &Path) -> io::Result<(String, bool)> {
    let mut bytes = Vec::new();
    std::fs::File::open(path)?.take(TEXT_LIMIT as u64 + 1).read_to_end(&mut bytes)?;
    let truncated = bytes.len() > TEXT_LIMIT;
    bytes.truncate(TEXT_LIMIT);
    Ok((String::from_utf8_lossy(&bytes).into_owned(), truncated))
}

/// Whether a regular file starts with UTF-8 text and no NUL byte: a
/// config with no extension, a `.srt`, a `.patch`. Never opens a FIFO or a
/// device, which would block the worker.
fn looks_like_text(path: &Path) -> bool {
    if !std::fs::metadata(path).is_ok_and(|m| m.is_file() && m.len() > 0) {
        return false;
    }
    let mut head = Vec::new();
    let Ok(file) = std::fs::File::open(path) else { return false };
    if file.take(8192).read_to_end(&mut head).is_err() || head.contains(&0) {
        return false;
    }
    // A character cut at the end of the sample is still text.
    match std::str::from_utf8(&head) {
        Ok(_) => true,
        Err(err) => err.error_len().is_none(),
    }
}

fn text(path: &Path) -> PreviewBody {
    match read_text(path) {
        Ok((body, truncated)) => {
            let lines = body.lines().count();
            PreviewBody::Text { body: body.into(), lines, truncated }
        }
        Err(err) => PreviewBody::Nothing(trf!("Could not read the file: {err}", "Não foi possível ler o arquivo: {err}")),
    }
}

/// An epub's cover as the picture, its title and author as facts.
fn book(path: &Path, facts: &mut FileFacts) -> PreviewBody {
    match epub::read(path) {
        Ok(book) => {
            let rows: Vec<(String, String)> = [(tr!("Title", "Título"), book.title), (tr!("Author", "Autor"), book.author)]
                .into_iter()
                .filter_map(|(label, value)| value.map(|v| (label.to_string(), v)))
                .collect();
            if !rows.is_empty() {
                facts.about = Some((tr!("Book", "Livro").to_string(), rows));
            }
            match book.cover.and_then(|bytes| image::load_from_memory(&bytes).ok()) {
                Some(cover) => {
                    let source = [cover.width() as usize, cover.height() as usize];
                    PreviewBody::Image { image: Some(Arc::new(to_color_image(cover))), source }
                }
                None => PreviewBody::Nothing(String::new()),
            }
        }
        Err(_) => PreviewBody::Nothing(tr!("This book is corrupted", "Este livro está corrompido").to_string()),
    }
}

/// A font's sample drawn as a picture, its family and style as facts.
fn font_sample(path: &Path, facts: &mut FileFacts) -> PreviewBody {
    let bytes = std::fs::File::open(path).and_then(|file| {
        let mut buf = Vec::new();
        file.take(font::MAX_BYTES + 1).read_to_end(&mut buf)?;
        Ok(buf)
    });
    let bytes = match bytes {
        Ok(bytes) if bytes.len() as u64 > font::MAX_BYTES => return PreviewBody::Nothing(tr!("The font is too large", "Fonte grande demais").to_string()),
        Ok(bytes) => bytes,
        Err(err) => return PreviewBody::Nothing(trf!("Could not read the font: {err}", "Não foi possível ler a fonte: {err}")),
    };
    match font::sample(&bytes) {
        Ok(sample) => {
            let rows: Vec<(String, String)> = [(tr!("Family", "Família"), sample.family), (tr!("Style", "Estilo"), sample.style)]
                .into_iter()
                .filter_map(|(label, value)| value.map(|v| (label.to_string(), v)))
                .collect();
            if !rows.is_empty() {
                facts.about = Some((tr!("Font", "Fonte").to_string(), rows));
            }
            let source = sample.image.size;
            PreviewBody::Image { image: Some(Arc::new(sample.image)), source }
        }
        Err(message) => PreviewBody::Nothing(message),
    }
}

#[derive(PartialEq, Eq)]
struct PdfIdentity {
    modified: SystemTime,
    size: u64,
    inode: u64,
}

impl PdfIdentity {
    fn read(path: &Path) -> Option<Self> {
        use std::os::unix::fs::MetadataExt;
        let metadata = std::fs::metadata(path).ok()?;
        Some(Self { modified: metadata.modified().ok()?, size: metadata.len(), inode: metadata.ino() })
    }
}

struct PdfInfo {
    identity: Option<PdfIdentity>,
    pages: u32,
    paper: Option<String>,
}

/// Page count and paper name, retained per worker until the file changes.
fn pdf_info(path: &Path, cache: &mut HashMap<PathBuf, PdfInfo>) -> (u32, Option<String>) {
    let identity = PdfIdentity::read(path);
    if let Some(info) = cache.get(path).filter(|info| identity.is_some() && info.identity == identity) {
        return (info.pages, info.paper.clone());
    }
    let mut command = Command::new("pdfinfo");
    command.arg("--").arg(path);
    let Ok(out) = run_with_timeout(command, PDF_SECS) else { return (1, None) };
    if !out.status.success() { return (1, None); }
    let text = String::from_utf8_lossy(&out.stdout);
    let mut pages = 1;
    let mut paper = None;
    for line in text.lines() {
        if let Some(value) = line.strip_prefix("Pages:") {
            pages = value.trim().parse().unwrap_or(1);
        } else if let Some(value) = line.strip_prefix("Page size:") {
            // "595.276 x 841.89 pts (A4)"
            paper = value.split('(').nth(1).map(|rest| rest.trim_end_matches(')').trim().to_string());
        }
    }
    let pages = pages.max(1);
    remember_pdf(cache, path, PdfInfo { identity, pages, paper: paper.clone() });
    (pages, paper)
}

fn remember_pdf(cache: &mut HashMap<PathBuf, PdfInfo>, path: &Path, info: PdfInfo) {
    if cache.len() >= 24 { cache.clear(); }
    cache.insert(path.to_path_buf(), info);
}

fn pdf(path: &Path, page: u32, cache: &mut HashMap<PathBuf, PdfInfo>) -> PreviewBody {
    let (pages, paper) = pdf_info(path, cache);
    let page = page.min(pages - 1);
    let number = (page + 1).to_string();
    let mut command = Command::new("pdftoppm");
    command
        .args(["-png", "-singlefile", "-scale-to", &max_side().to_string(), "-f", &number, "-l", &number, "--"])
        .arg(path);
    match run_with_timeout(command, PDF_SECS) {
        Ok(out) if out.status.success() => match qk_media::thumb::decode_image_bytes(&out.stdout) {
            Some(image) => PreviewBody::Pdf { image: Some(Arc::new(to_color_image(image))), page, pages, paper },
            None => PreviewBody::Nothing(tr!("The PDF was drawn, but can't be read", "PDF renderizado, mas ilegível").to_string()),
        },
        Ok(_) => PreviewBody::Nothing(tr!("Could not draw the PDF", "Não foi possível renderizar o PDF").to_string()),
        Err(err) if err.kind() == io::ErrorKind::TimedOut => {
            PreviewBody::Nothing(tr!("The PDF took too long to open", "O PDF demorou demais para abrir").to_string())
        }
        Err(_) => PreviewBody::Nothing(tr!("Install poppler-utils to see PDFs", "Instale o poppler-utils para ver PDFs").to_string()),
    }
}

/// Limit for extracted PDF text used by Quick Look search and copy (2 MiB).
const PDF_TEXT_LIMIT: usize = 2 * 1024 * 1024;

/// Extracts text from a PDF preserving form-feed (`\x0c`) page separators,
/// aborting `pdftotext` early when `cancel` becomes `true`.
pub fn extract_pdf_text_cancelable(
    path: &Path,
    cancel: &std::sync::atomic::AtomicBool,
) -> Result<Arc<str>, String> {
    if qk_media::sandbox::available() {
        apart::pdf_text(path, cancel)
    } else {
        extract_pdf_text_inner(path, Some(cancel))
    }
}

fn extract_pdf_text_inner(
    path: &Path,
    cancel: Option<&std::sync::atomic::AtomicBool>,
) -> Result<Arc<str>, String> {
    let mut command = Command::new("pdftotext");
    command.args(["-q", "-enc", "UTF-8", "--"]).arg(path).arg("-");
    let out = run_with_timeout_cancel(command, PDF_SECS, cancel).map_err(|err| {
        if err.kind() == io::ErrorKind::TimedOut {
            tr!("Reading the PDF's text took too long", "A leitura do texto do PDF demorou demais").to_string()
        } else if err.kind() == io::ErrorKind::Interrupted {
            tr!("Text reading canceled", "Leitura de texto cancelada").to_string()
        } else {
            trf!("Could not read the PDF's text: {err}", "Não foi possível ler o texto do PDF: {err}")
        }
    })?;
    if !out.status.success() {
        return Err(tr!("Could not extract text from this PDF", "Não foi possível extrair texto deste PDF").to_string());
    }
    let slice = if out.stdout.len() > PDF_TEXT_LIMIT {
        &out.stdout[..PDF_TEXT_LIMIT]
    } else {
        &out.stdout
    };
    Ok(Arc::from(String::from_utf8_lossy(slice).into_owned()))
}

impl Openers {
    /// The name behind a user (`passwd`) or group id, through the system's
    /// own lookup (`getent`, which also knows homed and LDAP users), then the
    /// plain files; the number itself when nobody has a name for it.
    fn name(&mut self, table: &'static str, id: u32) -> String {
        self.names
            .entry((table, id))
            .or_insert_with(|| {
                let looked_up = Command::new("getent")
                    .args([table, &id.to_string()])
                    .output()
                    .ok()
                    .filter(|out| out.status.success())
                    .and_then(|out| qk_core::perms::name_for_id(&String::from_utf8_lossy(&out.stdout), id));
                looked_up
                    .or_else(|| match table {
                        "passwd" => qk_core::perms::user_name(id),
                        _ => qk_core::perms::group_name(id),
                    })
                    .unwrap_or_else(|| id.to_string())
            })
            .clone()
    }

    /// "Krita" for a PNG, when the desktop says so.
    fn lookup(&mut self, path: &Path) -> Option<String> {
        let mime = self.mime.type_of(path)?;
        qk_core::apps::apps_for(&mime).first().map(|app| app.name.clone())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Instant;

    #[test]
    fn unknown_names_are_text_only_when_they_read_as_text() {
        let dir = std::env::temp_dir().join(format!("quack-sniff-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let config = dir.join("Procfile");
        std::fs::write(&config, "web: quack --porta 80\nação: sim\n").unwrap();
        let binary = dir.join("dados.bin");
        std::fs::write(&binary, [0x7f, b'E', b'L', b'F', 0, 1, 2]).unwrap();
        let cut = dir.join("cortado.srt");
        let mut bytes = vec![b'a'; 8191];
        bytes.extend("ção".as_bytes());
        std::fs::write(&cut, bytes).unwrap();
        assert!(looks_like_text(&config));
        assert!(!looks_like_text(&binary));
        assert!(looks_like_text(&cut));
        assert!(!looks_like_text(&dir));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_program_past_its_time_is_stopped() {
        let mut slow = Command::new("sleep");
        slow.arg("5");
        let started = Instant::now();
        let err = run_with_timeout(slow, 1).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::TimedOut);
        assert!(started.elapsed() < Duration::from_secs(3));
        let mut quick = Command::new("printf");
        quick.arg("oi");
        assert_eq!(run_with_timeout(quick, 5).unwrap().stdout, b"oi");
    }

    #[test]
    fn the_deadline_includes_descendants_holding_output_pipes() {
        let mut command = Command::new("sh");
        command.args(["-c", "sleep 5 & printf ready; exit 0"]);
        let start = Instant::now();
        let err = run_with_timeout(command, 1).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::TimedOut);
        assert!(start.elapsed() < Duration::from_secs(3));
    }

    #[test]
    fn an_escaped_descendants_pipe_cannot_hold_the_preview_worker() {
        let pid_file = std::env::temp_dir().join(format!("quack-timeout-escaped-{}", std::process::id()));
        let mut command = Command::new("sh");
        command.args(["-c", "setsid sh -c 'echo $$ > \"$1\"; exec sleep 8' sh \"$1\" & exit 0", "sh"]).arg(&pid_file);
        let start = Instant::now();
        let result = run_with_timeout(command, 1);
        if let Ok(pid) = std::fs::read_to_string(&pid_file) {
            let pid: i32 = pid.trim().parse().unwrap();
            // SAFETY: this is the escaped test process named in our pid file.
            unsafe { libc::kill(pid, libc::SIGKILL) };
        }
        let _ = std::fs::remove_file(pid_file);
        assert_eq!(result.unwrap_err().kind(), io::ErrorKind::TimedOut);
        assert!(start.elapsed() < Duration::from_secs(3));
    }

    #[test]
    fn stdout_and_stderr_are_drained_while_waiting() {
        let mut command = Command::new("sh");
        command.args(["-c", "head -c 262144 /dev/zero; head -c 262144 /dev/zero >&2"]);
        let output = run_with_timeout(command, 5).unwrap();
        assert!(output.status.success());
        assert_eq!(output.stdout.len(), 262144);
        assert_eq!(output.stderr.len(), 262144);
    }

    #[test]
    fn cancellation_releases_both_readers_with_open_producers() {
        use std::os::unix::net::UnixStream;
        let (cancel, signal) = UnixStream::pair().unwrap();
        let (producer_a, input_a) = UnixStream::pair().unwrap();
        let (producer_b, input_b) = UnixStream::pair().unwrap();
        let a = drain_output(input_a, signal.try_clone().unwrap());
        let b = drain_output(input_b, signal);
        let (done, rx) = std::sync::mpsc::channel();
        let joiner = std::thread::spawn(move || { done.send((a.join().unwrap(), b.join().unwrap())).unwrap(); });
        drop(cancel);
        let result = rx.recv_timeout(Duration::from_secs(2));
        // Release the inputs even on failure, so a broken cancel does not hang
        // the test runner or leave reader threads behind.
        drop((producer_a, producer_b));
        joiner.join().unwrap();
        assert_eq!(result.unwrap(), (Vec::new(), Vec::new()));
    }

    fn write_pdf(path: &Path, count: u32) {
        let page_ids: Vec<_> = (0..count).map(|i| format!("{} 0 R", i + 3)).collect();
        let mut objects = vec!["<< /Type /Catalog /Pages 2 0 R >>".to_string(),
            format!("<< /Type /Pages /Kids [{}] /Count {count} >>", page_ids.join(" "))];
        let stream = "0.2 0.4 0.6 rg 20 20 180 140 re f\n";
        for _ in 0..count {
            objects.push(format!("<< /Type /Page /Parent 2 0 R /MediaBox [0 0 595 842] /Resources << >> /Contents {} 0 R >>", count + 3));
        }
        objects.push(format!("<< /Length {} >>\nstream\n{stream}endstream", stream.len()));
        let mut pdf = "%PDF-1.4\n".to_string();
        let mut offsets = vec![0];
        for (i, object) in objects.iter().enumerate() {
            offsets.push(pdf.len());
            pdf.push_str(&format!("{} 0 obj\n{object}\nendobj\n", i + 1));
        }
        let xref = pdf.len();
        pdf.push_str(&format!("xref\n0 {}\n0000000000 65535 f \n", offsets.len()));
        for offset in offsets.iter().skip(1) { pdf.push_str(&format!("{offset:010} 00000 n \n")); }
        pdf.push_str(&format!("trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n", offsets.len()));
        std::fs::write(path, pdf).unwrap();
    }

    static SCREEN_PPP_TEST_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

    #[test]
    fn pdf_stdout_matches_png_and_info_is_invalidated_by_mtime() {
        let _guard = SCREEN_PPP_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        use std::os::unix::ffi::OsStringExt;
        let dir = std::env::temp_dir().join(format!("quack-pdf-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join(std::ffi::OsString::from_vec(b"document-\xff.pdf".to_vec()));
        write_pdf(&path, 1);
        let mut cache = HashMap::new();
        assert_eq!(pdf_info(&path, &mut cache).0, 1);
        cache.get_mut(&path).unwrap().pages = 7;
        assert_eq!(pdf_info(&path, &mut cache).0, 7, "unchanged metadata must reuse the result");
        write_pdf(&path, 2);
        std::fs::File::options().write(true).open(&path).unwrap().set_times(std::fs::FileTimes::new()
            .set_modified(SystemTime::UNIX_EPOCH + Duration::from_secs(1234567))).unwrap();
        assert_eq!(pdf_info(&path, &mut cache).0, 2);
        let PreviewBody::Pdf { image: Some(image), page, pages, .. } = pdf(&path, 99, &mut cache) else { panic!("PDF failed to render") };
        assert_eq!((page, pages), (1, 2));
        let prefix = dir.join("reference");
        let mut command = Command::new("pdftoppm");
        command.args(["-png", "-singlefile", "-scale-to", &max_side().to_string(), "-f", "2", "-l", "2"])
            .arg(&path).arg(&prefix);
        assert!(run_with_timeout(command, PDF_SECS).unwrap().status.success());
        let reference = to_color_image(image::open(prefix.with_extension("png")).unwrap());
        assert_eq!(*image, reference, "PDF render must preserve every pixel of the reference PNG");
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn static_png_and_webp_do_not_decode_as_animated() {
        let dir = std::env::temp_dir().join(format!("quack-anim-test-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let img = image::DynamicImage::ImageRgba8(image::RgbaImage::new(2, 2));
        let png = dir.join("static.png");
        let webp = dir.join("static.webp");
        img.save(&png).unwrap();
        img.save(&webp).unwrap();
        let mut facts = FileFacts::default();
        assert!(animated_apng(&png, &mut facts).is_none());
        assert!(animated_webp(&webp, &mut facts).is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn pdf_info_invalidates_size_and_inode_with_the_same_mtime() {
        let dir = std::env::temp_dir().join(format!("quack-pdf-identity-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("document.pdf");
        write_pdf(&path, 1);
        let modified = std::fs::metadata(&path).unwrap().modified().unwrap();
        let mut cache = HashMap::new();
        assert_eq!(pdf_info(&path, &mut cache).0, 1);
        write_pdf(&path, 2);
        let restore_time = |p: &Path| std::fs::File::options().write(true).open(p).unwrap()
            .set_times(std::fs::FileTimes::new().set_modified(modified)).unwrap();
        restore_time(&path);
        assert_eq!(pdf_info(&path, &mut cache).0, 2, "size change with preserved mtime");
        cache.get_mut(&path).unwrap().pages = 7;
        let replacement = dir.join("replacement.pdf");
        std::fs::copy(&path, &replacement).unwrap();
        restore_time(&replacement);
        std::fs::rename(replacement, &path).unwrap();
        assert_eq!(pdf_info(&path, &mut cache).0, 2, "replacement inode with equal size/mtime");
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn text_preview_counts_lines() {
        let dir = std::env::temp_dir().join(format!("quack-preview-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("a.txt");
        std::fs::write(&file, "# Título\n\nlinha\n").unwrap();
        match body(&file, 0, &mut FileFacts::default(), &mut Openers::default()) {
            PreviewBody::Text { lines, truncated, .. } => {
                assert_eq!(lines, 3);
                assert!(!truncated);
            }
            other => panic!("expected text, got {other:?}"),
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn animated_gif_decodes_multiple_frames_with_delays() {
        use image::{Delay, Frame, Rgba, RgbaImage, codecs::gif::GifEncoder};
        let dir = std::env::temp_dir().join(format!("quack-gif-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("anim.gif");
        let file = std::fs::File::create(&path).unwrap();
        let mut encoder = GifEncoder::new(file);
        for val in [20u8, 120u8, 220u8] {
            let img = RgbaImage::from_pixel(4, 4, Rgba([val, val, val, 255]));
            encoder
                .encode_frame(Frame::from_parts(img, 0, 0, Delay::from_numer_denom_ms(80, 1)))
                .unwrap();
        }
        drop(encoder);
        let mut facts = FileFacts::default();
        match body(&path, 0, &mut facts, &mut Openers::default()) {
            PreviewBody::Animated { frames, delays, source } => {
                assert_eq!(source, [4, 4]);
                assert_eq!(delays.len(), 3);
                assert_eq!(frames.as_ref().unwrap().len(), 3);
                assert_eq!(delays[0], Duration::from_millis(80));
            }
            other => panic!("expected Animated, got {other:?}"),
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn load_rejects_fifo_without_blocking() {
        let dir = std::env::temp_dir().join(format!("quack-fifo-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let fifo = dir.join("pipe.txt");
        let c = std::ffi::CString::new(fifo.to_str().unwrap()).unwrap();
        // SAFETY: `c` is a valid NUL-terminated path created in this test.
        assert_eq!(unsafe { libc::mkfifo(c.as_ptr(), 0o600) }, 0);
        let started = std::time::Instant::now();
        let preview = load(&fifo, EntryKind::Other, 0, &mut Openers::default());
        assert!(started.elapsed() < Duration::from_secs(1));
        assert!(matches!(preview.body, PreviewBody::Nothing(_)));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn docm_dispatches_to_office_text() {
        let dir = std::env::temp_dir().join(format!("quack-docm-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("nota.docm");
        let file = std::fs::File::create(&path).unwrap();
        let mut zip = ::zip::ZipWriter::new(file);
        let opts = ::zip::write::SimpleFileOptions::default();
        zip.start_file("word/document.xml", opts).unwrap();
        std::io::Write::write_all(
            &mut zip,
            br#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body><w:p><w:r><w:t>Ola docm</w:t></w:r></w:p></w:body></w:document>"#,
        )
        .unwrap();
        zip.finish().unwrap();
        let doc = office_text::read(&path).unwrap();
        assert!(!doc.blocks.is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn pdf_renders_cleanly_at_hidpi_scales() {
        let _guard = SCREEN_PPP_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let dir = std::env::temp_dir().join(format!("quack-pdf-hidpi-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("hidpi.pdf");
        write_pdf(&path, 1);
        let prev = SCREEN_PPP.load(Ordering::Relaxed);
        for ppp in [1.5f32, 2.0f32] {
            SCREEN_PPP.store(ppp.to_bits(), Ordering::Relaxed);
            let mut cache = HashMap::new();
            match pdf(&path, 0, &mut cache) {
                PreviewBody::Pdf { image: Some(img), .. } => assert!(img.size[0] > 0 && img.size[1] > 0),
                other => panic!("expected HiDPI PDF at {ppp}x, got {other:?}"),
            }
        }
        SCREEN_PPP.store(prev, Ordering::Relaxed);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
