//! Opt-in performance hooks. All file and PNG writes run on one worker.
#[cfg(feature = "test-hooks")]
use std::path::PathBuf;
#[cfg(feature = "test-hooks")]
use std::sync::{mpsc, Arc};
#[cfg(any(test, feature = "test-hooks"))]
use std::time::Duration;
#[cfg(feature = "test-hooks")]
use std::time::Instant;

#[cfg(any(test, feature = "test-hooks"))]
const INITIAL_WINDOW: Duration = Duration::from_secs(2);
#[cfg(any(test, feature = "test-hooks"))]
const FRAME_WINDOW: usize = 600;

#[cfg(any(test, feature = "test-hooks"))]
#[derive(Default)]
struct FrameTimings {
    samples: Vec<f32>,
    seen: u64,
    initial_max: f32,
    initial_done: bool,
}

#[cfg(any(test, feature = "test-hooks"))]
impl FrameTimings {
    fn record(&mut self, ms: f32, elapsed: Duration) -> bool {
        if self.samples.len() == FRAME_WINDOW {
            self.samples.remove(0);
        }
        self.samples.push(ms);
        self.seen += 1;
        let finished_now = !self.initial_done && elapsed >= INITIAL_WINDOW;
        if !self.initial_done {
            self.initial_max = self.initial_max.max(ms);
            self.initial_done = finished_now;
        }
        finished_now || self.seen.is_multiple_of(30)
    }
}

pub struct Hooks {
    #[cfg(feature = "test-hooks")]
    timings: Option<FrameTimings>,
    #[cfg(feature = "test-hooks")]
    started: Instant,
    #[cfg(feature = "test-hooks")]
    last_input: Instant,
    #[cfg(feature = "test-hooks")]
    screenshot: Option<PathBuf>,
    #[cfg(feature = "test-hooks")]
    viewport_sent: bool,
    #[cfg(feature = "test-hooks")]
    output_dir: PathBuf,
    #[cfg(feature = "test-hooks")]
    every_frame: bool,
    #[cfg(feature = "test-hooks")]
    writer: Option<mpsc::Sender<Write>>,
    #[cfg(feature = "test-hooks")]
    handle: Option<std::thread::JoinHandle<()>>,
}

#[cfg(feature = "test-hooks")]
enum Write {
    Text(PathBuf, String),
    Screenshot(PathBuf, Arc<egui::ColorImage>),
}

