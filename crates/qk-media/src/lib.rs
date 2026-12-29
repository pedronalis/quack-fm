//! Video and audio preview through GStreamer.
//!
//! Playback runs entirely off the UI thread: GStreamer pushes frames into an
//! `appsink`, a worker copies the latest frame into shared state, and the UI polls
//! that state once per frame. Nothing here blocks the event loop.

#[macro_use]
extern crate qk_core;

pub mod audio;
pub mod comic;
pub mod details;
pub mod epub;
pub mod sandbox;
pub mod thumb;
pub mod listing_facts;
mod thumbnail_metadata;

pub use audio::{AudioOverview, audio_overview};

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use gstreamer as gst;
use gstreamer::prelude::*;
use gstreamer_app::AppSink;
use gstreamer_video::VideoInfo;

#[derive(Clone)]
pub struct MediaState {
    pub frame: Arc<Mutex<Option<Arc<egui::ColorImage>>>>,
    pub duration_ms: Arc<Mutex<Option<u64>>>,
    pub position_ms: Arc<Mutex<u64>>,
    pub playing: Arc<AtomicBool>,
    pub ended: Arc<AtomicBool>,
    pub error: Arc<Mutex<Option<String>>>,
    pub is_video: Arc<AtomicBool>,
}

impl Default for MediaState {
    fn default() -> Self {
        Self {
            frame: Arc::new(Mutex::new(None)),
            duration_ms: Arc::new(Mutex::new(None)),
            position_ms: Arc::new(Mutex::new(0)),
            playing: Arc::new(AtomicBool::new(true)),
            ended: Arc::new(AtomicBool::new(false)),
            error: Arc::new(Mutex::new(None)),
            is_video: Arc::new(AtomicBool::new(false)),
        }
    }
}

/// Owns the pipeline. Dropping it tears playback down.
pub struct Media {
    state: MediaState,
    commands: std::sync::mpsc::Sender<Control>,
    bus: gst::Bus,
    volume: Option<gst::Element>,
    /// The bus worker owns the pipeline, including its final state transition.
    handle: Option<std::thread::JoinHandle<()>>,
    stop: Arc<AtomicBool>,
}

enum Control {
    PlayPause,
    SeekRelative(i64),
    SeekTo(u64),
    Restart,
    Rate(f64),
}

impl Media {
    pub fn state(&self) -> &MediaState {
        &self.state
    }

    pub fn play_pause(&self) {
        self.send(Control::PlayPause);
    }

    pub fn seek_relative(&self, delta_ms: i64) {
        self.send(Control::SeekRelative(delta_ms));
    }

    /// Absolute seek, used by clicking the progress track.
    pub fn seek_to(&self, position_ms: u64) {
        self.send(Control::SeekTo(position_ms));
    }

    pub fn restart(&self) {
        self.send(Control::Restart);
    }

    /// Plays faster or slower (1.0 is normal), keeping the pitch. Asked before
    /// the file has loaded, it applies as soon as it can.
    pub fn set_rate(&self, rate: f64) {
        if !rate.is_finite() || rate <= 0.0 {
            return;
        }
        self.send(Control::Rate(rate));
    }

    /// Sets linear playback volume (`0.0..=1.0`) without waiting on the pipeline.
    pub fn set_volume(&self, level: f64) {
        if let Some(volume) = &self.volume {
            volume.set_property("volume", level.clamp(0.0, 1.0));
        }
    }

    /// Silences or restores the sound at once: like the mute on drop, it only
    /// sets a scalar and never waits on the pipeline.
    pub fn set_muted(&self, muted: bool) {
        if let Some(volume) = &self.volume {
            volume.set_property("mute", muted);
        }
    }

    fn send(&self, control: Control) {
        let _ = self.commands.send(control);
        self.wake_bus();
    }

    fn wake_bus(&self) {
        let _ = self.bus.post(gst::message::Application::new(gst::Structure::new_empty("quack-control")));
    }
}

impl Drop for Media {
    fn drop(&mut self) {
        // The volume setter only updates a scalar; state transitions can wait
        // for streaming threads. Silence the old player before returning.
        if let Some(volume) = &self.volume {
            volume.set_property("mute", true);
        }
        self.stop.store(true, Ordering::Relaxed);
        self.wake_bus();
        if let Some(handle) = self.handle.take() {
            teardowns().track(handle);
        }
    }
}

#[derive(Default)]
struct Teardowns(Mutex<Vec<std::thread::JoinHandle<()>>>);

impl Teardowns {
    fn spawn(&self, work: impl FnOnce() + Send + 'static) {
        // Publish the builder under the same lock wait() reads, before it can
        // observe an empty registry. It may hand its teardown to another worker.
        let mut pending = self.0.lock().unwrap_or_else(|e| e.into_inner());
        pending.retain(|handle| !handle.is_finished());
        pending.push(std::thread::spawn(work));
    }

    fn track(&self, handle: std::thread::JoinHandle<()>) {
        let mut pending = self.0.lock().unwrap_or_else(|e| e.into_inner());
        // Dropping a finished handle releases it without a helper thread.
        pending.retain(|handle| !handle.is_finished());
        pending.push(handle);
    }

    fn wait(&self, timeout: std::time::Duration) -> bool {
        let deadline = std::time::Instant::now() + timeout;
        loop {
            let mut pending = self.0.lock().unwrap_or_else(|e| e.into_inner());
            let mut index = 0;
            while index < pending.len() {
                if pending[index].is_finished() {
                    let _ = pending.swap_remove(index).join();
                } else {
                    index += 1;
                }
            }
            if pending.is_empty() { return true; }
            drop(pending);
            let remaining = deadline.saturating_duration_since(std::time::Instant::now());
            if remaining.is_zero() { return false; }
            std::thread::sleep(remaining.min(std::time::Duration::from_millis(1)));
        }
    }
}

fn teardowns() -> &'static Teardowns {
    static PENDING: std::sync::OnceLock<Teardowns> = std::sync::OnceLock::new();
    PENDING.get_or_init(Teardowns::default)
}

/// After the app has dropped its players and receivers, wait for builders and
/// their teardown workers to finish Null, under one shared deadline.
/// Returns false when the shared shutdown deadline expires. Never call in a frame.
pub fn wait_for_teardowns(timeout: std::time::Duration) -> bool {
    teardowns().wait(timeout)
}

