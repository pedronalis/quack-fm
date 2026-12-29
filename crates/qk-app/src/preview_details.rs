//! The pane's sections by kind: a video's tracks and chapters, a song's
//! format, a photo's camera and histogram, a text's counts, a folder's
//! make-up. Worded here, read in the preview workers.

use std::io::Read;
use std::path::Path;
use std::time::{Duration, Instant};

use qk_media::details::{self, Discovered, Photo};
use qk_ui::FileFacts;

type Section = (String, Vec<(String, String)>);

/// How long one file may take to tell its tracks.
const DISCOVER: Duration = Duration::from_secs(5);
/// A folder's running time: at most this many files, in this long.
const FOLDER_MEDIA_MAX: usize = 200;
const FOLDER_MEDIA_TIME: Duration = Duration::from_secs(4);
const FOLDER_PER_FILE: Duration = Duration::from_secs(2);
/// A folder's make-up stops counting here.
const FOLDER_ENTRIES_MAX: usize = 20_000;
/// Text counts read this much.
const TEXT_COUNT_LIMIT: u64 = 4 * 1024 * 1024;

fn is_picture(ext: &str) -> bool {
    qk_media::thumb::is_native_picture(ext) || qk_media::thumb::is_magick_picture(ext) || ext == "svg"
}

fn is_text(ext: &str) -> bool {
    matches!(
        ext,
        "txt" | "md" | "markdown" | "toml" | "json" | "yaml" | "yml" | "rs" | "sh" | "py" | "js" | "ts" | "tsx" | "jsx"
            | "css" | "html" | "c" | "h" | "cpp" | "go" | "lua" | "conf" | "ini" | "log" | "csv" | "tsv" | "xml"
            | "dart" | "srt" | "ass" | "vtt"
    )
}

/// Sections for a video or a song.
pub fn media(path: &Path, ext: &str, facts: &mut FileFacts) {
    let Some(found) = details::discover(path, DISCOVER) else { return };
    if qk_core::format::is_video(ext) {
        facts.details = video_sections(&found, facts.bytes);
    } else {
        facts.details = audio_sections(&found, facts.bytes);
    }
}

fn video_sections(found: &Discovered, bytes: Option<u64>) -> Vec<Section> {
    let mut sections = Vec::new();
    let mut rows = Vec::new();
    if let Some(duration) = found.duration {
        rows.push((tr!("Duration", "Duração").to_string(), clock(duration)));
    }
    if let Some(video) = found.video.first() {
        rows.push((tr!("Resolution", "Resolução").to_string(), format!("{} × {}", video.width, video.height)));
        if let Some((n, d)) = video.fps {
            rows.push((tr!("Frame rate", "Quadros").to_string(), trf!("{} fps", "{} q/s", decimal(f64::from(n) / f64::from(d), 3))));
        }
        let mut codec = vec![video.codec.clone()];
        codec.extend(video.depth.filter(|d| *d > 0).map(|d| format!("{d} bits")));
        if video.interlaced {
            codec.push(tr!("interlaced", "entrelaçado").to_string());
        }
        rows.push(("Codec".to_string(), codec.join(" · ")));
    }
    if let (Some(rate), true) = (overall_rate(found.duration, bytes), !rows.is_empty()) {
        rows.push((tr!("Bitrate", "Taxa").to_string(), rate));
    }
    if !rows.is_empty() {
        sections.push((tr!("Video", "Vídeo").to_string(), rows));
    }
    let audio: Vec<(String, String)> = found
        .audio
        .iter()
        .enumerate()
        .map(|(i, track)| {
            let label = language(track.language.as_deref()).unwrap_or_else(|| trf!("Track {}", "Faixa {}", i + 1));
            (label, [track.codec.clone(), channels(track.channels)].into_iter().filter(|s| !s.is_empty()).collect::<Vec<_>>().join(" · "))
        })
        .collect();
    if !audio.is_empty() {
        sections.push((tr!("Audio", "Áudio").to_string(), audio));
    }
    let subtitles: Vec<(String, String)> = found
        .subtitles
        .iter()
        .enumerate()
        .map(|(i, track)| {
            (language(track.language.as_deref()).unwrap_or_else(|| trf!("Track {}", "Faixa {}", i + 1)), track.format.clone())
        })
        .collect();
    if !subtitles.is_empty() {
        sections.push((tr!("Subtitles", "Legendas").to_string(), subtitles));
    }
    let chapters: Vec<(String, String)> = found
        .chapters
        .iter()
        .take(40)
        .enumerate()
        .map(|(i, (title, start))| {
            let title = if title.is_empty() { trf!("Chapter {}", "Capítulo {}", i + 1) } else { title.clone() };
            (title, clock(*start))
        })
        .collect();
    if !chapters.is_empty() {
        sections.push((tr!("Chapters", "Capítulos").to_string(), chapters));
    }
    sections
}