#[cfg(feature = "test-hooks")]
impl Drop for Hooks {
    fn drop(&mut self) {
        self.writer.take();
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

impl Hooks {
    #[cfg(not(feature = "test-hooks"))]
    pub fn from_env() -> Option<Self> {
        None
    }

    #[cfg(feature = "test-hooks")]
    pub fn from_env() -> Option<Self> {
        let timings = std::env::var_os("QUACK_DEBUG_VIEWPORT").map(|_| FrameTimings::default());
        let screenshot = std::env::var_os("QUACK_DEBUG_SCREENSHOT")
            .filter(|s| !s.is_empty())
            .map(PathBuf::from);
        if timings.is_none() && screenshot.is_none() {
            return None;
        }
        let (writer, rx) = mpsc::channel();
        let handle = std::thread::spawn(move || {
            for job in rx {
                let result = match job {
                    Write::Text(path, text) => {
                        std::fs::write(path, text).map_err(|e| e.to_string())
                    }
                    Write::Screenshot(path, image) => {
                        let rgba: Vec<u8> = image
                            .pixels
                            .iter()
                            .flat_map(|p| p.to_srgba_unmultiplied())
                            .collect();
                        image::save_buffer(
                            &path,
                            &rgba,
                            image.width() as u32,
                            image.height() as u32,
                            image::ColorType::Rgba8,
                        )
                        .map_err(|e| e.to_string())
                    }
                };
                if let Err(error) = result {
                    qk_core::to_stderr!("debug hook write failed: {error}");
                }
            }
        });
        Some(Self {
            timings,
            started: Instant::now(),
            last_input: Instant::now(),
            screenshot,
            viewport_sent: false,
            output_dir: std::env::var_os("QUACK_DEBUG_OUTPUT_DIR")
                .map(PathBuf::from)
                .unwrap_or_else(|| PathBuf::from("/tmp")),
            every_frame: std::env::var_os("QUACK_DEBUG_EVERY_FRAME").is_some(),
            writer: Some(writer),
            handle: Some(handle),
        })
    }

    #[cfg(not(feature = "test-hooks"))]
    pub fn after_frame(&mut self, _ctx: &egui::Context, _ms: f32) {}

    #[cfg(feature = "test-hooks")]
    pub fn after_frame(&mut self, ctx: &egui::Context, ms: f32) {
        if let Some(timings) = &mut self.timings {
            let elapsed = self.started.elapsed();
            if timings.record(ms, elapsed) || self.every_frame {
                let mut sorted = timings.samples.clone();
                sorted.sort_by(f32::total_cmp);
                let p95 = sorted[(sorted.len() * 95 / 100).min(sorted.len() - 1)];
                let max = sorted.last().copied().unwrap_or(0.0);
                let slow = sorted.iter().filter(|ms| **ms > 16.0).count();
                let line = format!(
                    "frames={} window={} p95_ms={p95:.2} max_ms={max:.2} over_16ms={slow}\nfirst_frames_max_ms={:.2}\n",
                    timings.seen, sorted.len(), timings.initial_max
                );
                if let Some(writer) = &self.writer {
                    let _ = writer.send(Write::Text(self.output_dir.join("quack-frames.txt"), line));
                }
            }
            if !timings.initial_done {
                // Event-driven apps may draw fewer than 30 frames and then sleep.
                ctx.request_repaint_after(INITIAL_WINDOW.saturating_sub(elapsed));
            }
            if !self.viewport_sent {
                self.viewport_sent = true;
                let content = ctx.content_rect();
                let info = ctx.input(|i| {
                    let vp = i.viewport();
                    (vp.inner_rect, vp.outer_rect, content, i.pixels_per_point())
                });
                let line = format!(
                    "inner={:?}\nouter={:?}\ncontent={:?}\nppp={}\n",
                    info.0, info.1, info.2, info.3
                );
                if let Some(writer) = &self.writer {
                    let _ = writer.send(Write::Text(self.output_dir.join("quack-debug.txt"), line));
                }
            }
        }
        if self.screenshot.is_some() {
            if ctx.input(|i| !i.events.is_empty()) {
                self.last_input = Instant::now();
            }
            let wait = Duration::from_secs(3).saturating_sub(self.last_input.elapsed());
            if wait.is_zero() {
                if let (Some(path), Some(writer)) = (self.screenshot.take(), self.writer.clone()) {
                    // egui 0.37 delivers screenshots through a callback, not Event::Screenshot.
                    ctx.send_viewport_cmd(egui::ViewportCommand::Screenshot(
                        egui::ScreenshotCallback::new(move |image| {
                            let _ = writer.send(Write::Screenshot(path, image));
                        }),
                    ));
                }
            } else {
                ctx.request_repaint_after(wait);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn initial_window_reports_even_with_fewer_than_thirty_frames() {
        let mut frames = FrameTimings::default();
        assert!(!frames.record(1200.0, Duration::from_millis(1200)));
        assert!(frames.record(0.5, INITIAL_WINDOW));
        assert!(frames.initial_done);
        assert_eq!(frames.initial_max, 1200.0);
    }

    #[test]
    fn later_frames_do_not_change_the_initial_maximum() {
        let mut frames = FrameTimings::default();
        frames.record(8.0, Duration::ZERO);
        frames.record(1.0, INITIAL_WINDOW);
        frames.record(200.0, Duration::from_secs(3));
        assert_eq!(frames.initial_max, 8.0);
    }
}
