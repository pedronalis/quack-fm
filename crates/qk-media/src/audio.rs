//! What Quick Look shows of a song before it plays: the shape of its wave, its
//! tags and its cover. Decodes the whole file once, fast and small, off the UI
//! thread.

use std::path::Path;
use std::time::{Duration, Instant};

use gstreamer as gst;
use gstreamer::prelude::*;
use gstreamer_app::AppSink;

use crate::thumb::file_uri;

/// Samples per second the wave is read at: plenty for a hundred bars.
const RATE: u64 = 4_000;
/// Longest a file may take to read; a long one keeps the part read so far.
const LIMIT: Duration = Duration::from_secs(4);

#[derive(Clone, Debug, Default, PartialEq)]
pub struct AudioOverview {
    /// The loudest moment of each slice of the song, from 0 to 1, the loudest
    /// slice at 1.
    pub peaks: Vec<f32>,
    pub duration_ms: Option<u64>,
    pub title: Option<String>,
    pub artist: Option<String>,
    pub album: Option<String>,
    /// Samples per second and bits per sample as stored in the file.
    pub rate: Option<u32>,
    pub bits: Option<u32>,
    /// The picture embedded in the file, still encoded (PNG, JPEG).
    pub cover: Option<Vec<u8>>,
}

/// Reads `path` into `bars` slices; with no bars, only what comes before
/// the first sound (tags, cover, format), which is quick. `None` when
/// GStreamer cannot read it.
pub fn audio_overview(path: &Path, bars: usize) -> Option<AudioOverview> {
    if !crate::warm_up() {
        return None;
    }
    let pipeline = gst::parse::launch(&format!(
        "uridecodebin name=src ! audioconvert name=conv ! audioresample ! \
         audio/x-raw,format=F32LE,channels=1,rate={RATE} ! appsink name=sink max-buffers=8 drop=false sync=false"
    ))
    .ok()?
    .downcast::<gst::Pipeline>()
    .ok()?;
    let guard = crate::PipelineGuard(pipeline);
    read(&guard.0, path, bars)
}

const SEEK_THRESHOLD_MS: u64 = 30_000;
const SEEK_WINDOW_SAMPLES: usize = (RATE / 15) as usize;

fn absorb_samples(sample: &gst::Sample, mut on_val: impl FnMut(f32)) {
    if let Some(buffer) = sample.buffer().and_then(|b| b.map_readable().ok()) {
        for chunk in buffer.as_slice().as_chunks::<4>().0 {
            let v = f32::from_le_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]);
            on_val(if v.is_finite() { v } else { 0.0 });
        }
    }
}

fn drain_bus(bus: &gst::Bus, overview: &mut AudioOverview, failed: &mut bool) {
    for message in bus.iter() {
        match message.view() {
            gst::MessageView::Tag(tag) => take_tags(overview, &tag.tags()),
            gst::MessageView::Error(_) => *failed = true,
            _ => {}
        }
    }
}

fn normalize_peaks(out: &mut [f32]) {
    let loudest = out
        .iter()
        .copied()
        .filter(|v| v.is_finite())
        .fold(0.0f32, f32::max);
    if loudest > 0.0 {
        out.iter_mut().for_each(|p| {
            *p = if p.is_finite() { (*p / loudest).clamp(0.0, 1.0) } else { 0.0 };
        });
    } else {
        out.fill(0.0);
    }
}