fn audio_sections(found: &Discovered, bytes: Option<u64>) -> Vec<Section> {
    let mut rows = Vec::new();
    if let Some(duration) = found.duration {
        rows.push((tr!("Duration", "Duração").to_string(), clock(duration)));
    }
    if let Some(track) = found.audio.first() {
        if !track.codec.is_empty() {
            rows.push((tr!("Format", "Formato").to_string(), track.codec.clone()));
        }
        if track.channels > 0 {
            rows.push((tr!("Channels", "Canais").to_string(), channels(track.channels)));
        }
        if track.rate > 0 {
            rows.push((tr!("Sample rate", "Amostragem").to_string(), format!("{} kHz", decimal(f64::from(track.rate) / 1000.0, 1))));
        }
        if track.depth > 0 && matches!(track.codec.as_str(), "FLAC" | "PCM" | "ALAC") {
            rows.push(("Bits".to_string(), format!("{} bits", track.depth)));
        }
        let rate = if track.bitrate > 0 { Some(bitrate(u64::from(track.bitrate))) } else { overall_rate(found.duration, bytes) };
        if let Some(rate) = rate {
            rows.push((tr!("Bitrate", "Taxa").to_string(), rate));
        }
    }
    if rows.is_empty() { Vec::new() } else { vec![(tr!("Audio", "Áudio").to_string(), rows)] }
}

/// Sections for a picture: its size and colour, the camera, when and where.
pub fn picture(path: &Path, source: [usize; 2], facts: &mut FileFacts) {
    let [w, h] = source;
    let pixels = w.saturating_mul(h);
    let mut image = vec![(
        tr!("Dimensions", "Dimensões").to_string(),
        if pixels >= 1_000_000 {
            format!("{w} × {h} · {} MP", decimal((w as f64) * (h as f64) / 1e6, 1))
        } else {
            format!("{w} × {h}")
        },
    )];
    if let Some(color) = &facts.color {
        image.push((tr!("Color", "Cor").to_string(), color.clone()));
    }
    facts.details.push((tr!("Image", "Imagem").to_string(), image));
    let Some(photo) = details::photo(path) else { return };
    let camera = camera_rows(&photo);
    if !camera.is_empty() {
        facts.details.push((tr!("Camera", "Câmera").to_string(), camera));
    }
    let mut when = Vec::new();
    if let Some(taken) = photo.taken.as_deref().and_then(exif_date) {
        when.push((tr!("Taken", "Tirada").to_string(), taken));
    }
    if let Some((lat, lon)) = photo.gps {
        let ns = if lat < 0.0 { "S" } else { "N" };
        let ew = if lon < 0.0 { "O" } else { "L" };
        when.push((
            tr!("Location", "Local").to_string(),
            format!("{}° {ns} · {}° {ew}", decimal(lat.abs(), 2), decimal(lon.abs(), 2)),
        ));
    }
    if !when.is_empty() {
        facts.details.push((tr!("When and where", "Quando e onde").to_string(), when));
    }
}

