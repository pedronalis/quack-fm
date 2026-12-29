//! Cheap media metadata for directory listings, independent of thumbnail decoding.
use crate::sandbox::{self, Outcome};
use crate::thumb::{file_uri, source_for, MediaFacts, ThumbSource};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime};

/// The job a worker does for [`photo_sizes`].
pub const WORKER_JOB: &str = "photos";
/// One worker's share: this many files, and as many bytes of paths as
/// always fit in a command line.
const BATCH: usize = 1024;
const BATCH_BYTES: usize = 256 * 1024;
/// How long one share may take, whatever its photos do to the workers.
const BATCH_TIME: Duration = Duration::from_secs(60);

pub fn read(root: &Path, path: &Path, mtime: SystemTime) -> Option<MediaFacts> {
    read_all(root, &[(path, mtime)]).pop().flatten()
}

/// What the thumbnail cache says about each file, and for a picture it
/// doesn't know, the size in the picture's header.
pub fn read_all(root: &Path, files: &[(&Path, SystemTime)]) -> Vec<Option<MediaFacts>> {
    let mut facts: Vec<_> = files.iter().map(|(path, mtime)| cached(root, path, *mtime)).collect();
    let unknown = |i: &usize| facts[*i].size.is_none() && source_for(files[*i].0) == Some(ThumbSource::Image);
    let photos: Vec<usize> = (0..files.len()).filter(unknown).collect();
    let paths: Vec<&Path> = photos.iter().map(|&i| files[i].0).collect();
    for (i, size) in photos.into_iter().zip(photo_sizes(&paths)) {
        facts[i].size = size;
    }
    facts.into_iter().map(|facts| (facts != MediaFacts::default()).then_some(facts)).collect()
}

/// The size in each picture's header, read in confined processes wherever
/// there are any.
fn photo_sizes(paths: &[&Path]) -> Vec<Option<(u32, u32)>> {
    if paths.is_empty() || !sandbox::available() {
        return paths.iter().map(|path| photo_size(path)).collect();
    }
    let mut sizes = Vec::with_capacity(paths.len());
    while sizes.len() < paths.len() {
        let mut bytes = 0;
        let fits = |path: &&&Path| {
            bytes += path.as_os_str().len() + 1;
            bytes <= BATCH_BYTES
        };
        let batch: Vec<&Path> = paths[sizes.len()..].iter().take(BATCH).take_while(fits).copied().collect();
        sizes.extend(batch_sizes(&batch, |left, time| sandbox::run(&[WORKER_JOB.into()], left, time, left.len() * 8, None)));
    }
    sizes
}

/// A worker answers photo by photo: one that kills it loses only its own
/// size, and the next worker goes on from there.
fn batch_sizes(paths: &[&Path], worker: impl Fn(&[&Path], Duration) -> Outcome) -> Vec<Option<(u32, u32)>> {
    let deadline = Instant::now() + BATCH_TIME;
    let mut sizes = Vec::with_capacity(paths.len());
    while sizes.len() < paths.len() {
        let time = deadline.saturating_duration_since(Instant::now()).min(Duration::from_secs(20));
        if time.is_zero() {
            break;
        }
        let (Outcome::Done(answer) | Outcome::Crashed(answer) | Outcome::Stopped(answer)) = worker(&paths[sizes.len()..], time);
        let read = answer.as_chunks().0;
        sizes.extend(read.iter().map(|size| {
            let size = u64::from_le_bytes(*size);
            Some((size as u32, (size >> 32) as u32)).filter(|(w, h)| *w > 0 && *h > 0)
        }));
        if read.is_empty() {
            sizes.push(None);
        }
    }
    sizes.resize(paths.len(), None);
    sizes
}

/// Worker side of [`photo_sizes`]: width and height of each file, 0 when
/// unknown, sent as soon as it is read.
pub fn answer(mut out: sandbox::Answer, files: &[PathBuf]) -> ! {
    out.announce(files.len() * 8);
    for file in files {
        let (w, h) = photo_size(file).unwrap_or_default();
        out.push(&[w.to_le_bytes(), h.to_le_bytes()].concat());
    }
    out.done()
}

fn photo_size(path: &Path) -> Option<(u32, u32)> {
    image::ImageReader::open(path).ok()?.with_guessed_format().ok()?.into_dimensions().ok()
}

fn cached(root: &Path, path: &Path, mtime: SystemTime) -> MediaFacts {
    let mut facts = MediaFacts::default();
    if source_for(path).is_none() {
        return facts;
    }
    let uri = file_uri(path);
    let name = crate::thumbnail_metadata::hashed_name(&uri);
    for size in ["x-large", "large", "normal"] {
        if let Some(found) = crate::thumbnail_metadata::cached_facts(&root.join(size).join(&name), &uri, mtime) {
            facts.size = facts.size.or(found.size);
            facts.length_ms = facts.length_ms.or(found.length_ms);
            if facts.size.is_some() && facts.length_ms.is_some() {
                break;
            }
        }
    }
    facts
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::thumb::{cache_path, file_uri, ThumbSize};

    #[test]
    fn a_photo_that_ends_its_worker_loses_only_its_own_size() {
        let paths = ["0.png", "1.png", "bad.png", "3.png", "4.png"].map(Path::new);
        let worker = |left: &[&Path], _| {
            let read = left.iter().take_while(|path| **path != Path::new("bad.png")).count();
            let answer = [7u32.to_le_bytes(), 3u32.to_le_bytes()].concat().repeat(read);
            if read == left.len() { Outcome::Done(answer) } else { Outcome::Crashed(answer) }
        };
        let size = Some((7, 3));
        assert_eq!(batch_sizes(&paths, worker), [size, size, None, size, size]);
    }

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
