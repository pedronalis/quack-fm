//! What a video, a song or a photo says about itself, for the pane's
//! sections: tracks, codecs and chapters through GStreamer's Discoverer, a
//! camera's EXIF through `kamadak-exif`. Raw values only; the app words them.
//!
//! Every call blocks (up to its timeout): workers only.

use std::path::Path;
use std::time::Duration;

use gstreamer as gst;
use gstreamer_pbutils as pbutils;
use pbutils::prelude::*;

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Discovered {
    pub duration: Option<Duration>,
    pub video: Vec<VideoTrack>,
    pub audio: Vec<AudioTrack>,
    pub subtitles: Vec<SubtitleTrack>,
    /// Title and start, in order.
    pub chapters: Vec<(String, Duration)>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct VideoTrack {
    pub width: u32,
    pub height: u32,
    /// Frames per second as a fraction; `None` for a still or a variable rate.
    pub fps: Option<(i32, i32)>,
    pub codec: String,
    /// Bits per colour sample, when the stream says.
    pub depth: Option<u32>,
    pub interlaced: bool,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct AudioTrack {
    /// ISO 639 code as tagged: "ja", "jpn", "pt-BR".
    pub language: Option<String>,
    pub codec: String,
    pub channels: u32,
    pub rate: u32,
    pub depth: u32,
    /// Bits per second; 0 when unknown.
    pub bitrate: u32,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct SubtitleTrack {
    pub language: Option<String>,
    pub format: String,
}

/// Tracks and chapters of `path`; `None` when GStreamer cannot read it in
/// `timeout`.
pub fn discover(path: &Path, timeout: Duration) -> Option<Discovered> {
    if !crate::warm_up() {
        return None;
    }
    let discoverer = pbutils::Discoverer::new(gst::ClockTime::from_nseconds(timeout.as_nanos() as u64)).ok()?;
    discover_with(&discoverer, path)
}

/// Reuses a single GStreamer Discoverer across multiple files (e.g. summing a
/// folder's running time).
pub struct MediaDiscoverer(pbutils::Discoverer);

impl MediaDiscoverer {
    pub fn new(timeout: Duration) -> Option<Self> {
        if !crate::warm_up() {
            return None;
        }
        pbutils::Discoverer::new(gst::ClockTime::from_nseconds(timeout.as_nanos() as u64))
            .ok()
            .map(Self)
    }

    pub fn discover(&self, path: &Path) -> Option<Discovered> {
        discover_with(&self.0, path)
    }
}

fn discover_with(discoverer: &pbutils::Discoverer, path: &Path) -> Option<Discovered> {
    let info = discoverer.discover_uri(&crate::thumb::file_uri(path)).ok()?;
    if info.result() != pbutils::DiscovererResult::Ok {
        return None;
    }
    let mut out = Discovered {
        duration: info.duration().map(|d| Duration::from_nanos(d.nseconds())),
        ..Discovered::default()
    };
    for video in info.video_streams() {
        if video.is_image() {
            continue;
        }
        let caps = video.caps();
        let structure = caps.as_ref().and_then(|c| c.structure(0));
        let fps = video.framerate();
        out.video.push(VideoTrack {
            width: video.width(),
            height: video.height(),
            fps: (fps.numer() > 0 && fps.denom() > 0).then(|| (fps.numer(), fps.denom())),
            codec: caps.as_ref().map(codec_name).unwrap_or_default(),
            depth: structure.and_then(|s| s.get::<u32>("bit-depth-luma").ok()),
            interlaced: video.is_interlaced(),
        });
    }
    for audio in info.audio_streams() {
        out.audio.push(AudioTrack {
            language: audio.language().map(|l| l.to_string()),
            codec: audio.caps().as_ref().map(codec_name).unwrap_or_default(),
            channels: audio.channels(),
            rate: audio.sample_rate(),
            depth: audio.depth(),
            bitrate: if audio.bitrate() > 0 { audio.bitrate() } else { audio.max_bitrate() },
        });
    }
    for subtitle in info.subtitle_streams() {
        out.subtitles.push(SubtitleTrack {
            language: subtitle.language().map(|l| l.to_string()),
            format: subtitle.caps().as_ref().map(codec_name).unwrap_or_default(),
        });
    }
    if let Some(toc) = info.toc() {
        collect_chapters(toc.entries().iter(), &mut out.chapters);
    }
    Some(out)
}

/// Chapters with a start, depth first: an edition holds them.
fn collect_chapters<'a>(entries: impl Iterator<Item = &'a gst::TocEntry>, out: &mut Vec<(String, Duration)>) {
    for entry in entries {
        if entry.entry_type() == gst::TocEntryType::Chapter {
            let start = entry.start_stop_times().map(|(start, _)| start.max(0) as u64).unwrap_or(0);
            let title = entry
                .tags()
                .and_then(|tags| tags.get::<gst::tags::Title>().map(|t| t.get().to_string()))
                .unwrap_or_default();
            out.push((title, Duration::from_nanos(start)));
        }
        collect_chapters(entry.sub_entries().iter(), out);
    }
}

/// A short name for a stream's format: "HEVC", "AAC", "ASS".
fn codec_name(caps: &gst::Caps) -> String {
    let Some(s) = caps.structure(0) else { return String::new() };
    let short = match s.name().as_str() {
        "video/x-h265" => "HEVC",
        "video/x-h264" => "H.264",
        "video/x-vp9" => "VP9",
        "video/x-vp8" => "VP8",
        "video/x-av1" => "AV1",
        "video/mpeg" if s.get::<i32>("mpegversion").ok() == Some(4) => "MPEG-4",
        "video/mpeg" if s.get::<i32>("mpegversion").ok() == Some(1) => "MPEG-1",
        "video/mpeg" => "MPEG-2",
        "video/x-theora" => "Theora",
        "audio/mpeg" if s.get::<i32>("mpegversion").ok() == Some(1) => match s.get::<i32>("layer").ok() {
            Some(1) => "MP1",
            Some(2) => "MP2",
            _ => "MP3",
        },
        "audio/mpeg" => "AAC",
        "audio/x-opus" => "Opus",
        "audio/x-vorbis" => "Vorbis",
        "audio/x-flac" => "FLAC",
        "audio/x-ac3" => "AC-3",
        "audio/x-eac3" => "E-AC-3",
        "audio/x-dts" => "DTS",
        "audio/x-true-hd" => "TrueHD",
        "audio/x-alac" => "ALAC",
        "audio/x-wav" | "audio/x-raw" => "PCM",
        "application/x-ssa" | "application/x-ass" => "ASS",
        "application/x-subtitle-vtt" => "WebVTT",
        "text/x-raw" | "application/x-subtitle" => "SRT",
        "subpicture/x-pgs" => "PGS",
        "subpicture/x-dvd" => "VobSub",
        _ => "",
    };
    if short.is_empty() { pbutils::pb_utils_get_codec_description(caps).to_string() } else { short.to_string() }
}

/// A camera's account of a photo.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Photo {
    /// "Apple iPhone 15 Pro".
    pub camera: Option<String>,
    pub lens: Option<String>,
    /// Exposure time in seconds.
    pub exposure: Option<f64>,
    pub f_number: Option<f64>,
    pub iso: Option<u32>,
    /// Focal length in mm, as taken and as on 35 mm film.
    pub focal: Option<f64>,
    pub focal_35: Option<u32>,
    pub flash: Option<bool>,
    /// "2026:04:12 17:42:10", as the camera wrote it.
    pub taken: Option<String>,
    /// Latitude and longitude in degrees, south and west negative.
    pub gps: Option<(f64, f64)>,
}

/// The EXIF of `path` (JPEG, HEIF, TIFF, PNG, WebP and most camera raws);
/// `None` when it has none.
pub fn photo(path: &Path) -> Option<Photo> {
    use exif::{In, Tag, Value};
    let file = std::fs::File::open(path).ok()?;
    let exif = exif::Reader::new().read_from_container(&mut std::io::BufReader::new(file)).ok()?;
    let field = |tag| exif.get_field(tag, In::PRIMARY);
    let text = |tag| {
        field(tag).and_then(|f| match &f.value {
            Value::Ascii(parts) => {
                let joined = parts.iter().map(|p| String::from_utf8_lossy(p).trim().to_string()).collect::<Vec<_>>().join(" ");
                let joined = joined.trim_matches(char::from(0)).trim().to_string();
                (!joined.is_empty()).then_some(joined)
            }
            _ => None,
        })
    };
    let rational = |tag| {
        field(tag).and_then(|f| match &f.value {
            Value::Rational(v) => v.first().filter(|r| r.denom != 0).map(|r| r.to_f64()),
            _ => None,
        })
    };
    let uint = |tag| field(tag).and_then(|f| f.value.get_uint(0));

    let make = text(Tag::Make);
    let model = text(Tag::Model);
    // The model usually repeats the maker: "Canon" + "Canon EOS R6".
    let camera = match (make, model) {
        (Some(make), Some(model)) if model.to_lowercase().starts_with(&make.to_lowercase()) => Some(model),
        (Some(make), Some(model)) => Some(format!("{make} {model}")),
        (one, other) => one.or(other),
    };
    let gps = (|| {
        let degrees = |tag| match &field(tag)?.value {
            Value::Rational(v) if v.len() == 3 && v.iter().all(|r| r.denom != 0) => {
                Some(v[0].to_f64() + v[1].to_f64() / 60.0 + v[2].to_f64() / 3600.0)
            }
            _ => None,
        };
        let lat = degrees(Tag::GPSLatitude)?;
        let lon = degrees(Tag::GPSLongitude)?;
        let south = text(Tag::GPSLatitudeRef).is_some_and(|r| r.starts_with('S'));
        let west = text(Tag::GPSLongitudeRef).is_some_and(|r| r.starts_with('W'));
        Some((if south { -lat } else { lat }, if west { -lon } else { lon }))
    })();
    let out = Photo {
        camera,
        lens: text(Tag::LensModel),
        exposure: rational(Tag::ExposureTime),
        f_number: rational(Tag::FNumber),
        iso: uint(Tag::PhotographicSensitivity),
        focal: rational(Tag::FocalLength),
        focal_35: uint(Tag::FocalLengthIn35mmFilm),
        flash: uint(Tag::Flash).map(|bits| bits & 1 == 1),
        taken: text(Tag::DateTimeOriginal).or_else(|| text(Tag::DateTime)),
        gps,
    };
    (out != Photo::default()).then_some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Ten seconds of video with sound, made by GStreamer itself.
    #[test]
    fn a_made_video_reports_its_tracks() {
        if !crate::warm_up() {
            return;
        }
        let dir = std::env::temp_dir().join(format!("quack-details-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("clip.mkv");
        let line = format!(
            "videotestsrc num-buffers=50 ! video/x-raw,width=320,height=240,framerate=25/1 ! videoconvert ! \
             vp8enc ! mux. audiotestsrc num-buffers=100 ! audioconvert ! vorbisenc ! mux. \
             matroskamux name=mux ! filesink location={}",
            path.display()
        );
        let Ok(pipeline) = gst::parse::launch(&line) else { return };
        let bus = pipeline.bus().unwrap();
        pipeline.set_state(gst::State::Playing).unwrap();
        bus.timed_pop_filtered(gst::ClockTime::from_seconds(20), &[gst::MessageType::Eos, gst::MessageType::Error]);
        pipeline.set_state(gst::State::Null).unwrap();

        let found = discover(&path, Duration::from_secs(5)).expect("discovered");
        std::fs::remove_dir_all(&dir).unwrap();
        assert_eq!(found.video.len(), 1);
        let video = &found.video[0];
        assert_eq!((video.width, video.height, video.codec.as_str()), (320, 240, "VP8"));
        assert_eq!(video.fps, Some((25, 1)));
        assert_eq!(found.audio.len(), 1);
        assert_eq!(found.audio[0].codec, "Vorbis");
        let seconds = found.duration.unwrap().as_secs_f64();
        assert!((1.5..2.5).contains(&seconds), "{seconds}");
    }

    #[test]
    fn a_camera_photo_reads_its_exif() {
        use exif::{Field, In, Rational, Tag, Value};
        let fields = [
            Field { tag: Tag::Make, ifd_num: In::PRIMARY, value: Value::Ascii(vec![b"Canon".to_vec()]) },
            Field { tag: Tag::Model, ifd_num: In::PRIMARY, value: Value::Ascii(vec![b"Canon EOS R6".to_vec()]) },
            Field { tag: Tag::ExposureTime, ifd_num: In::PRIMARY, value: Value::Rational(vec![Rational { num: 1, denom: 250 }]) },
            Field { tag: Tag::FNumber, ifd_num: In::PRIMARY, value: Value::Rational(vec![Rational { num: 178, denom: 100 }]) },
            Field { tag: Tag::PhotographicSensitivity, ifd_num: In::PRIMARY, value: Value::Short(vec![80]) },
            Field { tag: Tag::DateTimeOriginal, ifd_num: In::PRIMARY, value: Value::Ascii(vec![b"2026:04:12 17:42:10".to_vec()]) },
            Field {
                tag: Tag::GPSLatitude,
                ifd_num: In::PRIMARY,
                value: Value::Rational(vec![Rational { num: 35, denom: 1 }, Rational { num: 0, denom: 1 }, Rational { num: 36, denom: 1 }]),
            },
            Field { tag: Tag::GPSLatitudeRef, ifd_num: In::PRIMARY, value: Value::Ascii(vec![b"N".to_vec()]) },
            Field {
                tag: Tag::GPSLongitude,
                ifd_num: In::PRIMARY,
                value: Value::Rational(vec![Rational { num: 135, denom: 1 }, Rational { num: 46, denom: 1 }, Rational { num: 12, denom: 1 }]),
            },
            Field { tag: Tag::GPSLongitudeRef, ifd_num: In::PRIMARY, value: Value::Ascii(vec![b"W".to_vec()]) },
        ];
        let mut writer = exif::experimental::Writer::new();
        for field in &fields {
            writer.push_field(field);
        }
        let mut tiff = std::io::Cursor::new(Vec::new());
        writer.write(&mut tiff, false).unwrap();
        let dir = std::env::temp_dir().join(format!("quack-exif-cam-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("cam.tif");
        std::fs::write(&path, tiff.into_inner()).unwrap();
        let found = photo(&path).expect("exif");
        std::fs::remove_dir_all(&dir).unwrap();
        assert_eq!(found.camera.as_deref(), Some("Canon EOS R6"));
        assert_eq!(found.exposure, Some(1.0 / 250.0));
        assert_eq!(found.f_number, Some(1.78));
        assert_eq!(found.iso, Some(80));
        assert_eq!(found.taken.as_deref(), Some("2026:04:12 17:42:10"));
        let (lat, lon) = found.gps.unwrap();
        assert!((lat - 35.01).abs() < 1e-6 && (lon + 135.77).abs() < 1e-6, "{lat} {lon}");
    }

    #[test]
    fn a_picture_without_exif_has_no_photo() {
        let dir = std::env::temp_dir().join(format!("quack-exif-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("plain.png");
        image::RgbImage::new(4, 4).save(&path).unwrap();
        assert_eq!(photo(&path), None);
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