fn camera_rows(photo: &Photo) -> Vec<(String, String)> {
    let mut rows = Vec::new();
    if let Some(camera) = &photo.camera {
        rows.push((tr!("Device", "Aparelho").to_string(), camera.clone()));
    }
    if let Some(lens) = &photo.lens {
        rows.push((tr!("Lens", "Lente").to_string(), lens.clone()));
    }
    let mut exposure = Vec::new();
    if let Some(t) = photo.exposure.filter(|t| *t > 0.0) {
        exposure.push(if t < 1.0 { format!("1/{} s", (1.0 / t).round()) } else { format!("{} s", decimal(t, 1)) });
    }
    if let Some(f) = photo.f_number {
        exposure.push(format!("f/{}", decimal(f, 1)));
    }
    if let Some(iso) = photo.iso {
        exposure.push(format!("ISO {iso}"));
    }
    if !exposure.is_empty() {
        rows.push((tr!("Exposure", "Exposição").to_string(), exposure.join(" · ")));
    }
    match (photo.focal, photo.focal_35) {
        (Some(f), Some(f35)) if f35 > 0 && (f - f64::from(f35)).abs() > 0.5 => {
            rows.push((tr!("Focal length", "Focal").to_string(), format!("{} mm · {f35} mm equiv.", decimal(f, 1))));
        }
        (Some(f), _) => rows.push((tr!("Focal length", "Focal").to_string(), format!("{} mm", decimal(f, 1)))),
        (None, Some(f35)) if f35 > 0 => rows.push((tr!("Focal length", "Focal").to_string(), format!("{f35} mm equiv."))),
        _ => {}
    }
    if let Some(flash) = photo.flash {
        rows.push(("Flash".to_string(), if flash { tr!("Fired", "Disparou") } else { tr!("Did not fire", "Não disparou") }.to_string()));
    }
    rows
}

/// "2026:04:12 17:42:10" as "2026-04-12 17:42" ("12/04/2026 17:42" in Portuguese).
fn exif_date(text: &str) -> Option<String> {
    let (date, time) = text.split_once(' ')?;
    let mut parts = date.split(':');
    let (y, m, d) = (parts.next()?, parts.next()?, parts.next()?);
    let hm = time.get(..5)?;
    (y.len() == 4 && y != "0000").then(|| trf!("{y}-{m}-{d} {hm}", "{d}/{m}/{y} {hm}"))
}

/// The picture's brightness in 64 steps, the tallest 1: drawn over the
/// Image section.
pub fn histogram(image: &egui::ColorImage) -> [f32; 64] {
    let mut bins = [0u32; 64];
    let step = (image.pixels.len() / 200_000).max(1);
    for pixel in image.pixels.iter().step_by(step) {
        if pixel.a() == 0 {
            continue;
        }
        let [r, g, b, _] = pixel.to_array();
        let luma = 0.2126 * f32::from(r) + 0.7152 * f32::from(g) + 0.0722 * f32::from(b);
        bins[((luma / 256.0) * 64.0).min(63.0) as usize] += 1;
    }
    let most = bins.iter().copied().max().unwrap_or(0).max(1) as f32;
    bins.map(|count| count as f32 / most)
}

/// Lines, words, characters, encoding, line ends and indentation.
pub fn text(path: &Path, facts: &mut FileFacts) {
    let Ok(file) = std::fs::File::open(path) else { return };
    let mut bytes = Vec::new();
    if file.take(TEXT_COUNT_LIMIT + 1).read_to_end(&mut bytes).is_err() {
        return;
    }
    let cut = bytes.len() as u64 > TEXT_COUNT_LIMIT;
    bytes.truncate(TEXT_COUNT_LIMIT as usize);
    facts.details.push((tr!("Text", "Texto").to_string(), text_rows(&bytes, cut)));
}

fn text_rows(bytes: &[u8], cut: bool) -> Vec<(String, String)> {
    let bom = bytes.starts_with(b"\xEF\xBB\xBF");
    let utf8 = match std::str::from_utf8(bytes) {
        Ok(_) => true,
        // A character cut by the limit is still UTF-8.
        Err(err) => cut && err.error_len().is_none(),
    };
    let text = String::from_utf8_lossy(bytes);
    let over = |n: usize| if cut { trf!("over {}", "mais de {}", qk_ui::status_bar::grouped(n)) } else { qk_ui::status_bar::grouped(n) };
    let crlf = bytes.windows(2).filter(|w| w == b"\r\n").count();
    let lf = bytes.iter().filter(|b| **b == b'\n').count();
    let lines = if bytes.is_empty() { 0 } else { lf + usize::from(!bytes.ends_with(b"\n")) };
    let mut rows = vec![
        (tr!("Lines", "Linhas").to_string(), over(lines)),
        (tr!("Words", "Palavras").to_string(), over(text.split_whitespace().count())),
        (tr!("Characters", "Caracteres").to_string(), over(text.chars().count())),
        (
            tr!("Encoding", "Codificação").to_string(),
            match (utf8, bom) {
                (true, true) => tr!("UTF-8 with BOM", "UTF-8 com BOM"),
                (true, false) => "UTF-8",
                (false, _) => tr!("Not UTF-8", "Não é UTF-8"),
            }
            .to_string(),
        ),
    ];
    if lf > 0 {
        let ends = match crlf {
            0 => "LF",
            n if n == lf => "CRLF",
            _ => tr!("Mixed", "Misto"),
        };
        rows.push((tr!("Line endings", "Fim de linha").to_string(), ends.to_string()));
    }
    if let Some(indent) = indentation(&text) {
        rows.push((tr!("Indentation", "Recuo").to_string(), indent));
    }
    rows
}

