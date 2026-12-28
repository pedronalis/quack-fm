//! Freedesktop thumbnail keys shared by listing and decoding workers.
use crate::thumb::MediaFacts;
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

/// `file://` URI with every byte outside the unreserved set escaped, as the
/// thumbnail spec hashes it.
pub fn file_uri(path: &Path) -> String {
    use std::os::unix::ffi::OsStrExt;
    let mut uri = String::from("file://");
    for &byte in path.as_os_str().as_bytes() {
        let keep = byte.is_ascii_alphanumeric() || b"-._~/!$&'()*+,;=:@".contains(&byte);
        if keep {
            uri.push(byte as char);
        } else {
            uri.push_str(&format!("%{byte:02X}"));
        }
    }
    uri
}

pub(crate) fn hashed_name(uri: &str) -> String {
    let mut name = qk_core::digest::hex(&qk_core::digest::md5(uri.as_bytes()));
    name.push_str(".png");
    name
}

pub(crate) fn mtime_secs(mtime: SystemTime) -> u64 {
    mtime
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

pub(crate) fn cached_facts(file: &Path, uri: &str, mtime: SystemTime) -> Option<MediaFacts> {
    let decoder = png::Decoder::new(std::io::BufReader::new(std::fs::File::open(file).ok()?));
    let reader = decoder.read_info().ok()?;
    thumb_keys(reader.info(), uri, mtime)
}

/// The spec keys of a cached thumbnail, when its `Thumb::URI` and
/// `Thumb::MTime` still match the file.
pub(crate) fn thumb_keys(info: &png::Info, uri: &str, mtime: SystemTime) -> Option<MediaFacts> {
    let texts = info
        .uncompressed_latin1_text
        .iter()
        .map(|t| (t.keyword.as_str(), t.text.clone()))
        .chain(
            info.utf8_text
                .iter()
                .filter_map(|t| Some((t.keyword.as_str(), t.get_text().ok()?))),
        );
    let (mut uri_ok, mut mtime_ok) = (false, false);
    let (mut width, mut height, mut length_ms) = (None, None, None);
    for (key, value) in texts {
        let number = value.trim().parse::<u64>().ok();
        match key {
            "Thumb::URI" => uri_ok = value == uri,
            "Thumb::MTime" => mtime_ok = number == Some(mtime_secs(mtime)),
            "Thumb::Image::Width" => width = number.and_then(|n| u32::try_from(n).ok()),
            "Thumb::Image::Height" => height = number.and_then(|n| u32::try_from(n).ok()),
            "Thumb::Movie::Length" => length_ms = number.and_then(|secs| secs.checked_mul(1000)),
            _ => {}
        }
    }
    (uri_ok && mtime_ok).then_some(MediaFacts {
        size: width.zip(height),
        length_ms,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn both_png_text_encodings_obey_the_same_validity_and_fields() {
        let uri = "file:///files/a%20b.mp4";
        let mtime = UNIX_EPOCH + std::time::Duration::from_secs(123);
        for utf8 in [false, true] {
            let mut bytes = Vec::new();
            let mut encoder = png::Encoder::new(&mut bytes, 1, 1);
            encoder.set_color(png::ColorType::Rgb);
            for (key, value) in [
                ("Thumb::URI", uri),
                ("Thumb::MTime", "123"),
                ("Thumb::Image::Width", "1920"),
                ("Thumb::Image::Height", "1080"),
                ("Thumb::Movie::Length", "42"),
            ] {
                if utf8 {
                    encoder.add_itxt_chunk(key.into(), value.into()).unwrap();
                } else {
                    encoder.add_text_chunk(key.into(), value.into()).unwrap();
                }
            }
            encoder
                .write_header()
                .unwrap()
                .write_image_data(&[0, 0, 0])
                .unwrap();
            let reader = png::Decoder::new(std::io::Cursor::new(bytes))
                .read_info()
                .unwrap();
            assert_eq!(
                thumb_keys(reader.info(), uri, mtime),
                Some(MediaFacts {
                    size: Some((1920, 1080)),
                    length_ms: Some(42000)
                })
            );
            assert_eq!(thumb_keys(reader.info(), "file:///wrong", mtime), None);
            assert_eq!(thumb_keys(reader.info(), uri, UNIX_EPOCH), None);
        }
    }

    #[test]
    fn movie_length_overflow_returns_none() {
        let uri = "file:///files/huge.mp4";
        let mtime = UNIX_EPOCH + std::time::Duration::from_secs(7);
        let mut bytes = Vec::new();
        let mut encoder = png::Encoder::new(&mut bytes, 1, 1);
        encoder.set_color(png::ColorType::Rgb);
        encoder.add_text_chunk("Thumb::URI".into(), uri.into()).unwrap();
        encoder.add_text_chunk("Thumb::MTime".into(), "7".into()).unwrap();
        encoder.add_text_chunk("Thumb::Movie::Length".into(), u64::MAX.to_string()).unwrap();
        encoder.write_header().unwrap().write_image_data(&[0, 0, 0]).unwrap();
        let reader = png::Decoder::new(std::io::Cursor::new(bytes)).read_info().unwrap();
        assert_eq!(thumb_keys(reader.info(), uri, mtime).and_then(|f| f.length_ms), None);
    }
}