fn read(pipeline: &gst::Pipeline, path: &Path, bars: usize) -> Option<AudioOverview> {
    pipeline.by_name("src")?.set_property("uri", file_uri(path));
    let sink = pipeline.by_name("sink")?.downcast::<AppSink>().ok()?;
    let conv = pipeline.by_name("conv")?.static_pad("sink")?;
    let bus = pipeline.bus()?;
    pipeline.set_state(gst::State::Playing).ok()?;

    let mut overview = AudioOverview::default();
    let deadline = Instant::now() + LIMIT;
    let mut failed = false;

    let mut seen_samples: usize = 0;
    let mut out = vec![0.0f32; bars];
    let mut block_peaks: Vec<f32> = Vec::new();
    let mut block_cur: f32 = 0.0;
    let mut block_count: usize = 0;
    let mut know_duration_bars = false;
    let mut seek_done = false;

    while Instant::now() < deadline {
        drain_bus(&bus, &mut overview, &mut failed);
        if failed {
            break;
        }
        let Some(sample) = sink.try_pull_sample(gst::ClockTime::from_mseconds(200)) else {
            if sink.is_eos() {
                break;
            }
            continue;
        };
        if overview.rate.is_none() {
            if let Some(caps) = conv.current_caps() {
                (overview.rate, overview.bits) = stored_format(&caps);
            }
        }
        if overview.duration_ms.is_none() {
            overview.duration_ms = pipeline
                .query_duration::<gst::ClockTime>()
                .map(|d| d.mseconds())
                .filter(|ms| *ms > 0);
        }

        if bars == 0 {
            absorb_samples(&sample, |_| seen_samples += 1);
            break;
        }

        if !seek_done && overview.duration_ms.is_some_and(|ms| ms > SEEK_THRESHOLD_MS) {
            seek_done = true;
            let total_ms = overview.duration_ms.unwrap();
            let total_samples = ((total_ms * RATE / 1_000) as usize).max(1);
            absorb_samples(&sample, |v| {
                let bar = (seen_samples * bars / total_samples).min(bars - 1);
                out[bar] = out[bar].max(v.abs());
                seen_samples += 1;
            });
            let step_ms = (total_ms / bars as u64).max(1);
            let mut seek_supported = true;
            for (bar, slot) in out.iter_mut().enumerate().skip(1) {
                if Instant::now() >= deadline {
                    break;
                }
                let pos = gst::ClockTime::from_mseconds(bar as u64 * step_ms);
                if pipeline
                    .seek_simple(gst::SeekFlags::FLUSH | gst::SeekFlags::KEY_UNIT, pos)
                    .is_err()
                {
                    if bar == 1 {
                        seek_supported = false;
                    }
                    break;
                }
                let mut pulled = 0usize;
                while pulled < SEEK_WINDOW_SAMPLES && Instant::now() < deadline {
                    drain_bus(&bus, &mut overview, &mut failed);
                    if failed {
                        break;
                    }
                    let Some(s) = sink.try_pull_sample(gst::ClockTime::from_mseconds(80)) else {
                        break;
                    };
                    absorb_samples(&s, |v| {
                        *slot = slot.max(v.abs());
                        pulled += 1;
                    });
                }
                if failed {
                    break;
                }
            }
            if seek_supported {
                know_duration_bars = true;
                break;
            }
        }

        if let Some(total_ms) = overview.duration_ms {
            know_duration_bars = true;
            let total_samples = ((total_ms * RATE / 1_000) as usize).max(1);
            // If we collected any unknown-duration blocks earlier, fold them into `out` once.
            if !block_peaks.is_empty() {
                for (idx, p) in block_peaks.drain(..).enumerate() {
                    let s_idx = idx * 400;
                    let bar = (s_idx * bars / total_samples).min(bars - 1);
                    out[bar] = out[bar].max(p);
                }
                if block_count > 0 {
                    let bar = (seen_samples * bars / total_samples).min(bars - 1);
                    out[bar] = out[bar].max(block_cur);
                    block_count = 0;
                    block_cur = 0.0;
                }
            }
            absorb_samples(&sample, |v| {
                let bar = (seen_samples * bars / total_samples).min(bars - 1);
                out[bar] = out[bar].max(v.abs());
                seen_samples += 1;
            });
        } else {
            absorb_samples(&sample, |v| {
                block_cur = block_cur.max(v.abs());
                block_count += 1;
                seen_samples += 1;
                if block_count >= 400 {
                    block_peaks.push(block_cur);
                    block_cur = 0.0;
                    block_count = 0;
                }
            });
        }
    }
    // Tags that came with the last buffers.
    drain_bus(&bus, &mut overview, &mut failed);
    if failed && seen_samples == 0 && !seek_done {
        return None;
    }
    let read_ms = seen_samples as u64 * 1_000 / RATE;
    if overview.duration_ms.is_none() && bars > 0 && read_ms > 0 {
        overview.duration_ms = Some(read_ms);
    }
    if bars > 0 {
        if !know_duration_bars {
            if block_count > 0 {
                block_peaks.push(block_cur);
            }
            out = peaks(&block_peaks, block_peaks.len(), bars);
        } else {
            normalize_peaks(&mut out);
        }
        overview.peaks = out;
    }
    Some(overview)
}