/// "Tabs", "2 spaces": what most indented lines start with.
fn indentation(text: &str) -> Option<String> {
    let mut tabs = 0usize;
    let mut spaced = 0usize;
    let mut widths = [0usize; 9];
    for line in text.lines() {
        if line.starts_with('\t') {
            tabs += 1;
        } else {
            let spaces = line.len() - line.trim_start_matches(' ').len();
            if spaces > 0 && spaces < line.len() {
                spaced += 1;
                for (width, count) in widths.iter_mut().enumerate().skip(2) {
                    if spaces % width == 0 {
                        *count += 1;
                    }
                }
            }
        }
    }
    if tabs == 0 && spaced == 0 {
        return None;
    }
    if tabs >= spaced {
        return Some(tr!("Tabs", "Tabulação").to_string());
    }
    // The widest step nearly every spaced line is a multiple of.
    let width = [8, 4, 3, 2].into_iter().find(|w| widths[*w] * 10 >= spaced * 9).unwrap_or(1);
    if width == 1 {
        return Some(tr!("1 space", "1 espaço").to_string());
    }
    Some(trf!("{width} spaces", "{width} espaços"))
}

/// A folder's make-up by kind, its running time and its newest item.
pub fn folder(path: &Path, facts: &mut FileFacts) {
    let Ok(read) = std::fs::read_dir(path) else { return };
    let mut kinds: Vec<(&'static str, &'static str, usize, u64)> = Vec::new();
    let mut media = Vec::new();
    let mut newest: Option<(std::time::SystemTime, String)> = None;
    let mut total = 0u64;
    for entry in read.flatten().take(FOLDER_ENTRIES_MAX) {
        let Ok(md) = entry.metadata() else { continue };
        let name = entry.file_name();
        if name.as_encoded_bytes().starts_with(b".") {
            continue;
        }
        if let Ok(modified) = md.modified() {
            if newest.as_ref().is_none_or(|(at, _)| modified > *at) {
                newest = Some((modified, name.to_string_lossy().into_owned()));
            }
        }
        let ext = Path::new(&name).extension().map(|e| e.to_string_lossy().to_ascii_lowercase()).unwrap_or_default();
        let (one, many) = if md.is_dir() {
            (tr!("folder", "pasta"), tr!("folders", "pastas"))
        } else if qk_core::format::is_video(&ext) {
            (tr!("video", "vídeo"), tr!("videos", "vídeos"))
        } else if is_picture(&ext) {
            (tr!("image", "imagem"), tr!("images", "imagens"))
        } else if qk_core::is_audio(&ext) {
            (tr!("audio file", "áudio"), tr!("audio files", "áudios"))
        } else if is_text(&ext) || matches!(ext.as_str(), "pdf" | "epub" | "docx" | "odt" | "xlsx" | "ods" | "pptx") {
            (tr!("document", "documento"), tr!("documents", "documentos"))
        } else {
            (tr!("other", "outro"), tr!("others", "outros"))
        };
        let size = if md.is_file() { md.len() } else { 0 };
        total = total.saturating_add(size);
        if md.is_file() && (qk_core::format::is_video(&ext) || qk_core::is_audio(&ext)) && media.len() < FOLDER_MEDIA_MAX {
            media.push(entry.path());
        }
        match kinds.iter_mut().find(|(o, ..)| *o == one) {
            Some(kind) => {
                kind.2 = kind.2.saturating_add(1);
                kind.3 = kind.3.saturating_add(size);
            }
            None => kinds.push((one, many, 1, size)),
        }
    }
    // Biggest first; folders, which carry no size here, last.
    let folder = tr!("folder", "pasta");
    kinds.sort_by(|a, b| (a.0 == folder).cmp(&(b.0 == folder)).then(b.3.cmp(&a.3)).then(b.2.cmp(&a.2)));
    facts.breakdown = kinds
        .into_iter()
        .map(|(one, many, count, size)| (format!("{} {}", qk_ui::status_bar::grouped(count), if count == 1 { one } else { many }), count, size))
        .collect();

    let mut rows = Vec::new();
    if let Some((time, partial)) = running_time(&media) {
        let text = hours(time);
        rows.push((tr!("Duration", "Duração").to_string(), if partial { trf!("over {text}", "mais de {text}") } else { text }));
    }
    if total > 0 {
        rows.push((tr!("Files", "Arquivos").to_string(), qk_core::format_size(total)));
    }
    if let Some((at, name)) = newest {
        rows.push((tr!("Newest", "Mais novo").to_string(), format!("{name} · {}", qk_core::format_relative(at))));
    }
    if !rows.is_empty() {
        facts.details.push((tr!("General", "Geral").to_string(), rows));
    }
}

