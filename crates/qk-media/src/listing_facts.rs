//! Cheap media metadata for directory listings, independent of thumbnail decoding.
use crate::thumb::MediaFacts;
use std::path::Path;
use std::time::SystemTime;

pub fn read(root: &Path, path: &Path, mtime: SystemTime) -> Option<MediaFacts> {
    use crate::thumb::{file_uri, source_for, ThumbSource};
    let source = source_for(path)?;
    let uri = file_uri(path);
    let name = crate::thumbnail_metadata::hashed_name(&uri);
    let mut facts = MediaFacts::default();
    for size in ["x-large", "large", "normal"] {
        if let Some(found) = crate::thumbnail_metadata::cached_facts(&root.join(size).join(&name), &uri, mtime) {
            facts.size = facts.size.or(found.size);
            facts.length_ms = facts.length_ms.or(found.length_ms);
            if facts.size.is_some() && facts.length_ms.is_some() {
                break;
            }
        }
    }
    if facts.size.is_none() && source == ThumbSource::Image {
        facts.size = image::ImageReader::open(path)
            .ok()
            .and_then(|reader| reader.with_guessed_format().ok())
            .and_then(|reader| reader.into_dimensions().ok());
    }
    (facts != MediaFacts::default()).then_some(facts)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::thumb::{cache_path, file_uri, ThumbSize};

    #[test]
    fn cache_requires_matching_uri_and_mtime_and_falls_back_to_image_header() {
        let root =
            std::env::temp_dir().join(format!("quack-listing-validity-{}", std::process::id()));
        std::fs::create_dir_all(&root).unwrap();
        let source = root.join("photo.jpg");
        image::RgbImage::new(12, 9).save(&source).unwrap();
        let mtime = std::time::UNIX_EPOCH + std::time::Duration::from_secs(123);
        assert_eq!(
            read(&root, &source, mtime),
            Some(MediaFacts {
                size: Some((12, 9)),
                length_ms: None
            })
        );
        let file = cache_path(&root, &source, ThumbSize::XLarge);
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        for (uri, stamp, expected) in [
            ("wrong-uri".to_string(), "123", (12, 9)),
            (file_uri(&source), "122", (12, 9)),
            (file_uri(&source), "123", (640, 480)),
        ] {
            let mut encoder = png::Encoder::new(std::fs::File::create(&file).unwrap(), 1, 1);
            encoder.set_color(png::ColorType::Rgb);
            for (key, value) in [
                ("Thumb::URI", uri),
                ("Thumb::MTime", stamp.into()),
                ("Thumb::Image::Width", "640".into()),
                ("Thumb::Image::Height", "480".into()),
            ] {
                encoder.add_text_chunk(key.into(), value).unwrap();
            }
            encoder
                .write_header()
                .unwrap()
                .write_image_data(&[0, 0, 0])
                .unwrap();
            assert_eq!(read(&root, &source, mtime).unwrap().size, Some(expected));
        }
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    #[ignore = "200-photo metadata benchmark; run under /tmp/quack-bench.lock"]
    fn benchmark_photo_metadata() {
        let dir = std::env::var_os("QUACK_PHOTOS_FIXTURE").expect("set QUACK_PHOTOS_FIXTURE");
        let listing = qk_core::read_directory_with(
            Path::new(&dir),
            qk_core::ReadOptions {
                with_stat: true,
                ..Default::default()
            },
        );
        assert_eq!(listing.entries.len(), 200);
        let root =
            std::env::temp_dir().join(format!("quack-empty-metadata-cache-{}", std::process::id()));
        for pass in 0..3 {
            let start = std::time::Instant::now();
            let old: Vec<_> = listing
                .entries
                .iter()
                .map(|e| crate::thumb::media_facts(&root, &e.path, e.mtime.unwrap()))
                .collect();
            let old_ms = start.elapsed().as_secs_f64() * 1000.0;
            let start = std::time::Instant::now();
            let new: Vec<_> = listing
                .entries
                .iter()
                .map(|e| read(&root, &e.path, e.mtime.unwrap()))
                .collect();
            let new_ms = start.elapsed().as_secs_f64() * 1000.0;
            assert_eq!(old, new);
            println!(
                "metadata pass={pass} photos=200 legacy_ms={old_ms:.3} current_ms={new_ms:.3}"
            );
        }
    }

    #[test]
    fn partial_cache_keeps_looking_for_missing_fields() {
        let root = std::env::temp_dir().join(format!("quack-listing-facts-{}", std::process::id()));
        let source = root.join("missing.mp4");
        let mtime = std::time::UNIX_EPOCH + std::time::Duration::from_secs(123);
        for (size, length) in [(ThumbSize::XLarge, None), (ThumbSize::Normal, Some("999"))] {
            let path = cache_path(&root, &source, size);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            let mut encoder = png::Encoder::new(std::fs::File::create(path).unwrap(), 1, 1);
            encoder.set_color(png::ColorType::Rgb);
            for (key, value) in [
                ("Thumb::URI", file_uri(&source)),
                ("Thumb::MTime", "123".into()),
                ("Thumb::Image::Width", if length.is_some() { "320" } else { "640" }.into()),
                ("Thumb::Image::Height", "480".into()),
            ] {
                encoder.add_text_chunk(key.into(), value).unwrap();
            }
            if let Some(length) = length {
                encoder
                    .add_text_chunk("Thumb::Movie::Length".into(), length.into())
                    .unwrap();
            }
            encoder
                .write_header()
                .unwrap()
                .write_image_data(&[0, 0, 0])
                .unwrap();
        }
        let got = read(&root, &source, mtime);
        std::fs::remove_dir_all(root).unwrap();
        assert_eq!(
            got,
            Some(MediaFacts {
                size: Some((640, 480)),
                length_ms: Some(999_000)
            })
        );
    }

    #[test]
    fn length_in_large_and_dimensions_in_normal_are_combined() {
        let root = std::env::temp_dir().join(format!("quack-listing-split-{}", std::process::id()));
        let source = root.join("missing.mp4");
        let mtime = std::time::UNIX_EPOCH + std::time::Duration::from_secs(123);
        for (size, fields) in [
            (ThumbSize::XLarge, vec![]),
            (ThumbSize::Large, vec![("Thumb::Movie::Length", "42")]),
            (ThumbSize::Normal, vec![("Thumb::Image::Width", "800"), ("Thumb::Image::Height", "600"), ("Thumb::Movie::Length", "99")]),
        ] {
            let path = cache_path(&root, &source, size);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            let mut encoder = png::Encoder::new(std::fs::File::create(path).unwrap(), 1, 1);
            encoder.set_color(png::ColorType::Rgb);
            encoder.add_text_chunk("Thumb::URI".into(), file_uri(&source)).unwrap();
            encoder.add_text_chunk("Thumb::MTime".into(), "123".into()).unwrap();
            for (key, value) in fields {
                encoder.add_text_chunk(key.into(), value.into()).unwrap();
            }
            encoder.write_header().unwrap().write_image_data(&[0, 0, 0]).unwrap();
        }
        let got = read(&root, &source, mtime);
        std::fs::remove_dir_all(root).unwrap();
        assert_eq!(got, Some(MediaFacts { size: Some((800, 600)), length_ms: Some(42_000) }));
    }

}
