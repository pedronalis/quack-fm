//! Human-readable formatting. Decimal units (1 KB = 1000 B), like the Finder.

use chrono::{DateTime, Local, NaiveDate, NaiveDateTime};
use std::time::SystemTime;

use crate::entry::{CHILD_COUNT_CAP, Entry, EntryKind};

pub fn format_size(bytes: u64) -> String {
    const UNITS: [&str; 6] = ["B", "KB", "MB", "GB", "TB", "PB"];
    if bytes < 1000 {
        return format!("{bytes} B");
    }
    let mut value = bytes as f64;
    let mut unit = 0;
    while value >= 1000.0 && unit + 1 < UNITS.len() {
        value /= 1000.0;
        unit += 1;
    }
    if value >= 999.5 && unit + 1 < UNITS.len() {
        value /= 1000.0;
        unit += 1;
    }
    if value < 10.0 {
        crate::lang::decimal(format!("{:.1} {}", value, UNITS[unit]))
    } else {
        format!("{:.0} {}", value, UNITS[unit])
    }
}

fn local_datetime(time: SystemTime) -> Option<DateTime<Local>> {
    let utc = match time.duration_since(SystemTime::UNIX_EPOCH) {
        Ok(d) => chrono::DateTime::from_timestamp(i64::try_from(d.as_secs()).ok()?, d.subsec_nanos())?,
        Err(e) => {
            let d = e.duration();
            let secs = i64::try_from(d.as_secs()).ok()?;
            if d.subsec_nanos() == 0 {
                chrono::DateTime::from_timestamp(secs.checked_neg()?, 0)?
            } else {
                chrono::DateTime::from_timestamp(secs.checked_neg()?.checked_sub(1)?, 1_000_000_000 - d.subsec_nanos())?
            }
        }
    };
    Some(utc.with_timezone(&Local))
}

pub fn format_datetime(time: SystemTime) -> String {
    local_datetime(time).map_or_else(|| "—".to_string(), |dt| full(dt.naive_local()))
}

pub(crate) fn full(dt: NaiveDateTime) -> String {
    dt.format(tr!("%Y-%m-%d %H:%M", "%d/%m/%Y %H:%M")).to_string()
}

/// "Today, 14:20", "Yesterday, 19:02", or the date alone for anything older.
pub fn format_relative(time: SystemTime) -> String {
    local_datetime(time)
        .map(|dt| relative_to(dt.naive_local(), Local::now().date_naive()))
        .unwrap_or_else(|| "—".to_string())
}

pub(crate) fn relative_to(dt: NaiveDateTime, today: NaiveDate) -> String {
    let day = dt.date();
    if day == today {
        dt.format(tr!("Today, %H:%M", "Hoje, %H:%M")).to_string()
    } else if today.pred_opt() == Some(day) {
        dt.format(tr!("Yesterday, %H:%M", "Ontem, %H:%M")).to_string()
    } else {
        dt.format(tr!("%Y-%m-%d", "%d/%m/%Y")).to_string()
    }
}

/// "1,284,902": a thin group of three in the language's own way.
pub fn grouped(n: i64) -> String {
    let digits = n.to_string();
    let mut out = String::with_capacity(digits.len() + digits.len() / 3);
    for (i, c) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            out.push(if crate::lang::pt() { '\u{a0}' } else { ',' });
        }
        out.push(c);
    }
    out
}

/// Item count of a folder: "1 item", "48 items", "10,000+ items".
pub fn format_count(count: u32) -> String {
    let digits = grouped(count.into());
    match count {
        1 => "1 item".to_string(),
        n if n >= CHILD_COUNT_CAP => trf!("{digits}+ items", "{digits}+ itens"),
        _ => trf!("{digits} items", "{digits} itens"),
    }
}