/// The job a worker does for [`running_time`].
pub const CLIPS_JOB: &str = "clips";

/// [`clips_time`] in a confined process, wherever there is one.
fn running_time(files: &[std::path::PathBuf]) -> Option<(Duration, bool)> {
    use qk_media::sandbox::{self, Outcome};
    if files.is_empty() {
        return None;
    }
    if !sandbox::available() {
        return clips_time(files);
    }
    let paths: Vec<&Path> = files.iter().map(|file| file.as_path()).collect();
    match sandbox::run(&[CLIPS_JOB.into()], &paths, FOLDER_MEDIA_TIME * 4, 1024, None) {
        Outcome::Done(answer) => serde_json::from_slice(&answer).ok()?,
        Outcome::Crashed(_) | Outcome::Stopped(_) => None,
    }
}

/// The summed length of `files`; true when time ran out before the end.
pub fn clips_time(files: &[std::path::PathBuf]) -> Option<(Duration, bool)> {
    let discoverer = details::MediaDiscoverer::new(FOLDER_PER_FILE)?;
    let deadline = Instant::now() + FOLDER_MEDIA_TIME;
    let mut sum = Duration::ZERO;
    let mut read = 0;
    for file in files {
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            break;
        }
        if let Some(duration) = discoverer.discover(file).and_then(|d| d.duration) {
            sum += duration;
        }
        read += 1;
    }
    (sum > Duration::ZERO).then_some((sum, read < files.len()))
}

/// "24:10", "1:02:03".
fn clock(d: Duration) -> String {
    let s = d.as_secs();
    if s >= 3600 { format!("{}:{:02}:{:02}", s / 3600, s / 60 % 60, s % 60) } else { format!("{}:{:02}", s / 60, s % 60) }
}

/// "4 h 50 min", "38 min".
fn hours(d: Duration) -> String {
    let minutes = (d.as_secs() + 30) / 60;
    match (minutes / 60, minutes % 60) {
        (0, m) => format!("{m} min"),
        (h, 0) => format!("{h} h"),
        (h, m) => format!("{h} h {m} min"),
    }
}

/// `value` with up to `places` decimals, trailing zeros dropped.
fn decimal(value: f64, places: usize) -> String {
    let text = format!("{value:.places$}");
    let text = if text.contains('.') { text.trim_end_matches('0').trim_end_matches('.').to_string() } else { text };
    qk_core::lang::decimal(text)
}

fn bitrate(bits: u64) -> String {
    if bits >= 1_000_000 {
        format!("{} Mb/s", decimal(bits as f64 / 1e6, 1))
    } else {
        format!("{} kb/s", (bits as f64 / 1e3).round())
    }
}

/// The whole file's rate: its size over its length.
fn overall_rate(duration: Option<Duration>, bytes: Option<u64>) -> Option<String> {
    let (seconds, bytes) = (duration?.as_secs_f64(), bytes?);
    (seconds > 0.5).then(|| bitrate((bytes as f64 * 8.0 / seconds) as u64))
}