/// Build playback off the UI thread, waking the consumer when the answer is ready.
pub fn open_async(path: std::path::PathBuf, is_video: bool, muted: bool, volume: f64, rate: f64, wake: impl Fn() + Send + Sync + 'static) -> std::sync::mpsc::Receiver<Result<Media, String>> {
    let wake = Arc::new(wake);
    let playback_wake = wake.clone();
    spawn_builder(
        move || {
            // Test hook: a slow player, to change sound or speed while it loads.
            if cfg!(any(test, feature = "test-hooks")) && std::env::var_os("QUACK_DEBUG_MEDIA_SLOW").is_some() {
                std::thread::sleep(std::time::Duration::from_secs(2));
            }
            let media = open(&path, is_video, muted, volume, move || playback_wake())?;
            if rate != 1.0 && rate.is_finite() && rate > 0.0 {
                media.set_rate(rate);
            }
            Ok(media)
        },
        move || wake(),
    )
}

fn spawn_builder(build: impl FnOnce() -> Result<Media, String> + Send + 'static, wake: impl FnOnce() + Send + 'static) -> std::sync::mpsc::Receiver<Result<Media, String>> {
    let (tx, rx) = std::sync::mpsc::channel();
    teardowns().spawn(move || {
        let _ = tx.send(build());
        wake();
    });
    rx
}

/// Own the pipeline before Playing so every failure and worker exit sets Null.
struct PipelineGuard(gst::Pipeline);

impl Drop for PipelineGuard {
    fn drop(&mut self) {
        let _ = self.0.set_state(gst::State::Null);
    }
}

fn rgba_frame(size: [usize; 2], stride: usize, data: &[u8], pool: &mut Vec<Arc<egui::ColorImage>>) -> Option<Arc<egui::ColorImage>> {
    let row_bytes = size[0].checked_mul(4)?;
    let required = stride.checked_mul(size[1].checked_sub(1)?)?.checked_add(row_bytes)?;
    if row_bytes == 0 || stride < row_bytes || data.len() < required { return None; }

    let index = pool.iter().position(|image| Arc::strong_count(image) == 1);
    let index = index.unwrap_or_else(|| {
        if pool.len() == 3 { pool.remove(0); }
        pool.push(Arc::new(egui::ColorImage::new([0, 0], Vec::with_capacity(size[0] * size[1]))));
        pool.len() - 1
    });
    let image = Arc::get_mut(&mut pool[index]).expect("unshared frame buffer");
    image.size = size;
    image.source_size = egui::vec2(size[0] as f32, size[1] as f32);
    image.pixels.clear();
    for y in 0..size[1] {
        let row = &data[y * stride..y * stride + row_bytes];
        image.pixels.extend(row.as_chunks::<4>().0.iter().map(|p| {
            if p[3] == 255 {
                egui::Color32::from_rgba_premultiplied(p[0], p[1], p[2], 255)
            } else {
                egui::Color32::from_rgba_unmultiplied(p[0], p[1], p[2], p[3])
            }
        }));
    }
    Some(pool[index].clone())
}

/// Warms fontconfig/resvg fonts on a background thread.
pub fn warm_up_fonts() {
    thumb::warm_up_fonts();
}

/// GStreamer's init is process-wide and is not safe to call while the UI thread
/// holds egui's frame lock. [`open`] calls it on its own thread instead.
/// Warms GStreamer up. Call this from a background thread at startup: the first
/// `gst::init()` scans plugin registries and must not run while a frame is drawn.
pub fn warm_up() -> bool {
    use std::sync::OnceLock;

    // Files whose streams are somewhere else: a "video" that is really a
    // playlist would have the app fetch any address it names.
    const ELSEWHERE: [&str; 7] = ["hlsdemux", "hlsdemux2", "dashdemux", "dashdemux2", "mssdemux", "mssdemux2", "gesdemux"];
    static GST_OK: OnceLock<bool> = OnceLock::new();
    *GST_OK.get_or_init(|| {
        let ok = gst::init().is_ok();
        for demuxer in ELSEWHERE.iter().filter(|_| ok).filter_map(|name| gst::ElementFactory::find(name)) {
            demuxer.set_rank(gst::Rank::NONE);
        }
        ok
    })
}

pub fn is_available() -> bool {
    warm_up()
}

/// Builds a pipeline for `path` and starts it. Video goes through `appsink`
/// and its sound, when it has one, through the audio sink; audio-only files
/// still play (there is no meter to draw).
pub fn open(path: &std::path::Path, is_video: bool, muted: bool, volume: f64, wake: impl Fn() + Send + Sync + 'static) -> Result<Media, String> {
    let audio_sink = if cfg!(any(test, feature = "test-hooks")) && std::env::var_os("QUACK_AUDIO_FAKE").is_some() {
        "fakesink"
    } else {
        "autoaudiosink"
    };
    open_into(path, is_video, muted, volume, audio_sink, wake)
}

#[cfg(any(test, feature = "test-hooks"))]
fn debug_media_path(name: &str) -> std::path::PathBuf {
    let dir = std::env::var_os("QUACK_DEBUG_OUTPUT_DIR")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| std::path::PathBuf::from("/tmp"));
    dir.join(format!("{name}-{}.txt", std::process::id()))
}