fn take_tags(overview: &mut AudioOverview, tags: &gst::TagList) {
    let text = |value: Option<gst::tags::TagValue<&str>>| {
        value.map(|v| v.get().trim().to_string()).filter(|s| !s.is_empty())
    };
    if overview.title.is_none() {
        overview.title = text(tags.get::<gst::tags::Title>());
    }
    if overview.artist.is_none() {
        overview.artist = text(tags.get::<gst::tags::Artist>());
    }
    if overview.album.is_none() {
        overview.album = text(tags.get::<gst::tags::Album>());
    }
    if overview.cover.is_none() {
        const MAX_COVER_BYTES: usize = 16 * 1024 * 1024;
        let picture = tags.get::<gst::tags::Image>().or_else(|| tags.get::<gst::tags::PreviewImage>());
        overview.cover = picture
            .and_then(|sample| {
                sample.get().buffer().and_then(|b| {
                    if b.size() > MAX_COVER_BYTES {
                        return None;
                    }
                    b.map_readable().ok().map(|m| m.to_vec())
                })
            });
    }
}

/// Rate and bits of what the decoder hands over, which is how the file
/// stores it; floating point samples have no bit count worth showing.
fn stored_format(caps: &gst::CapsRef) -> (Option<u32>, Option<u32>) {
    let Some(s) = caps.structure(0) else { return (None, None) };
    let rate = s.get::<i32>("rate").ok().and_then(|r| u32::try_from(r).ok());
    let bits = s.get::<&str>("format").ok().and_then(format_bits);
    (rate, bits)
}

/// "S16LE" is 16 bits, "S24_32LE" 24, "F32LE" none.
fn format_bits(format: &str) -> Option<u32> {
    let rest = format.strip_prefix('S').or_else(|| format.strip_prefix('U'))?;
    let digits: String = rest.chars().take_while(char::is_ascii_digit).collect();
    digits.parse().ok()
}