pub fn kind_label(entry: &Entry) -> String {
    if entry.kind == EntryKind::Dir {
        return tr!("Folder", "Pasta").to_string();
    }
    if let Some(target) = &entry.link_target {
        return trf!("Link to {}", "Link para {}", target.display());
    }

    if entry.path.file_name().is_some_and(is_archive) {
        return tr!("Archive", "Arquivo compactado").to_string();
    }
    let ext = entry.extension().unwrap_or_default();
    let label = match ext.as_str() {
        "png" => tr!("PNG image", "Imagem PNG"),
        "jpg" | "jpeg" => tr!("JPEG image", "Imagem JPEG"),
        "gif" => tr!("GIF image", "Imagem GIF"),
        "webp" => tr!("WebP image", "Imagem WebP"),
        "svg" => tr!("SVG image", "Imagem SVG"),
        "avif" => tr!("AVIF image", "Imagem AVIF"),
        "heic" => tr!("HEIC image", "Imagem HEIC"),
        "pdf" => "PDF",
        "txt" => tr!("Text", "Texto"),
        "md" | "markdown" => "Markdown",
        "csv" => tr!("CSV spreadsheet", "Planilha CSV"),
        "odt" | "doc" | "docx" | "rtf" => tr!("Document", "Documento"),
        "ods" | "xls" | "xlsx" => tr!("Spreadsheet", "Planilha"),
        "rs" => tr!("Rust source", "Código-fonte Rust"),
        "toml" => tr!("TOML config", "Configuração TOML"),
        "json" => tr!("JSON data", "Dados JSON"),
        "yaml" | "yml" => tr!("YAML data", "Dados YAML"),
        "sh" => tr!("Shell script", "Script shell"),
        "py" => tr!("Python script", "Script Python"),
        "js" => tr!("JavaScript source", "Código JavaScript"),
        "ts" => tr!("TypeScript source", "Código TypeScript"),
        "html" => tr!("HTML document", "Documento HTML"),
        "css" => tr!("CSS stylesheet", "Folha de estilo CSS"),
        "mp4" => tr!("MP4 video", "Vídeo MP4"),
        ext if is_video(ext) => tr!("Video", "Vídeo"),
        ext if is_audio(ext) => tr!("Audio", "Áudio"),
        "deb" | "rpm" => tr!("Software package", "Pacote de software"),
        "torrent" => "Torrent",
        "desktop" => tr!("App launcher", "Atalho de aplicativo"),
        "" => tr!("File", "Arquivo"),
        other => return trf!("{} file", "Arquivo {}", other.to_ascii_uppercase()),
    };
    label.to_string()
}

/// How the files an archive holds are stored.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ArchiveKind {
    Zip,
    Tar(Compression),
    /// 7z, rar and disc images: what `7z` lists.
    SevenZip,
    /// One file compressed alone (`notas.txt.gz`): nothing to list.
    Single,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Compression {
    None,
    Gzip,
    Xz,
    Zstd,
    Bzip2,
    Lzip,
    Lzma,
}

/// The one table of archive names, matched on the name's bytes (lower
/// case), so a name that is not UTF-8 is never guessed at. The whole name
/// counts: `.tar.gz` is a tar.
pub fn archive_kind(name: &std::ffi::OsStr) -> Option<ArchiveKind> {
    use std::os::unix::ffi::OsStrExt;
    let name = name.as_bytes().to_ascii_lowercase();
    let ends = |suffixes: &[&str]| suffixes.iter().any(|s| name.ends_with(s.as_bytes()));
    Some(if ends(&[".zip", ".cbz"]) {
        ArchiveKind::Zip
    } else if ends(&[".tar"]) {
        ArchiveKind::Tar(Compression::None)
    } else if ends(&[".tar.gz", ".tgz"]) {
        ArchiveKind::Tar(Compression::Gzip)
    } else if ends(&[".tar.xz", ".txz"]) {
        ArchiveKind::Tar(Compression::Xz)
    } else if ends(&[".tar.zst", ".tzst"]) {
        ArchiveKind::Tar(Compression::Zstd)
    } else if ends(&[".tar.bz2", ".tbz2", ".tbz"]) {
        ArchiveKind::Tar(Compression::Bzip2)
    } else if ends(&[".tar.lz"]) {
        ArchiveKind::Tar(Compression::Lzip)
    } else if ends(&[".tar.lzma", ".tlz"]) {
        ArchiveKind::Tar(Compression::Lzma)
    } else if ends(&[".7z", ".rar", ".cbr", ".iso"]) {
        ArchiveKind::SevenZip
    } else if ends(&[".gz", ".xz", ".zst", ".bz2", ".lz", ".lzma"]) {
        ArchiveKind::Single
    } else {
        return None;
    })
}

/// A compressed archive: labelled and drawn as one. A disc image is listed
/// like an archive but keeps its own kind ("Disc image").
pub fn is_archive(name: &std::ffi::OsStr) -> bool {
    use std::os::unix::ffi::OsStrExt;
    let iso = name.as_bytes().to_ascii_lowercase().ends_with(b".iso");
    archive_kind(name).is_some() && !iso
}