fn open_into(path: &std::path::Path, is_video: bool, muted: bool, volume_level: f64, audio_sink: &str, wake: impl Fn() + Send + Sync + 'static) -> Result<Media, String> {
    // Cheap after the first call. Never run from the UI thread while a frame is open.
    if !is_available() {
        return Err(tr!("GStreamer could not start", "GStreamer não pôde ser inicializado").to_string());
    }
    #[cfg(any(test, feature = "test-hooks"))]
    if std::env::var_os("QUACK_DEBUG_VIEWPORT").is_some() {
        let _ = std::fs::remove_file(debug_media_path("quack-media-frame"));
        let _ = std::fs::write(debug_media_path("quack-media"), "open() started\n");
    }

    let uri = thumb::file_uri(path);

    let state = MediaState::default();
    state.is_video.store(is_video, Ordering::Relaxed);

    let pipeline = if is_video {
        let pipeline = gst::Pipeline::new();
        let source = gst::ElementFactory::make("uridecodebin")
            .name("src")
            .build()
            .map_err(|err| err.to_string())?;
        pipeline.add(&source).map_err(|err| err.to_string())?;
        pipeline
    } else {
        let description = format!(
            "uridecodebin name=src ! {} ! volume name=audio_volume ! {audio_sink} sync=true",
            tempo()
        );
        gst::parse::launch(&description)
            .map_err(|err| err.to_string())?
            .downcast::<gst::Pipeline>()
            .map_err(|_| tr!("unexpected pipeline", "pipeline inesperado").to_string())?
    };

    let source = pipeline
        .by_name("src")
        .ok_or_else(|| tr!("the src element is missing", "elemento src ausente").to_string())?;
    source.set_property("uri", &uri);
    let wake: Arc<dyn Fn() + Send + Sync> = Arc::new(wake);
    let mut still: Option<Still> = None;
    let mut sound = None;

    if is_video {
        sound = Some(link_sound(&pipeline, &source, audio_sink)?);
        let video_branch = gst::parse::bin_from_description(
            "queue ! videoconvert n-threads=0 ! video/x-raw,format=RGBA ! \
             appsink name=sink max-buffers=2 drop=true sync=true",
            true,
        )
        .map_err(|err| err.to_string())?;
        let sink = video_branch
            .by_name("sink")
            .and_then(|element| element.downcast::<AppSink>().ok())
            .ok_or_else(|| tr!("the appsink is missing", "appsink ausente").to_string())?;
        let pipeline_for_video = pipeline.downgrade();
        let branch_for_video = video_branch.clone();
        source.connect_pad_added(move |_, pad| {
            let caps = pad.current_caps().unwrap_or_else(|| pad.query_caps(None));
            let is_vid = caps.structure(0).is_some_and(|s| s.name().starts_with("video/"));
            let Some(pipeline) = pipeline_for_video.upgrade() else { return };
            if !is_vid || pipeline.add(&branch_for_video).is_err() {
                return;
            }
            let linked = branch_for_video.static_pad("sink").is_some_and(|input| pad.link(&input).is_ok());
            if !linked {
                let _ = branch_for_video.set_state(gst::State::Null);
                let _ = pipeline.remove(&branch_for_video);
                return;
            }
            let _ = branch_for_video.sync_state_with_parent();
        });

        let frame_slot = state.frame.clone();
        let wake = wake.clone();
        let debug_frames = cfg!(any(test, feature = "test-hooks")) && std::env::var_os("QUACK_DEBUG_VIEWPORT").is_some();
        // Keep a small pool: texture deltas may retain a frame until rendering
        // completes. Only a uniquely owned buffer can be filled again.
        let buffers = Mutex::new(Vec::<Arc<egui::ColorImage>>::new());
        let video_info = Mutex::new(None::<(gst::Caps, VideoInfo)>);

        let on_frame = Arc::new(move |sample: gst::Sample| -> Result<gst::FlowSuccess, gst::FlowError> {
                    let Some(caps) = sample.caps() else { return Ok(gst::FlowSuccess::Ok) };
                    let Some(buffer) = sample.buffer() else { return Ok(gst::FlowSuccess::Ok) };

                    let mut cached = video_info.lock().unwrap_or_else(|e| e.into_inner());
                    if cached.as_ref().is_none_or(|(previous, _)| previous.as_ref() != caps) {
                        let Ok(info) = VideoInfo::from_caps(caps) else { return Ok(gst::FlowSuccess::Ok) };
                        *cached = Some((caps.to_owned(), info));
                    }
                    let info = &cached.as_ref().expect("valid video caps").1;
                    let Ok(mapped) = buffer.map_readable() else { return Ok(gst::FlowSuccess::Ok) };

                    let data = mapped.as_slice();
                    let size = [info.width() as usize, info.height() as usize];
                    let Ok(stride) = usize::try_from(info.stride()[0]) else { return Ok(gst::FlowSuccess::Ok) };
                    drop(cached);
                    let mut pool = buffers.lock().unwrap_or_else(|e| e.into_inner());
                    let first_frame = pool.is_empty();
                    let Some(image) = rgba_frame(size, stride, data, &mut pool) else { return Ok(gst::FlowSuccess::Ok) };
                    *frame_slot.lock().unwrap_or_else(|e| e.into_inner()) = Some(image);
                    drop(pool);
                    #[cfg(any(test, feature = "test-hooks"))]
                    if debug_frames && first_frame {
                        let _ = std::fs::write(debug_media_path("quack-media-frame"), "ready\n");
                    }
                    #[cfg(not(any(test, feature = "test-hooks")))]
                    let _ = (debug_frames, first_frame);
                    wake();
                    Ok(gst::FlowSuccess::Ok)
        });
        let sink_for_still = sink.clone();
        let on_still = on_frame.clone();
        // A paused seek only prerolls, and `new_sample` never sees that
        // frame: the probe hands it over once the seek settles.
        still = Some(Box::new(move || {
            if let Some(sample) = sink_for_still.property::<Option<gst::Sample>>("last-sample") {
                let _ = on_still(sample);
            }
        }));
        sink.set_callbacks(
            gstreamer_app::AppSinkCallbacks::builder()
                .new_sample(move |appsink| match appsink.pull_sample() {
                    Ok(sample) => on_frame(sample),
                    Err(_) => Ok(gst::FlowSuccess::Ok),
                })
                .build(),
        );
    }

    #[cfg(any(test, feature = "test-hooks"))]
    if std::env::var_os("QUACK_DEBUG_VIEWPORT").is_some() {
        let _ = std::fs::write(debug_media_path("quack-media"), "pipeline built\n");
    }
    // Muted & initial volume before Playing: the first sample must not leak out at 100%.
    let sound = sound.or_else(|| pipeline.by_name("audio_volume"));
    if let Some(volume) = &sound {
        volume.set_property("volume", volume_level.clamp(0.0, 1.0));
        volume.set_property("mute", muted);
    }
    start_playback(pipeline, state, wake, still, sound)
}

/// What to tell the user when the system lacks the decoder the file depends on.
/// A video that only lost its sound still plays.
fn missing_decoder(message: &gst::MessageRef, is_video: bool) -> Option<String> {
    let missing = gstreamer_pbutils::MissingPluginMessage::parse(message).ok()?;
    let kind = if is_video { "|decoder-video/" } else { "|decoder-audio/" };
    missing.installer_detail().contains(kind).then(|| {
        let what = missing.description();
        trf!("{what} is not installed", "falta instalar {what}")
    })
}