/// The loudest sample in each of `bars` equal slices of `total` samples,
/// scaled so the loudest slice is 1.
fn peaks(samples: &[f32], total: usize, bars: usize) -> Vec<f32> {
    let mut out = vec![0.0f32; bars];
    if total == 0 || bars == 0 {
        return out;
    }
    for (i, sample) in samples.iter().enumerate() {
        let bar = (i * bars / total).min(bars - 1);
        let v = if sample.is_finite() { sample.abs() } else { 0.0 };
        out[bar] = out[bar].max(v);
    }
    let loudest = out.iter().copied().fold(0.0f32, f32::max);
    if loudest > 0.0 {
        out.iter_mut().for_each(|p| *p /= loudest);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn peaks_follow_the_loud_parts() {
        let mut samples = vec![0.1f32; 400];
        samples[350] = -0.8;
        let p = peaks(&samples, 400, 4);
        assert_eq!(p, [0.125, 0.125, 0.125, 1.0]);
        // Unread tail stays flat.
        let p = peaks(&samples, 800, 4);
        assert_eq!(p[2..], [0.0, 0.0]);
    }

    #[test]
    fn bits_come_from_the_sample_format() {
        assert_eq!(format_bits("S16LE"), Some(16));
        assert_eq!(format_bits("S24_32LE"), Some(24));
        assert_eq!(format_bits("U8"), Some(8));
        assert_eq!(format_bits("F32LE"), None);
    }

    /// A WAV written by hand: one second of a tone that grows louder.
    fn ramp_wav(path: &Path) {
        let rate = 8_000u32;
        let data: Vec<u8> = (0..rate)
            .flat_map(|i| {
                let t = i as f32 / rate as f32;
                let v = (t * (2.0 * std::f32::consts::PI * 440.0 * t).sin() * 30_000.0) as i16;
                v.to_le_bytes()
            })
            .collect();
        let mut wav = Vec::new();
        wav.extend_from_slice(b"RIFF");
        wav.extend_from_slice(&(36 + data.len() as u32).to_le_bytes());
        wav.extend_from_slice(b"WAVEfmt ");
        wav.extend_from_slice(&16u32.to_le_bytes());
        wav.extend_from_slice(&1u16.to_le_bytes());
        wav.extend_from_slice(&1u16.to_le_bytes());
        wav.extend_from_slice(&rate.to_le_bytes());
        wav.extend_from_slice(&(rate * 2).to_le_bytes());
        wav.extend_from_slice(&2u16.to_le_bytes());
        wav.extend_from_slice(&16u16.to_le_bytes());
        wav.extend_from_slice(b"data");
        wav.extend_from_slice(&(data.len() as u32).to_le_bytes());
        wav.extend_from_slice(&data);
        std::fs::write(path, wav).unwrap();
    }

    #[test]
    fn overview_of_a_wav_has_its_length_format_and_rising_wave() {
        let dir = std::env::temp_dir().join(format!("qk-audio-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("rampa.wav");
        ramp_wav(&file);
        let overview = audio_overview(&file, 10).expect("wav lido");
        assert_eq!(overview.rate, Some(8_000));
        assert_eq!(overview.bits, Some(16));
        let ms = overview.duration_ms.unwrap();
        assert!((950..=1_050).contains(&ms), "{ms}");
        assert_eq!(overview.peaks.len(), 10);
        assert!(overview.peaks[9] > 0.9 && overview.peaks[1] < 0.4, "{:?}", overview.peaks);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn overview_of_a_missing_file_is_none() {
        assert!(audio_overview(Path::new("/tmp/nao-existe-quack.flac"), 10).is_none());
    }

    #[test]
    fn overview_of_long_wav_samples_full_duration_via_seek() {
        let dir = std::env::temp_dir().join(format!("qk-audio-long-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("longo.wav");
        let rate = 8_000u32;
        let secs = 36u32;
        let data: Vec<u8> = (0..rate * secs)
            .flat_map(|i| {
                let t = i as f32 / rate as f32;
                let v = if (33.0..=35.0).contains(&t) {
                    ((2.0 * std::f32::consts::PI * 440.0 * t).sin() * 26_000.0) as i16
                } else {
                    0i16
                };
                v.to_le_bytes()
            })
            .collect();
        let mut wav = Vec::new();
        wav.extend_from_slice(b"RIFF");
        wav.extend_from_slice(&(36 + data.len() as u32).to_le_bytes());
        wav.extend_from_slice(b"WAVEfmt ");
        wav.extend_from_slice(&16u32.to_le_bytes());
        wav.extend_from_slice(&1u16.to_le_bytes());
        wav.extend_from_slice(&1u16.to_le_bytes());
        wav.extend_from_slice(&rate.to_le_bytes());
        wav.extend_from_slice(&(rate * 2).to_le_bytes());
        wav.extend_from_slice(&2u16.to_le_bytes());
        wav.extend_from_slice(&16u16.to_le_bytes());
        wav.extend_from_slice(b"data");
        wav.extend_from_slice(&(data.len() as u32).to_le_bytes());
        wav.extend_from_slice(&data);
        std::fs::write(&file, wav).unwrap();

        let overview = audio_overview(&file, 40).expect("long wav decoded");
        assert!(overview.duration_ms.unwrap() >= 35_000);
        let tail_peak = overview.peaks[34..].iter().copied().fold(0.0f32, f32::max);
        assert!(tail_peak >= 0.8, "expected late peak in final bars: {:?}", overview.peaks);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn normalize_peaks_filters_non_finite_and_clamps() {
        let mut peaks = vec![f32::NAN, f32::INFINITY, f32::NEG_INFINITY, -0.5, 2.0, 4.0];
        normalize_peaks(&mut peaks);
        assert!(peaks.iter().all(|v| v.is_finite() && (0.0..=1.0).contains(v)), "{peaks:?}");
        assert_eq!(peaks, vec![0.0, 0.0, 0.0, 0.0, 0.5, 1.0]);

        let mut all_bad = vec![f32::NAN, f32::INFINITY, 0.0];
        normalize_peaks(&mut all_bad);
        assert_eq!(all_bad, vec![0.0, 0.0, 0.0]);
    }
}