/// Extensions (lower case) Quick Look plays as sound.
pub const AUDIO_EXTS: &[&str] = &[
    "mp3", "flac", "ogg", "opus", "wav", "m4a", "aac", "aif", "aiff", "ape", "wv", "tta", "wma",
    "mka", "oga", "spx", "amr", "ac3", "dts", "dsf",
];

/// Extensions (lower case) Quick Look plays as video.
pub const VIDEO_EXTS: &[&str] = &[
    "mp4", "mkv", "webm", "mov", "avi", "m4v", "m2ts", "wmv", "flv", "mpg", "mpeg", "3gp", "asf",
    "mxf", "ogv", "vob",
];

/// Extensions (lower case) Quick Look plays as sound.
pub fn is_audio(ext: &str) -> bool {
    AUDIO_EXTS.contains(&ext)
}

/// Extensions (lower case) Quick Look plays as video.
pub fn is_video(ext: &str) -> bool {
    VIDEO_EXTS.contains(&ext)
}

/// Pictures the `image` crate decodes itself.
pub fn is_native_picture(ext: &str) -> bool {
    matches!(
        ext,
        "png" | "jpg" | "jpeg" | "jpe" | "jfif" | "gif" | "webp" | "bmp" | "tif" | "tiff" | "ico" | "tga"
            | "hdr" | "exr" | "qoi" | "dds" | "ff" | "pbm" | "pgm" | "ppm" | "pnm" | "pam"
    )
}

/// Pictures handed to ImageMagick: modern codecs, layered editors' files
/// and camera raw.
pub fn is_magick_picture(ext: &str) -> bool {
    matches!(
        ext,
        "heic" | "heif" | "hif" | "avif" | "jxl" | "jp2" | "j2k" | "jpf" | "jpx" | "psd" | "psb" | "xcf"
            | "pcx" | "eps" | "dng" | "cr2" | "cr3" | "crw" | "nef" | "nrw" | "arw" | "srf" | "sr2" | "raf"
            | "orf" | "rw2" | "pef" | "srw" | "x3f" | "erf" | "kdc" | "mrw" | "3fr" | "iiq"
    )
}

/// Sound stored sample by sample, whose bit depth means something.
pub fn is_lossless_audio(ext: &str) -> bool {
    matches!(ext, "flac" | "wav" | "aif" | "aiff" | "ape" | "wv" | "tta")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sizes_use_decimal_units() {
        assert_eq!(format_size(999), "999 B");
        assert_eq!(format_size(1000), "1.0 KB");
        assert_eq!(format_size(1_460_000), "1.5 MB");
        assert_eq!(format_size(12_000_000), "12 MB");
        assert_eq!(format_size(3_000_000_000), "3.0 GB");
    }

    #[test]
    fn relative_dates_name_today_and_yesterday() {
        let day = |d| NaiveDate::from_ymd_opt(2026, 10, d).unwrap();
        let today = day(19);
        let at = |d, h, m| day(d).and_hms_opt(h, m, 0).unwrap();
        assert_eq!(relative_to(at(19, 14, 20), today), "Today, 14:20");
        assert_eq!(relative_to(at(18, 19, 2), today), "Yesterday, 19:02");
        assert_eq!(relative_to(at(2, 9, 0), today), "2026-10-02");
    }

    #[test]
    fn counts_folder_items() {
        assert_eq!(format_count(1), "1 item");
        assert_eq!(format_count(48), "48 items");
        assert_eq!(format_count(CHILD_COUNT_CAP), "10,000+ items");
    }

    #[test]
    fn kind_labels_cover_common_types() {
        let pdf = Entry::new("a.pdf".into(), "/tmp/a.pdf".into(), EntryKind::File);
        assert_eq!(kind_label(&pdf), "PDF");
        let dir = Entry::new("sub".into(), "/tmp/sub".into(), EntryKind::Dir);
        assert_eq!(kind_label(&dir), "Folder");
        let odd = Entry::new("x.xyz".into(), "/tmp/x.xyz".into(), EntryKind::File);
        assert_eq!(kind_label(&odd), "XYZ file");
    }

    #[test]
    fn extreme_timestamps_format_as_dash() {
        let far_future = SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(10_000_000_000_000);
        let far_past = SystemTime::UNIX_EPOCH
            .checked_sub(std::time::Duration::from_secs(10_000_000_000_000))
            .unwrap();
        for time in [far_future, far_past] {
            assert_eq!(format_datetime(time), "—");
            assert_eq!(format_relative(time), "—");
        }
    }
}