/// Plays a video's sound through `sink`. The branch joins only when the file
/// has an audio stream: a sink with nothing linked would hold a silent video
/// in preroll forever. Returns the volume, muted on drop even if never joined.
fn link_sound(pipeline: &gst::Pipeline, source: &gst::Element, sink: &str) -> Result<gst::Element, String> {
    let description = format!("queue ! audioconvert ! audioresample ! {} ! volume name=audio_volume ! {sink} sync=true", tempo());
    let branch = gst::parse::bin_from_description(&description, true).map_err(|err| err.to_string())?;
    let volume = branch.by_name("audio_volume").ok_or_else(|| tr!("the volume element is missing", "volume ausente").to_string())?;
    let pipeline = pipeline.downgrade();
    source.connect_pad_added(move |_, pad| {
        let caps = pad.current_caps().unwrap_or_else(|| pad.query_caps(None));
        let is_audio = caps.structure(0).is_some_and(|s| s.name().starts_with("audio/"));
        // Only the first audio track plays; adding fails once the branch has a parent.
        let Some(pipeline) = pipeline.upgrade() else { return };
        if !is_audio || pipeline.add(&branch).is_err() { return; }
        let linked = branch.static_pad("sink").is_some_and(|input| pad.link(&input).is_ok());
        if !linked {
            let _ = branch.set_state(gst::State::Null);
            let _ = pipeline.remove(&branch);
            return;
        }
        let _ = branch.sync_state_with_parent();
    });
    Ok(volume)
}

/// Converts the sound and, where the plugin exists, keeps its pitch when
/// played faster or slower: without `scaletempo` a 2x voice turns shrill.
fn tempo() -> &'static str {
    static TEMPO: std::sync::OnceLock<&'static str> = std::sync::OnceLock::new();
    TEMPO.get_or_init(|| {
        if gst::ElementFactory::find("scaletempo").is_some() {
            "audioconvert ! scaletempo ! audioconvert"
        } else {
            "audioconvert"
        }
    })
}

/// Moves to `target_ms` at `rate`. Every seek carries the rate: a plain
/// seek would drop playback back to normal speed.
fn seek_at(pipeline: &gst::Pipeline, rate: f64, flags: gst::SeekFlags, target_ms: u64) -> bool {
    pipeline
        .seek(rate, flags, gst::SeekType::Set, gst::ClockTime::from_mseconds(target_ms), gst::SeekType::None, gst::ClockTime::NONE)
        .is_ok()
}

/// Lands exactly on `target_ms`, kept inside the file: a key-frame seek
/// would snap to the nearest key frame, seconds away in a sparse video.
/// True when the pipeline took it, and with it `rate`.
fn seek(pipeline: &gst::Pipeline, state: &MediaState, rate: f64, target_ms: u64) -> bool {
    let duration = *state.duration_ms.lock().unwrap_or_else(|e| e.into_inner());
    // Short of the very end: a seek onto it ends the video at once.
    let target = duration.map_or(target_ms, |total| target_ms.min(total.saturating_sub(100)));
    let flags = gst::SeekFlags::FLUSH | gst::SeekFlags::ACCURATE;
    // After the end the pipeline still says Playing: the seek would resume
    // it behind a play button. It waits paused on the new frame instead.
    if state.ended.load(Ordering::Relaxed) {
        let _ = pipeline.set_state(gst::State::Paused);
    }
    if !seek_at(pipeline, rate, flags, target) {
        return false;
    }
    // The probe's next query reports it; until then the bar shows the target.
    *state.position_ms.lock().unwrap_or_else(|e| e.into_inner()) = target;
    state.ended.store(false, Ordering::Relaxed);
    true
}

/// Changes speed where playback is. False when the pipeline cannot seek yet.
fn apply_rate(pipeline: &gst::Pipeline, state: &MediaState, rate: f64) -> bool {
    // After the end there is nothing to speed up; the next restart or seek carries it.
    if state.ended.load(Ordering::Relaxed) {
        return true;
    }
    let Some(position) = pipeline.query_position::<gst::ClockTime>() else { return false };
    seek_at(pipeline, rate, gst::SeekFlags::FLUSH | gst::SeekFlags::ACCURATE, position.mseconds())
}

/// Draws the frame a paused pipeline holds.
type Still = Box<dyn Fn() + Send>;