fn channels(n: u32) -> String {
    match n {
        0 => String::new(),
        1 => "mono".to_string(),
        2 => "2.0".to_string(),
        6 => "5.1".to_string(),
        8 => "7.1".to_string(),
        n => trf!("{n} channels", "{n} canais"),
    }
}

/// A track's language by name: "jpn", "ja" or "ja-JP" read as Japanese.
fn language(code: Option<&str>) -> Option<String> {
    let code = code?.trim();
    let base = code.split(['-', '_']).next()?.to_ascii_lowercase();
    let name = match base.as_str() {
        "ja" | "jpn" => tr!("Japanese", "Japonês"),
        "en" | "eng" => tr!("English", "Inglês"),
        "pt" | "por" => tr!("Portuguese", "Português"),
        "es" | "spa" => tr!("Spanish", "Espanhol"),
        "fr" | "fre" | "fra" => tr!("French", "Francês"),
        "de" | "ger" | "deu" => tr!("German", "Alemão"),
        "it" | "ita" => tr!("Italian", "Italiano"),
        "ko" | "kor" => tr!("Korean", "Coreano"),
        "zh" | "chi" | "zho" => tr!("Chinese", "Chinês"),
        "ru" | "rus" => tr!("Russian", "Russo"),
        "ar" | "ara" => tr!("Arabic", "Árabe"),
        "hi" | "hin" => "Hindi",
        "und" | "" => return None,
        _ => return Some(code.to_string()),
    };
    Some(name.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn words_numbers_and_languages() {
        assert_eq!(clock(Duration::from_secs(24 * 60 + 10)), "24:10");
        assert_eq!(clock(Duration::from_secs(3723)), "1:02:03");
        assert_eq!(hours(Duration::from_secs(4 * 3600 + 50 * 60)), "4 h 50 min");
        assert_eq!(decimal(24000.0 / 1001.0, 3), "23.976");
        assert_eq!(decimal(25.0, 3), "25");
        assert_eq!(bitrate(7_700_000), "7.7 Mb/s");
        assert_eq!(language(Some("jpn")).as_deref(), Some("Japanese"));
        assert_eq!(language(Some("pt-BR")).as_deref(), Some("Portuguese"));
        assert_eq!(language(Some("und")), None);
        assert_eq!(exif_date("2026:04:12 17:42:10").as_deref(), Some("2026-04-12 17:42"));
    }

    #[test]
    fn text_counts_ends_and_indentation() {
        let rows = text_rows(b"fn main() {\r\n    let a = 1;\r\n    if a {\r\n        x();\r\n    }\r\n}\r\n", false);
        let get = |k: &str| rows.iter().find(|(l, _)| l == k).map(|(_, v)| v.as_str());
        assert_eq!(get("Lines"), Some("6"));
        assert_eq!(get("Line endings"), Some("CRLF"));
        assert_eq!(get("Indentation"), Some("4 spaces"));
        assert_eq!(get("Encoding"), Some("UTF-8"));
        let three = text_rows(b"a\n   b\n   c\n", false);
        assert!(three.contains(&("Indentation".to_string(), "3 spaces".to_string())));
        let tabbed = text_rows(b"a\n\tb\n\tc\n", false);
        assert!(tabbed.contains(&("Indentation".to_string(), "Tabs".to_string())));
        let latin = text_rows(b"caf\xe9\n", false);
        assert!(latin.contains(&("Encoding".to_string(), "Not UTF-8".to_string())));
    }

    #[test]
    fn a_folder_is_counted_by_kind() {
        let dir = std::env::temp_dir().join(format!("quack-folder-details-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("Extras")).unwrap();
        std::fs::write(dir.join("ep01.mkv"), vec![0u8; 3000]).unwrap();
        std::fs::write(dir.join("ep02.mkv"), vec![0u8; 3000]).unwrap();
        std::fs::write(dir.join("poster.jpg"), vec![0u8; 500]).unwrap();
        std::fs::write(dir.join("notas.md"), b"oi").unwrap();
        let mut facts = FileFacts::default();
        folder(&dir, &mut facts);
        std::fs::remove_dir_all(&dir).unwrap();
        let names: Vec<&str> = facts.breakdown.iter().map(|(n, ..)| n.as_str()).collect();
        assert_eq!(names, ["2 videos", "1 image", "1 document", "1 folder"]);
        assert_eq!(facts.breakdown[0].2, 6000);
    }
}