fn start_playback(
    pipeline: gst::Pipeline,
    state: MediaState,
    wake: Arc<dyn Fn() + Send + Sync>,
    still: Option<Still>,
    sound: Option<gst::Element>,
) -> Result<Media, String> {
    let guard = PipelineGuard(pipeline);
    let pipeline = &guard.0;
    // A video's sound branch joins after Playing, so its name is not there yet.
    let volume = sound.or_else(|| pipeline.by_name("audio_volume"));
    pipeline.set_state(gst::State::Playing).map_err(|err| format!("{err:?}"))?;

    // A background probe keeps duration/position/error fresh without touching the UI thread.
    let bus = pipeline.bus().ok_or_else(|| tr!("the pipeline has no bus", "pipeline sem bus").to_string())?;
    let probe_state = state.clone();
    let stop = Arc::new(AtomicBool::new(false));
    let stopping = stop.clone();
    let (commands, controls) = std::sync::mpsc::channel();
    let probe_bus = bus.clone();
    let handle = std::thread::spawn(move || {
        let owned_pipeline = guard;
        let pipeline = &owned_pipeline.0;
        // The speed asked for, and whether the pipeline took it: before the
        // first preroll a seek fails, so it is tried again once that settles.
        let mut rate = 1.0;
        let mut rate_pending = false;
        while !stopping.load(Ordering::Relaxed) {
            let mut pending_seek_to: Option<u64> = None;
            let mut run_control = |control: Control| match control {
                Control::PlayPause => {
                    if probe_state.ended.load(Ordering::Relaxed) {
                        if seek_at(pipeline, rate, gst::SeekFlags::FLUSH, 0) {
                            rate_pending = false;
                            probe_state.ended.store(false, Ordering::Relaxed);
                            let _ = pipeline.set_state(gst::State::Playing);
                            probe_state.playing.store(true, Ordering::Relaxed);
                        }
                    } else {
                        let playing = !probe_state.playing.load(Ordering::Relaxed);
                        if pipeline.set_state(if playing { gst::State::Playing } else { gst::State::Paused }).is_ok() {
                            probe_state.playing.store(playing, Ordering::Relaxed);
                        }
                    }
                }
                Control::SeekRelative(delta) => {
                    let current = *probe_state.position_ms.lock().unwrap_or_else(|e| e.into_inner());
                    // A seek that lands carries the rate: no second seek for it.
                    rate_pending &= !seek(pipeline, &probe_state, rate, current.saturating_add_signed(delta));
                }
                Control::SeekTo(target) => {
                    pending_seek_to = Some(target);
                }
                Control::Rate(next) => {
                    if next.is_finite() && next > 0.0 {
                        rate = next;
                        rate_pending = !apply_rate(pipeline, &probe_state, rate);
                    }
                }
                Control::Restart => {
                    if seek_at(pipeline, rate, gst::SeekFlags::FLUSH, 0) {
                        rate_pending = false;
                        probe_state.ended.store(false, Ordering::Relaxed);
                        let _ = pipeline.set_state(gst::State::Playing);
                        probe_state.playing.store(true, Ordering::Relaxed);
                    }
                }
            };
            let mut saw_control = false;
            for control in controls.try_iter() {
                saw_control = true;
                run_control(control);
            }
            if let Some(target) = pending_seek_to {
                rate_pending &= !seek(pipeline, &probe_state, rate, target);
            }
            if saw_control {
                wake();
            }
            let mut changed = false;
            if let Some(message) = probe_bus.timed_pop(gst::ClockTime::from_mseconds(250)) {
                use gst::MessageView;
                match message.view() {
                    MessageView::Eos(..) => {
                        probe_state.ended.store(true, Ordering::Relaxed);
                        probe_state.playing.store(false, Ordering::Relaxed);
                        changed = true;
                    }
                    MessageView::Error(err) => {
                        let text = format!("{}: {}", err.error(), err.debug().unwrap_or_default());
                        // The missing decoder already said it in plain words.
                        probe_state.error.lock().unwrap_or_else(|e| e.into_inner()).get_or_insert(text);
                        probe_state.playing.store(false, Ordering::Relaxed);
                        changed = true;
                    }
                    // Not an Error for GStreamer: a video goes on with its sound alone.
                    MessageView::Element(..) => {
                        if let Some(text) = missing_decoder(&message, probe_state.is_video.load(Ordering::Relaxed)) {
                            *probe_state.error.lock().unwrap_or_else(|e| e.into_inner()) = Some(text);
                            let _ = pipeline.set_state(gst::State::Paused);
                            probe_state.playing.store(false, Ordering::Relaxed);
                            changed = true;
                        }
                    }
                    MessageView::StateChanged(..) if message.src().is_some_and(|src| src == pipeline.upcast_ref::<gst::Object>()) => {
                        // The accepted control already records the target.
                        // Older/intermediate bus states must not reverse a
                        // newer pause/resume command while transitions drain.
                        changed = true;
                    }
                    MessageView::AsyncDone(..) => {
                        if rate_pending {
                            rate_pending = !apply_rate(pipeline, &probe_state, rate);
                        }
                        if !probe_state.playing.load(Ordering::Relaxed) {
                            if let Some(still) = &still {
                                still();
                            }
                        }
                        changed = true;
                    }
                    MessageView::DurationChanged(..) => changed = true,
                    _ => {}
                }
            }
            // Queries are worker-only. A stopped clock does not wake the UI.
            if let Some(duration) = pipeline.query_duration::<gst::ClockTime>() {
                let value = (duration.mseconds() > 0).then_some(duration.mseconds());
                let mut slot = probe_state.duration_ms.lock().unwrap_or_else(|e| e.into_inner());
                changed |= *slot != value;
                *slot = value;
            }
            if let Some(position) = pipeline.query_position::<gst::ClockTime>() {
                let mut slot = probe_state.position_ms.lock().unwrap_or_else(|e| e.into_inner());
                changed |= *slot != position.mseconds();
                *slot = position.mseconds();
            }
            if changed { wake(); }
            // Keep the bus alive after EOS, so restarting remains observable.
        }
    });

    #[cfg(any(test, feature = "test-hooks"))]
    if std::env::var_os("QUACK_DEBUG_VIEWPORT").is_some() {
        let _ = std::fs::write(debug_media_path("quack-media"), "playing ok\n");
    }
    Ok(Media {
        state,
        commands,
        volume,
        bus,
        handle: Some(handle),
        stop,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_missing_decoder_is_named_only_when_the_file_depends_on_it() {
        gst::init().unwrap();
        let source = gst::ElementFactory::make("fakesrc").build().unwrap();
        let missing = |caps: &str| {
            let caps: gst::Caps = caps.parse().unwrap();
            gstreamer_pbutils::MissingPluginMessage::builder_for_decoder(&caps).src(&source).build()
        };
        let video = missing("video/x-h264, profile=(string)high");
        let text = missing_decoder(&video, true).unwrap();
        assert!(text.contains("H.264") && text.ends_with("is not installed"), "{text}");
        assert_eq!(missing_decoder(&missing("audio/mpeg, mpegversion=(int)4"), true), None);
        assert_eq!(missing_decoder(&gst::message::Eos::new(), true), None);
    }

    #[test]
    fn shutdown_includes_a_builder_before_playing_and_its_failed_delivery() {
        // Isolate the process-wide registry from other media tests.
        const CHILD: &str = "QUACK_TEST_PENDING_BUILDER";
        if std::env::var_os(CHILD).is_none() {
            let output = std::process::Command::new(std::env::current_exe().unwrap())
                .args(["--exact", "tests::shutdown_includes_a_builder_before_playing_and_its_failed_delivery", "--nocapture"])
                .env(CHILD, "1").output().unwrap();
            assert!(output.status.success(), "{}\n{}", String::from_utf8_lossy(&output.stdout), String::from_utf8_lossy(&output.stderr));
            return;
        }
        gst::init().unwrap();
        let pipeline = gst::parse::launch("audiotestsrc ! volume name=audio_volume ! fakesink sync=true").unwrap().downcast::<gst::Pipeline>().unwrap();
        let volume = pipeline.by_name("audio_volume").unwrap();
        let building = pipeline.clone();
        let (entered, started) = std::sync::mpsc::channel();
        let (release, blocked) = std::sync::mpsc::channel();
        let receiver = spawn_builder(move || {
            entered.send(()).unwrap();
            blocked.recv().unwrap();
            start_playback(building, MediaState::default(), Arc::new(|| {}), None, None)
        }, || {});
        drop(receiver); // Closing Quick Look/app while its player is still building.
        started.recv_timeout(std::time::Duration::from_secs(2)).unwrap();
        let start = std::time::Instant::now();
        let finished = wait_for_teardowns(std::time::Duration::from_millis(20));
        release.send(()).unwrap();
        assert!(!finished, "shutdown returned while the builder had not even entered Playing");
        assert!(start.elapsed() < std::time::Duration::from_millis(500));
        assert!(wait_for_teardowns(std::time::Duration::from_millis(500)));
        assert!(volume.property::<bool>("mute"));
        assert_eq!(pipeline.current_state(), gst::State::Null);
        assert_eq!(pipeline.pending_state(), gst::State::VoidPending);
    }

    #[test]
    fn straight_alpha_is_converted_on_new_and_reused_frames() {
        let bytes = [200, 100, 50, 128, 10, 20, 30, 255];
        let expected = egui::ColorImage::from_rgba_unmultiplied([2, 1], &bytes);
        let mut pool = Vec::new();
        for _ in 0..2 {
            let frame = rgba_frame([2, 1], 8, &bytes, &mut pool).unwrap();
            assert_eq!(*frame, expected);
        }
        assert_eq!(pool.len(), 1, "the second conversion must reuse the buffer");
    }

    #[test]
    fn final_rgba_row_needs_no_trailing_padding() {
        let mut pool = Vec::new();
        let packed = [10, 20, 30, 255, 40, 50, 60, 255];
        let bytes = [10, 20, 30, 255, 0, 0, 0, 0, 40, 50, 60, 255];
        for _ in 0..2 {
            let frame = rgba_frame([1, 2], 8, &bytes, &mut pool).expect("only inter-row padding is required");
            assert_eq!(*frame, egui::ColorImage::from_rgba_unmultiplied([1, 2], &packed));
        }
        assert!(rgba_frame([1, 2], 8, &bytes[..11], &mut pool).is_none());
    }

    #[test]
    fn shutdown_waits_for_the_worker_to_finish_null() {
        gst::init().unwrap();
        let pipeline = gst::parse::launch("audiotestsrc ! volume name=audio_volume ! fakesink sync=true").unwrap().downcast::<gst::Pipeline>().unwrap();
        let mut media = start_playback(pipeline.clone(), MediaState::default(), Arc::new(|| {}), None, None).unwrap();
        let pending = Teardowns::default();
        pending.track(media.handle.take().unwrap());
        drop(media);
        assert!(pending.wait(std::time::Duration::from_secs(2)));
        assert_eq!(pipeline.current_state(), gst::State::Null);
    }

    #[test]
    fn shutdown_has_one_bounded_deadline_and_can_finish_later() {
        let pending = Teardowns::default();
        let (release, blocked) = std::sync::mpsc::channel();
        pending.track(std::thread::spawn(move || { let _ = blocked.recv(); }));
        let start = std::time::Instant::now();
        assert!(!pending.wait(std::time::Duration::from_millis(20)));
        assert!(start.elapsed() < std::time::Duration::from_millis(500));
        release.send(()).unwrap();
        assert!(pending.wait(std::time::Duration::from_secs(2)));
    }

    #[test]
    fn drop_mutes_previous_audio_before_returning() {
        gst::init().unwrap();
        let pipeline = gst::parse::launch("audiotestsrc ! volume name=audio_volume ! fakesink sync=true").unwrap().downcast::<gst::Pipeline>().unwrap();
        let volume = pipeline.by_name("audio_volume").unwrap();
        let media = start_playback(pipeline, MediaState::default(), Arc::new(|| {}), None, None).unwrap();
        drop(media);
        assert!(volume.property::<bool>("mute"), "the old player must be silent before a new player starts");
    }

    #[test]
    fn missing_bus_returns_pipeline_to_null() {
        gst::init().unwrap();
        let pipeline = gst::parse::launch("audiotestsrc ! fakesink sync=true").unwrap().downcast::<gst::Pipeline>().unwrap();
        pipeline.set_bus(None::<&gst::Bus>);
        let result = start_playback(pipeline.clone(), MediaState::default(), Arc::new(|| {}), None, None);
        let current = pipeline.current_state();
        let pending = pipeline.pending_state();
        let _ = pipeline.set_state(gst::State::Null);
        assert!(result.is_err());
        assert_eq!((current, pending), (gst::State::Null, gst::State::VoidPending));
    }

    fn video_fixture() -> std::path::PathBuf {
        static NEXT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        gst::init().unwrap();
        let path = std::env::temp_dir().join(format!("quack-media-stop-{}-{}.avi", std::process::id(), NEXT.fetch_add(1, Ordering::Relaxed)));
        let pipeline = gst::parse::launch("videotestsrc num-buffers=150 ! video/x-raw,width=64,height=48,framerate=30/1 ! jpegenc ! avimux ! filesink name=file")
            .unwrap().downcast::<gst::Pipeline>().unwrap();
        pipeline.by_name("file").unwrap().set_property("location", &path);
        pipeline.set_state(gst::State::Playing).unwrap();
        let message = pipeline.bus().unwrap().timed_pop_filtered(gst::ClockTime::from_seconds(10), &[gst::MessageType::Eos, gst::MessageType::Error]).unwrap();
        assert!(matches!(message.view(), gst::MessageView::Eos(..)), "{message:?}");
        pipeline.set_state(gst::State::Null).unwrap();
        path
    }

    #[test]
    fn a_video_with_sound_plays_it_and_still_reaches_the_end() {
        gst::init().unwrap();
        let path = std::env::temp_dir().join(format!("quack-media-sound-{}.avi", std::process::id()));
        let fixture = gst::parse::launch("videotestsrc num-buffers=30 ! video/x-raw,width=64,height=48,framerate=30/1 ! jpegenc ! avimux name=mux ! filesink name=file \
             audiotestsrc wave=silence num-buffers=8 samplesperbuffer=1000 ! audio/x-raw,format=S16LE,rate=8000,channels=1 ! mux.")
            .unwrap().downcast::<gst::Pipeline>().unwrap();
        fixture.by_name("file").unwrap().set_property("location", &path);
        fixture.set_state(gst::State::Playing).unwrap();
        let message = fixture.bus().unwrap().timed_pop_filtered(gst::ClockTime::from_seconds(10), &[gst::MessageType::Eos, gst::MessageType::Error]).unwrap();
        assert!(matches!(message.view(), gst::MessageView::Eos(..)), "{message:?}");
        fixture.set_state(gst::State::Null).unwrap();

        let pipeline = gst::parse::launch("uridecodebin name=src ! videoconvert ! fakesink sync=true").unwrap().downcast::<gst::Pipeline>().unwrap();
        let source = pipeline.by_name("src").unwrap();
        source.set_property("uri", thumb::file_uri(&path));
        let volume = link_sound(&pipeline, &source, "fakesink").unwrap();
        let (tx, rx) = std::sync::mpsc::sync_channel(1);
        let mut media = start_playback(pipeline, MediaState::default(), Arc::new(move || { let _ = tx.try_send(()); }), None, Some(volume.clone())).unwrap();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        // End of stream needs every sink: the audio branch must drain too.
        while !media.state.ended.load(Ordering::Relaxed) && media.state.error.lock().unwrap().is_none() {
            let left = deadline.saturating_duration_since(std::time::Instant::now());
            assert!(!left.is_zero(), "the video with sound never ended");
            let _ = rx.recv_timeout(left.min(std::time::Duration::from_millis(300)));
        }
        assert_eq!(*media.state.error.lock().unwrap(), None);
        assert!(volume.parent().is_some(), "the audio track never reached the sound branch");
        let handle = media.handle.take().unwrap();
        drop(media);
        handle.join().unwrap();
        assert!(volume.property::<bool>("mute"));
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn a_player_opened_muted_starts_silent_and_can_be_unmuted() {
        let path = video_fixture();
        let mut media = open(&path, true, true, 1.0, || {}).unwrap();
        let volume = media.volume.clone().expect("a video keeps its volume before any sound joins");
        assert!(volume.property::<bool>("mute"));
        media.set_muted(false);
        assert!(!volume.property::<bool>("mute"));
        let handle = media.handle.take().unwrap();
        drop(media);
        handle.join().unwrap();
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn bus_worker_has_an_owned_stop_handle() {
        let path = video_fixture();
        let mut media = open(&path, true, false, 1.0, || {}).unwrap();
        assert!(media.handle.is_some(), "closing a player must be able to join its bus worker");
        let handle = media.handle.take().unwrap();
        drop(media);
        handle.join().unwrap();
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn drop_never_waits_for_pipeline_teardown() {
        gst::init().unwrap();
        let (release, blocked) = std::sync::mpsc::channel();
        let (commands, _) = std::sync::mpsc::channel();
        let stop = Arc::new(AtomicBool::new(false));
        let media = Media {
            state: MediaState::default(), commands, bus: gst::Bus::new(), volume: None, stop: stop.clone(),
            handle: Some(std::thread::spawn(move || { let _ = blocked.recv(); })),
        };
        let (done, returned) = std::sync::mpsc::channel();
        let caller = std::thread::spawn(move || { drop(media); done.send(()).unwrap(); });
        let result = returned.recv_timeout(std::time::Duration::from_secs(2));
        release.send(()).unwrap();
        caller.join().unwrap();
        assert!(result.is_ok(), "dropping on the caller must return before the pipeline worker can finish");
        assert!(stop.load(Ordering::Relaxed));
    }

    #[test]
    fn frames_pause_eos_and_restart_wake_the_consumer() {
        let path = video_fixture();
        let (tx, rx) = std::sync::mpsc::sync_channel(1);
        let mut media = open(&path, true, false, 1.0, move || { let _ = tx.try_send(()); }).unwrap();
        let wait = |name: &str, condition: &dyn Fn() -> bool| {
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(12);
            while !condition() {
                rx.recv_timeout(deadline.saturating_duration_since(std::time::Instant::now())).unwrap_or_else(|_| panic!("consumer was not woken: {name}; playing={} ended={} error={:?}", media.state.playing.load(Ordering::Relaxed), media.state.ended.load(Ordering::Relaxed), media.state.error.lock().unwrap()));
            }
        };
        wait("first frame", &|| media.state.frame.lock().unwrap().is_some());
        let frame = media.state.frame.lock().unwrap().take().unwrap();
        assert_eq!(frame.size, [64, 48]);
        assert!(frame.pixels.iter().all(|p| p.a() == 255));
        media.play_pause();
        wait("pause", &|| !media.state.playing.load(Ordering::Relaxed));
        media.play_pause();
        wait("resume", &|| media.state.playing.load(Ordering::Relaxed));
        wait("EOS", &|| media.state.ended.load(Ordering::Relaxed));
        media.state.frame.lock().unwrap().take();
        media.restart();
        wait("restart", &|| !media.state.ended.load(Ordering::Relaxed) && media.state.frame.lock().unwrap().is_some());
        let handle = media.handle.take().unwrap();
        drop(media);
        handle.join().unwrap();
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn a_paused_seek_lands_on_its_target_and_shows_that_frame() {
        let path = video_fixture();
        let (tx, rx) = std::sync::mpsc::sync_channel(1);
        let mut media = open(&path, true, false, 1.0, move || { let _ = tx.try_send(()); }).unwrap();
        let wait = |name: &str, condition: &dyn Fn() -> bool| {
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(12);
            while !condition() {
                let left = deadline.saturating_duration_since(std::time::Instant::now());
                if rx.recv_timeout(left.min(std::time::Duration::from_millis(300))).is_err() && left.is_zero() {
                    panic!("{name}: position={}", media.state.position_ms.lock().unwrap());
                }
            }
        };
        wait("duration", &|| media.state.duration_ms.lock().unwrap().is_some());
        media.play_pause();
        wait("pause", &|| !media.state.playing.load(Ordering::Relaxed));
        std::thread::sleep(std::time::Duration::from_millis(300));
        media.state.frame.lock().unwrap().take();
        media.seek_to(2_500);
        let near = |ms: u64| media.state.position_ms.lock().unwrap().abs_diff(ms) < 100;
        wait("paused frame", &|| media.state.frame.lock().unwrap().is_some());
        std::thread::sleep(std::time::Duration::from_millis(600));
        assert!(near(2_500), "position {}", media.state.position_ms.lock().unwrap());
        assert!(!media.state.playing.load(Ordering::Relaxed));
        // Past the end it stops just short of it, still paused.
        media.seek_relative(60_000);
        std::thread::sleep(std::time::Duration::from_millis(600));
        assert!(near(4_900), "position {}", media.state.position_ms.lock().unwrap());
        assert!(!media.state.ended.load(Ordering::Relaxed));
        let handle = media.handle.take().unwrap();
        drop(media);
        handle.join().unwrap();
        std::fs::remove_file(path).unwrap();
    }

    /// Audio advanced per second of wall clock over two seconds, once playing.
    /// Two, because the probe reports the position only every ~250 ms.
    fn speed_over_two_seconds(media: &Media) -> f64 {
        let position = || *media.state.position_ms.lock().unwrap();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while position() < 300 {
            assert!(std::time::Instant::now() < deadline, "the song never started");
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        let (start, at) = (position(), std::time::Instant::now());
        std::thread::sleep(std::time::Duration::from_millis(2000));
        (position() - start) as f64 / at.elapsed().as_millis() as f64
    }

    #[test]
    fn a_song_plays_twice_as_fast_and_keeps_that_speed_across_seeks() {
        gst::init().unwrap();
        let path = std::env::temp_dir().join(format!("quack-media-rate-{}.wav", std::process::id()));
        let fixture = gst::parse::launch("audiotestsrc num-buffers=200 samplesperbuffer=1000 ! audio/x-raw,format=S16LE,rate=10000,channels=1 ! wavenc ! filesink name=file")
            .unwrap().downcast::<gst::Pipeline>().unwrap();
        fixture.by_name("file").unwrap().set_property("location", &path);
        fixture.set_state(gst::State::Playing).unwrap();
        let message = fixture.bus().unwrap().timed_pop_filtered(gst::ClockTime::from_seconds(10), &[gst::MessageType::Eos, gst::MessageType::Error]).unwrap();
        assert!(matches!(message.view(), gst::MessageView::Eos(..)), "{message:?}");
        fixture.set_state(gst::State::Null).unwrap();

        // Asked at once, before the first preroll: it waits and then applies.
        let media = open_into(&path, false, true, 1.0, "fakesink", || {}).unwrap();
        media.set_rate(2.0);
        let fast = speed_over_two_seconds(&media);
        assert!((1.5..2.5).contains(&fast), "2x played at {fast:.2}x");

        media.seek_to(2_000);
        std::thread::sleep(std::time::Duration::from_millis(100));
        let after_seek = speed_over_two_seconds(&media);
        assert!((1.5..2.5).contains(&after_seek), "a seek dropped 2x to {after_seek:.2}x");

        media.set_rate(1.0);
        let normal = speed_over_two_seconds(&media);
        assert!((0.6..1.4).contains(&normal), "1x played at {normal:.2}x");
        drop(media);
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn opens_from_a_worker_thread() {
        use std::time::{Duration, Instant};
        let start = Instant::now();
        let path = video_fixture();
        let (tx, rx) = std::sync::mpsc::channel();
        let file = path.clone();
        std::thread::spawn(move || {
            let r = open(&file, true, false, 1.0, || {});
            let _ = tx.send(r.is_ok());
        });
        let got = rx.recv_timeout(Duration::from_secs(10));
        println!("worker thread: got={got:?} em {:?}", start.elapsed());
        let _ = std::fs::remove_file(path);
        assert!(matches!(got, Ok(true)), "the worker hung or failed: {got:?}");
    }

    #[test]
    fn opens_twice_in_a_row() {
        let path = video_fixture();
        let first = open(&path, true, false, 1.0, || {});
        assert!(first.is_ok(), "{:?}", first.err());
        drop(first);
        let start = std::time::Instant::now();
        let (tx, rx) = std::sync::mpsc::channel();
        let file = path.clone();
        std::thread::spawn(move || {
            let r = open(&file, true, false, 1.0, || {});
            let _ = tx.send(r.is_ok());
        });
        let got = rx.recv_timeout(std::time::Duration::from_secs(10));
        println!("second opening: {got:?} in {:?}", start.elapsed());
        let _ = std::fs::remove_file(path);
        assert!(matches!(got, Ok(true)), "the second opening failed: {got:?}");
    }

    #[test]
    fn opens_a_pipeline_for_a_nonexistent_file_without_hanging() {
        // The file does not exist: the player must report an error, not block.
        let start = std::time::Instant::now();
        let result = open(std::path::Path::new("/tmp/nao-existe-quack.mp4"), true, false, 1.0, || {});
        assert!(start.elapsed() < std::time::Duration::from_secs(8), "open() travou");
        // Either the pipeline is created (error arrives via bus) or open fails.
        let _ = result;
    }

    #[test]
    fn play_pause_after_eos_restarts_and_audio_only_video_container_does_not_stall() {
        let dir = std::env::temp_dir().join(format!("quack-audio-mp4-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let path = dir.join("audio-only.mp4");
        let status = std::process::Command::new("gst-launch-1.0")
            .args([
                "-q",
                "audiotestsrc",
                "num-buffers=12",
                "wave=sine",
                "!",
                "voaacenc",
                "!",
                "mp4mux",
                "!",
                "filesink",
                &format!("location={}", path.display()),
            ])
            .status();
        if !status.is_ok_and(|s| s.success()) {
            let _ = std::fs::remove_dir_all(&dir);
            return;
        }
        let media = open(&path, true, false, 0.2, || {}).unwrap();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while !media.state().ended.load(Ordering::Acquire) {
            assert!(std::time::Instant::now() < deadline, "audio-only mp4 stalled in preroll");
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        media.play_pause();
        let restart_deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while media.state().ended.load(Ordering::Acquire) {
            assert!(std::time::Instant::now() < restart_deadline, "PlayPause after EOS did not restart");
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        drop(media);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
