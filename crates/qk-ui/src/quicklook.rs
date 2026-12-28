//! Quick Look overlay: pictures, PDF pages, text with line numbers, and
//! GStreamer-backed video with a transport bar. Decoding happens on the preview
//! worker; this module only draws what the [`PreviewCache`] holds.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::sync::mpsc::{self, Receiver};

use egui::{Area, Color32, CornerRadius, Id, Margin, Order, Rect, Stroke, StrokeKind, Ui, Vec2, pos2, vec2};

use qk_core::highlight::{Lang, Tone, highlight_line};
use qk_core::{Entry, EntryKind, format_size, kind_label};

use crate::art;
use crate::deco;
use crate::icons::{Icon, paint};
use crate::preview_cache::{AudioFacts, PreviewBody, PreviewCache};
use crate::theme::Palette;

pub struct QuickLookState {
    entry: Option<Entry>,
    /// PDF page on screen.
    page: u32,
    /// The open PDF's page count, once its first page has loaded; 0 before.
    pages: u32,
    /// Ctrl+wheel travel not yet turned into a page.
    page_wheel: f32,
    /// Fills the window instead of floating with margins.
    full: bool,
    /// True on the frame the overlay was opened: the key that opened it must not
    /// also close it.
    swallow_keys: bool,
    media: Option<qk_media::Media>,
    media_tex: Option<egui::TextureHandle>,
    media_key: Option<PathBuf>,
    /// Playback is built on a worker thread: the UI must never block on it.
    pending: Option<(PathBuf, Receiver<Result<qk_media::Media, String>>)>,
    media_error: Option<(PathBuf, String)>,
    /// Sound off for every video and song until turned back on; closing the
    /// overlay keeps it, so stepping through a folder never startles.
    muted: bool,
    /// Playback volume in `0.0..=1.0`, carried over to the next file.
    volume: f32,
    /// Repeat video/audio when it reaches the end.
    looping: bool,
    /// Prevents repeating `media.restart()` every frame while the worker clears `ended`.
    restart_sent: bool,
    /// Index into [`SPEEDS`]: like the mute, it carries over to the next file.
    speed: usize,
    /// The sound, speed and volume the player being built was asked for; a change
    /// before it opens is applied when it arrives.
    opened_with: (bool, usize, f32),
    /// A Markdown file shown as written (Tab) instead of formatted.
    md_source: bool,
    /// Wrap long lines in text/code Quick Look (`Alt+Z`).
    wrap: bool,
    /// Inline find bar state (`Ctrl+F`) for text/code and PDF.
    find_open: bool,
    find_query: String,
    find_focus: bool,
    find_index: usize,
    find_scroll_pending: bool,
    find_just_edited: bool,
    /// Memoized find matches: `(source_ptr, source_len, query) -> match line/page indices`.
    find_text_cache: Option<((usize, usize, String), Vec<usize>)>,
    find_pdf_cache: Option<((usize, usize, String), Vec<u32>)>,
    /// PDF page jump editor in footer.
    page_edit_open: bool,
    page_edit: String,
    /// Extracted PDF text (fetched off-thread by `qk-app`).
    pdf_text: Option<(PathBuf, Result<Arc<str>, String>)>,
    pdf_text_want: Option<PathBuf>,
    pdf_copy_pending: bool,
    /// When the overlay was first drawn since opening: it grows into place.
    opened_at: Option<f64>,
    /// Start timestamp for animated GIF playback.
    gif_started: Option<f64>,
    /// How far a picture, PDF page or video is zoomed in; each file starts fitted.
    zoom: Zoom,
}

impl Default for QuickLookState {
    fn default() -> Self {
        Self {
            entry: None,
            page: 0,
            pages: 0,
            page_wheel: 0.0,
            full: false,
            swallow_keys: false,
            media: None,
            media_tex: None,
            media_key: None,
            pending: None,
            media_error: None,
            muted: false,
            volume: 1.0,
            looping: false,
            restart_sent: false,
            speed: 0,
            opened_with: (false, 0, 1.0),
            md_source: false,
            wrap: false,
            find_open: false,
            find_query: String::new(),
            find_focus: false,
            find_index: 0,
            find_scroll_pending: false,
            find_just_edited: false,
            find_text_cache: None,
            find_pdf_cache: None,
            page_edit_open: false,
            page_edit: String::new(),
            pdf_text: None,
            pdf_text_want: None,
            pdf_copy_pending: false,
            opened_at: None,
            gif_started: None,
            zoom: Zoom::default(),
        }
    }
}

/// A zoom over the fitted picture: `level` 1 is fitted, `pan` moves its
/// center away from the body's.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Zoom {
    level: f32,
    pan: Vec2,
}

impl Default for Zoom {
    fn default() -> Self {
        Self { level: 1.0, pan: Vec2::ZERO }
    }
}

/// Deepest zoom, over the fitted size.
const ZOOM_MAX: f32 = 16.0;
/// One `+` or `-` press.
const ZOOM_STEP: f32 = 1.25;
/// Wheel points to zoom by a factor of e: a mouse notch (80 points here)
/// is about ×1.2.
const ZOOM_WHEEL: f32 = 440.0;

/// Quick Look's arrival: how long, and the scale it starts from.
const OPEN_SECS: f32 = 0.16;
const OPEN_FROM: f32 = 0.96;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum QuickLookAction {
    None,
    Close,
    Next,
    Previous,
    /// Open the file in its default application.
    OpenExternal,
    ExtractSelected(Vec<PathBuf>),
}

impl QuickLookState {
    pub fn is_open(&self) -> bool {
        self.entry.is_some()
    }

    pub fn path(&self) -> Option<&Path> {
        self.entry.as_ref().map(|entry| entry.path.as_path())
    }

    /// Returns a PDF path whose text the host app should extract off the UI thread.
    pub fn wants_pdf_text(&mut self) -> Option<PathBuf> {
        let path = self.pdf_text_want.take()?;
        if self.pdf_text.as_ref().is_some_and(|(p, _)| p == &path) {
            return None;
        }
        Some(path)
    }

    /// Delivers extracted PDF text from the host app worker.
    pub fn set_pdf_text(&mut self, path: PathBuf, result: Result<Arc<str>, String>) {
        if self.path() == Some(path.as_path()) {
            let jump_to_first = self.find_open && !self.find_query.trim().is_empty();
            let first_page = if jump_to_first {
                result.as_ref().ok().and_then(|t| find_pdf_pages(t, &self.find_query).first().copied())
            } else {
                None
            };
            self.pdf_text = Some((path, result));
            if let Some(target) = first_page {
                let max_page = self.pages.saturating_sub(1);
                self.page = if self.pages > 0 { target.min(max_page) } else { target };
                self.find_index = 0;
                self.find_scroll_pending = true;
                self.zoom = Zoom::default();
            }
        }
    }

    /// What the preview worker should load for the overlay: path, kind, page.
    /// A PDF also asks for its next page, so turning to it is instant.
    pub fn wanted(&self) -> Vec<(PathBuf, EntryKind, u32)> {
        let Some(entry) = self.entry.as_ref() else { return Vec::new() };
        let mut wanted = vec![(entry.path.clone(), entry.kind, self.page)];
        if self.page + 1 < self.pages {
            wanted.push((entry.path.clone(), entry.kind, self.page + 1));
        }
        wanted
    }

    pub fn open(&mut self, entry: Entry) {
        if self.media_key.as_deref() != Some(entry.path.as_path()) {
            self.stop_media();
        }
        if self.entry.as_ref().map(|e| e.path.as_path()) != Some(entry.path.as_path()) {
            self.media_error = None;
        }
        // Only opening (Space from the list) swallows the key; stepping with the
        // arrows must not, or the second step never happens.
        if self.entry.is_none() {
            self.swallow_keys = true;
            self.full = false;
            self.md_source = false;
            self.opened_at = None;
        }
        // A song's wave is its own request: the pane never pays for it.
        self.page = if is_song(&entry) { WAVE_PAGE } else { 0 };
        self.pages = 0;
        self.page_wheel = 0.0;
        self.gif_started = None;
        self.zoom = Zoom::default();
        self.find_open = false;
        self.find_focus = false;
        self.find_index = 0;
        self.find_scroll_pending = false;
        self.page_edit_open = false;
        self.page_edit.clear();
        self.pdf_text = None;
        self.pdf_text_want = None;
        self.pdf_copy_pending = false;
        self.entry = Some(entry);
    }

    pub fn close(&mut self) {
        self.entry = None;
        self.stop_media();
        self.media_error = None;
        self.swallow_keys = false;
        self.find_open = false;
        self.find_just_edited = false;
        self.page_edit_open = false;
        self.pdf_text = None;
        self.pdf_text_want = None;
        self.pdf_copy_pending = false;
    }

    fn stop_media(&mut self) {
        self.media = None;
        self.media_key = None;
        self.media_tex = None;
        self.media_error = None;
        // The builder thread finishes on its own; its answer is simply dropped.
        self.pending = None;
    }

    /// Starts building the player for `path` unless it is already there.
    fn ensure_media(&mut self, ctx: &egui::Context, path: &Path, is_video: bool) {
        let current = self.media_key.as_deref() == Some(path)
            || self.pending.as_ref().map(|(p, _)| p.as_path()) == Some(path)
            || self.media_error.as_ref().map(|(p, _)| p.as_path()) == Some(path);
        if current {
            return;
        }
        self.stop_media();
        let ctx = ctx.clone();
        let rx = qk_media::open_async(path.to_path_buf(), is_video, self.muted, self.volume as f64, SPEEDS[self.speed], move || ctx.request_repaint());
        self.opened_with = (self.muted, self.speed, self.volume);
        self.pending = Some((path.to_path_buf(), rx));
    }

    /// A player still being built picks the new state up when it opens.
    fn toggle_mute(&mut self) {
        self.muted = !self.muted;
        if let Some(media) = &self.media {
            media.set_muted(self.muted);
        }
    }

    fn set_volume(&mut self, level: f32) {
        self.volume = level.clamp(0.0, 1.0);
        if self.volume > 0.0 && self.muted {
            self.muted = false;
            if let Some(media) = &self.media {
                media.set_muted(false);
            }
        }
        if let Some(media) = &self.media {
            media.set_volume(self.volume as f64);
        }
    }

    fn toggle_loop(&mut self) {
        self.looping = !self.looping;
    }

    /// The next of [`SPEEDS`], wrapping to normal after the fastest.
    fn cycle_speed(&mut self) {
        self.speed = (self.speed + 1) % SPEEDS.len();
        if let Some(media) = &self.media {
            media.set_rate(SPEEDS[self.speed]);
        }
    }

    /// Picks up the player once the builder reports it.
    fn poll_media(&mut self) {
        let Some((path, rx)) = &self.pending else { return };
        match rx.try_recv() {
            Ok(Ok(media)) => {
                if self.opened_with.0 != self.muted {
                    media.set_muted(self.muted);
                }
                if self.opened_with.1 != self.speed {
                    media.set_rate(SPEEDS[self.speed]);
                }
                if (self.volume - 1.0).abs() > f32::EPSILON || (self.opened_with.2 - self.volume).abs() > f32::EPSILON {
                    media.set_volume(self.volume as f64);
                }
                self.media_key = Some(path.clone());
                self.media = Some(media);
                self.pending = None;
            }
            Ok(Err(message)) => {
                self.media_error = Some((path.clone(), message));
                self.pending = None;
            }
            Err(mpsc::TryRecvError::Empty) => {}
            Err(mpsc::TryRecvError::Disconnected) => self.pending = None,
        }
    }
}

/// The speeds the button steps through, normal first.
const SPEEDS: [f64; 4] = [1.0, 1.5, 2.0, 0.5];

/// The preview page that carries a song's wave.
const WAVE_PAGE: u32 = 1;

fn is_song(entry: &Entry) -> bool {
    entry.kind != EntryKind::Dir && entry.extension().is_some_and(|ext| qk_core::is_audio(&ext))
}

/// What the cache holds for the overlay: the page asked for, or for a song
/// still being read, its tags without the wave.
fn shown<'a>(cache: &'a PreviewCache, entry: &Entry, page: u32) -> Option<&'a crate::preview_cache::Preview> {
    cache.get(&entry.path, page).or_else(|| if is_song(entry) { cache.get(&entry.path, 0) } else { None })
}

#[derive(Clone, Copy)]
enum MediaControl {
    PlayPause,
    SeekTo(u64),
    Restart,
}

/// What a frame of the overlay asked for besides closing or stepping.
#[derive(Default)]
struct Requests {
    action: Option<QuickLookAction>,
    media: Option<MediaControl>,
    page: Option<u32>,
    toggle_full: bool,
    toggle_mute: bool,
    toggle_loop: bool,
    set_volume: Option<f32>,
    cycle_speed: bool,
    toggle_wrap: bool,
    copy_pdf_text: bool,
    find_step: i32,
    close_find: bool,
}

/// `position` is the item's place in its folder, 1-based, and the count.
pub fn show(
    ctx: &egui::Context,
    palette: &Palette,
    state: &mut QuickLookState,
    cache: &mut PreviewCache,
    position: Option<(usize, usize)>,
) -> QuickLookAction {
    let Some(entry) = state.entry.clone() else { return QuickLookAction::None };

    let screen = ctx.content_rect();
    let [top, side, bottom] = palette.m.ql_margin;
    let panel = if state.full {
        screen
    } else {
        Rect::from_min_max(
            pos2(screen.left() + side, screen.top() + top),
            pos2(screen.right() - side, screen.bottom() - bottom),
        )
    };

    match shown(cache, &entry, state.page).map(|p| &p.body) {
        Some(PreviewBody::Pdf { pages, .. }) => state.pages = *pages,
        Some(PreviewBody::Video) => state.ensure_media(ctx, &entry.path, true),
        Some(PreviewBody::Audio(_)) => state.ensure_media(ctx, &entry.path, false),
        _ => {}
    }
    state.poll_media();

    // Opening grows the panel from slightly smaller and fades it up.
    let now = ctx.input(|i| i.time);
    let opened = *state.opened_at.get_or_insert(now);
    let still = ctx.global_style().animation_time == 0.0;
    let t = if still { 1.0 } else { egui::emath::easing::cubic_out(((now - opened) as f32 / OPEN_SECS).clamp(0.0, 1.0)) };
    if t < 1.0 {
        ctx.request_repaint();
    }

    let mut requests = Requests::default();
    Area::new(Id::unique("quack-quicklook")).order(Order::Foreground).fixed_pos(screen.min).show(ctx, |ui| {
        // The scrim belongs to this layer: a separate foreground layer would
        // sort by id hash and could paint over the panel.
        ui.painter().rect_filled(screen, CornerRadius::ZERO, palette.scrim.gamma_multiply(t));
        // The layer must cover the screen: egui sends the wheel to the layer
        // whose area is under the pointer, and one that took no room would
        // leave every scroll to the list behind.
        ui.set_min_size(screen.size());
        let blocker = ui.interact(screen, Id::unique("quack-ql-scrim"), egui::Sense::click());
        if blocker.clicked() && !panel.contains(blocker.interact_pointer_pos().unwrap_or(panel.center())) {
            requests.action = Some(QuickLookAction::Close);
        }
        let mut panel_ui = ui.new_child(egui::UiBuilder::new().max_rect(panel));
        panel_ui.multiply_opacity(t);
        let scale = OPEN_FROM + (1.0 - OPEN_FROM) * t;
        let center = panel.center().to_vec2();
        let grow = egui::emath::TSTransform::from_translation(center)
            * egui::emath::TSTransform::from_scaling(scale)
            * egui::emath::TSTransform::from_translation(-center);
        let radius = if state.full { 0 } else { palette.m.dialog_radius };
        panel_ui.with_visual_transform(grow, |panel_ui| egui::Frame::NONE
            .fill(palette.viewer)
            .stroke(Stroke::new(palette.m.rule, palette.separator_strong))
            .corner_radius(CornerRadius::same(radius))
            .inner_margin(Margin::ZERO)
            .shadow(deco::float_shadow(palette, 40, 100))
            .show(panel_ui, |ui| {
                ui.set_min_size(panel.size());
                draw_panel(ui, palette, state, cache, &entry, panel, position, &mut requests);
            }));
    });

    if let (Some(control), Some(media)) = (requests.media, state.media.as_ref()) {
        match control {
            MediaControl::PlayPause => media.play_pause(),
            MediaControl::SeekTo(ms) => media.seek_to(ms),
            MediaControl::Restart => media.restart(),
        }
    }
    if let Some(page) = requests.page {
        state.page = page;
        state.zoom = Zoom::default();
    }
    if requests.toggle_full {
        state.full = !state.full;
    }
    if requests.toggle_mute {
        state.toggle_mute();
    }
    if requests.toggle_loop {
        state.toggle_loop();
    }
    if let Some(level) = requests.set_volume {
        state.set_volume(level);
    }
    if requests.cycle_speed {
        state.cycle_speed();
    }
    if requests.toggle_wrap {
        state.wrap = !state.wrap;
    }
    if requests.close_find {
        state.find_open = false;
        state.find_focus = false;
    }
    if requests.copy_pdf_text {
        match &state.pdf_text {
            Some((_, Ok(text))) => {
                ctx.copy_text(text.replace('\x0c', "\n\n"));
            }
            Some((_, Err(_))) => {}
            None => {
                state.pdf_text_want = Some(entry.path.clone());
                state.pdf_copy_pending = true;
            }
        }
    }
    if state.pdf_copy_pending {
        if let Some((_, Ok(text))) = &state.pdf_text {
            ctx.copy_text(text.replace('\x0c', "\n\n"));
            state.pdf_copy_pending = false;
        } else if matches!(state.pdf_text, Some((_, Err(_)))) {
            state.pdf_copy_pending = false;
        }
    }
    if let Some(media) = state.media.as_ref() {
        let ended = media.state().ended.load(Ordering::Relaxed);
        if !ended {
            state.restart_sent = false;
        } else if state.looping && !state.restart_sent {
            state.restart_sent = true;
            media.restart();
        }
    }
    // Frames and bus position/state changes wake the UI, including audio.

    let mut action = requests.action.unwrap_or(QuickLookAction::None);
    if state.swallow_keys {
        state.swallow_keys = false;
        return action;
    }

    // Read keys first: calling into the context inside `input` would deadlock.
    let (escape, right, left, down, up, space, enter, copy, tab, shift, mute, loop_key, find_key, wrap_key, page_keys) = ctx.input(|i| {
        let ctrl = i.modifiers.ctrl || i.modifiers.command;
        (
            i.key_pressed(egui::Key::Escape),
            i.key_pressed(egui::Key::ArrowRight),
            i.key_pressed(egui::Key::ArrowLeft),
            i.key_pressed(egui::Key::ArrowDown),
            i.key_pressed(egui::Key::ArrowUp),
            i.key_pressed(egui::Key::Space),
            i.key_pressed(egui::Key::Enter),
            i.events.iter().any(|e| matches!(e, egui::Event::Copy))
                || (i.modifiers.command && i.key_pressed(egui::Key::C)),
            i.modifiers.is_none() && i.key_pressed(egui::Key::Tab),
            i.modifiers.shift,
            i.modifiers.is_none() && i.key_pressed(egui::Key::M),
            i.modifiers.is_none() && i.key_pressed(egui::Key::L),
            ctrl && i.key_pressed(egui::Key::F),
            i.modifiers.alt && !ctrl && i.key_pressed(egui::Key::Z),
            [
                i.key_pressed(egui::Key::PageUp),
                i.key_pressed(egui::Key::PageDown),
                i.key_pressed(egui::Key::Home),
                i.key_pressed(egui::Key::End),
            ],
        )
    });
    let [page_up, page_down, home, end] = page_keys;
    let body_now = shown(cache, &entry, state.page).map(|p| &p.body);
    let can_find = matches!(
        body_now,
        Some(PreviewBody::Text { .. } | PreviewBody::Markdown(_) | PreviewBody::Pdf { .. })
    );
    let is_pdf = matches!(body_now, Some(PreviewBody::Pdf { .. }));
    let is_text_like = matches!(body_now, Some(PreviewBody::Text { .. }))
        || (matches!(body_now, Some(PreviewBody::Markdown(_))) && state.md_source && has_raw_source(&entry));

    if find_key && can_find {
        state.find_open = true;
        state.find_focus = true;
        if is_pdf && state.pdf_text.is_none() {
            state.pdf_text_want = Some(entry.path.clone());
        }
    }
    if wrap_key && is_text_like {
        state.wrap = !state.wrap;
    }

    let wheel_turn = if state.pages > 1 { page_wheel(ctx, &mut state.page_wheel, panel) } else { 0 };
    let text_editing = state.find_open || state.page_edit_open;
    if !text_editing {
        match cache.get(&entry.path, 0).map(|p| &p.body) {
            Some(PreviewBody::Text { body, .. }) if copy => ctx.copy_text(body.to_string()),
            Some(PreviewBody::Markdown(doc)) if copy => ctx.copy_text(doc.source.to_string()),
            Some(PreviewBody::Markdown(_)) if tab && has_raw_source(&entry) => state.md_source = !state.md_source,
            _ => {}
        }
    }

    if requests.find_step != 0 {
        state.find_just_edited = false;
        step_find(state, cache, &entry, requests.find_step);
    }

    if state.find_open {
        if escape {
            state.find_open = false;
            state.find_focus = false;
            state.find_just_edited = false;
        } else if enter {
            let delta = if state.find_just_edited && !shift {
                state.find_just_edited = false;
                0
            } else {
                state.find_just_edited = false;
                if shift { -1 } else { 1 }
            };
            step_find(state, cache, &entry, delta);
            state.find_focus = true;
        }
        return action;
    }
    if state.page_edit_open {
        if escape {
            state.page_edit_open = false;
        }
        return action;
    }

    // M mutes and L loops whatever plays here, even a player still being built.
    if mute && (state.media.is_some() || state.pending.is_some()) {
        state.toggle_mute();
    }
    if loop_key && (state.media.is_some() || state.pending.is_some()) {
        state.toggle_loop();
    }

    if escape {
        action = QuickLookAction::Close;
    } else if enter {
        action = QuickLookAction::OpenExternal;
    } else if is_song(&entry) {
        // A song plays with Space, even before its player is ready; the
        // arrows keep stepping through the folder, Shift+arrows seek.
        if let Some(media) = state.media.as_ref() {
            if space {
                media.play_pause();
            }
            if shift && right {
                media.seek_relative(5_000);
            } else if shift && left {
                media.seek_relative(-5_000);
            } else if right || down {
                action = QuickLookAction::Next;
            } else if left || up {
                action = QuickLookAction::Previous;
            }
        } else if right || down {
            action = QuickLookAction::Next;
        } else if left || up {
            action = QuickLookAction::Previous;
        }
    } else if let Some(media) = state.media.as_ref() {
        // Arrows step through the folder as with any file; with Shift they scrub.
        if space {
            media.play_pause();
        }
        if shift && right {
            media.seek_relative(5_000);
        } else if shift && left {
            media.seek_relative(-5_000);
        } else if right || down {
            action = QuickLookAction::Next;
        } else if left || up {
            action = QuickLookAction::Previous;
        }
    } else if matches!(body_now, Some(PreviewBody::Video)) && state.pending.is_some() {
        // While a video player is still opening, Space must not close Quick Look.
        if right || down {
            action = QuickLookAction::Next;
        } else if left || up {
            action = QuickLookAction::Previous;
        }
    } else if state.pages > 1
        && (shift && (right || left || down || up) || page_up || page_down || home || end || wheel_turn != 0)
    {
        // Pages turn as a video scrubs: Shift with the arrows, the page keys,
        // or the wheel with Ctrl.
        let last = state.pages - 1;
        let page = if home {
            0
        } else if end {
            last
        } else if wheel_turn != 0 {
            state.page.saturating_add_signed(wheel_turn).min(last)
        } else if right || down || page_down {
            (state.page + 1).min(last)
        } else {
            state.page.saturating_sub(1)
        };
        if page != state.page {
            state.page = page;
            state.zoom = Zoom::default();
        }
    } else if space {
        action = QuickLookAction::Close;
    } else if right || down {
        action = QuickLookAction::Next;
    } else if left || up {
        action = QuickLookAction::Previous;
    }

    if matches!(action, QuickLookAction::Next | QuickLookAction::Previous | QuickLookAction::Close) {
        state.stop_media();
    }
    action
}

const HEAD_H: f32 = 48.0;

#[allow(clippy::too_many_arguments)]
fn draw_panel(
    ui: &mut Ui,
    palette: &Palette,
    state: &mut QuickLookState,
    cache: &mut PreviewCache,
    entry: &Entry,
    panel: Rect,
    position: Option<(usize, usize)>,
    requests: &mut Requests,
) {
    let head = Rect::from_min_size(panel.min, vec2(panel.width(), HEAD_H));
    let is_animated = matches!(shown(cache, entry, state.page).map(|p| &p.body), Some(PreviewBody::Animated { .. }));
    let texture = if is_animated {
        None
    } else {
        cache.texture(ui.ctx(), &entry.path, state.page)
            .or_else(|| if is_song(entry) { cache.texture(ui.ctx(), &entry.path, 0) } else { None })
            .map(|(texture, _)| texture)
    };
    let preview = shown(cache, entry, state.page);
    let body_kind = preview.map(|p| &p.body);
    let open_with = preview.and_then(|p| p.facts.open_with.as_deref());
    let about = preview.and_then(|p| p.facts.about.as_ref());
    head_bar(ui, palette, state, entry, body_kind, open_with, about, head, requests);

    let footer_h = match body_kind {
        Some(PreviewBody::Video | PreviewBody::Audio(_)) => 60.0,
        _ => 40.0,
    };
    let footer = Rect::from_min_max(pos2(panel.left(), panel.bottom() - footer_h), panel.max);
    let can_find = matches!(
        body_kind,
        Some(PreviewBody::Text { .. } | PreviewBody::Markdown(_) | PreviewBody::Pdf { .. })
    );
    let body_top = if state.find_open && can_find {
        let find_rect = Rect::from_min_size(pos2(panel.left(), head.bottom()), vec2(panel.width(), 36.0));
        let total = match body_kind {
            Some(PreviewBody::Text { body, .. }) => {
                cached_text_matches(&mut state.find_text_cache, body, &state.find_query).len()
            }
            Some(PreviewBody::Markdown(doc)) => {
                cached_text_matches(&mut state.find_text_cache, &doc.source, &state.find_query).len()
            }
            Some(PreviewBody::Pdf { .. }) => match &state.pdf_text {
                Some((_, Ok(text))) => cached_pdf_matches(&mut state.find_pdf_cache, text, &state.find_query).len(),
                _ => 0,
            },
            _ => 0,
        };
        let (matched, total) = if total == 0 { (0, 0) } else { ((state.find_index % total) + 1, total) };
        find_bar(ui, palette, state, find_rect, matched, total, body_kind, requests);
        find_rect.bottom()
    } else {
        head.bottom()
    };
    let body = Rect::from_min_max(pos2(panel.left(), body_top), pos2(panel.right(), footer.top()));
    deco::rule(ui.painter(), footer.left_top(), footer.right_top(), palette.separator, palette);

    let text_editing = state.find_open || state.page_edit_open;
    match body_kind {
        Some(PreviewBody::Image { source, .. }) => {
            let natural = vec2(source[0] as f32, source[1] as f32) / ui.ctx().pixels_per_point();
            if let Some(texture) = &texture {
                zoomed_image(ui, &mut state.zoom, texture, body, 28.0, natural, true, !text_editing, "quack-ql-zoom-image");
            }
            counter(ui, palette, footer, position);
            hint(ui, palette, footer, &zoom_hint(state.zoom, step_hint()));
        }
        Some(PreviewBody::Animated { source, .. }) => {
            let natural = vec2(source[0] as f32, source[1] as f32) / ui.ctx().pixels_per_point();
            if let Some((frames, _)) = cache.animated_textures(ui.ctx(), &entry.path, state.page) {
                if !frames.is_empty() {
                    if ui.ctx().global_style().animation_time == 0.0 {
                        zoomed_image(ui, &mut state.zoom, &frames[0].0, body, 28.0, natural, true, !text_editing, "quack-ql-zoom-gif");
                    } else {
                        let now = ui.ctx().input(|i| i.time);
                        let start = *state.gif_started.get_or_insert(now);
                        let elapsed = (now - start).max(0.0);
                        let total: f64 = frames.iter().map(|(_, d)| d.as_secs_f64()).sum();
                        let mut pos = if total > 0.0 { elapsed % total } else { 0.0 };
                        let mut picked = &frames[0].0;
                        let mut wait = frames[0].1;
                        for (tex, delay) in &frames {
                            let span = delay.as_secs_f64();
                            if pos < span || span <= 0.0 {
                                picked = tex;
                                wait = std::time::Duration::from_secs_f64((span - pos).max(0.01));
                                break;
                            }
                            pos -= span;
                        }
                        zoomed_image(ui, &mut state.zoom, picked, body, 28.0, natural, true, !text_editing, "quack-ql-zoom-gif");
                        ui.ctx().request_repaint_after(wait);
                    }
                }
            }
            counter(ui, palette, footer, position);
            hint(ui, palette, footer, &zoom_hint(state.zoom, step_hint()));
        }
        Some(PreviewBody::Pdf { pages, page, .. }) => {
            let (pages, page) = (*pages, *page);
            if let Some(texture) = &texture {
                let natural = texture.size_vec2() / ui.ctx().pixels_per_point();
                zoomed_image(ui, &mut state.zoom, texture, body, 28.0, natural, false, !text_editing, "quack-ql-zoom-pdf");
            }
            pdf_footer(ui, palette, state, footer, page, pages, requests);
            hint(ui, palette, footer, &zoom_hint(state.zoom, if pages > 1 { page_hint() } else { "" }));
        }
        Some(PreviewBody::Text { body: text, .. }) => {
            let lang = Lang::for_path(&entry.path);
            let query = if state.find_open { state.find_query.as_str() } else { "" };
            let target_line = if state.find_scroll_pending {
                state.find_scroll_pending = false;
                cached_text_matches(&mut state.find_text_cache, text, query).get(state.find_index).copied()
            } else {
                None
            };
            text_body(ui, palette, text, body, lang, query, state.wrap, target_line);
            counter(ui, palette, footer, position);
            let tip = if state.wrap {
                tr!("Wrap on (Alt+Z) · Ctrl+F search · Ctrl+C copy", "Quebra ativa (Alt+Z) · Ctrl+F buscar · Ctrl+C copiar")
            } else {
                tr!("Alt+Z wrap · Ctrl+F search · Ctrl+C copy", "Alt+Z quebrar · Ctrl+F buscar · Ctrl+C copiar")
            };
            hint(ui, palette, footer, tip);
        }
        Some(PreviewBody::Markdown(doc)) => {
            let query = if state.find_open { state.find_query.as_str() } else { "" };
            if state.md_source && has_raw_source(entry) {
                let target_line = if state.find_scroll_pending {
                    state.find_scroll_pending = false;
                    cached_text_matches(&mut state.find_text_cache, &doc.source, query).get(state.find_index).copied()
                } else {
                    None
                };
                text_body(ui, palette, &doc.source, body, Lang::Markdown, query, state.wrap, target_line);
            } else {
                let target_match = if state.find_scroll_pending && !query.trim().is_empty() {
                    state.find_scroll_pending = false;
                    Some(state.find_index)
                } else {
                    None
                };
                crate::markdown_view::show(ui, palette, doc, body.shrink2(vec2(36.0, 22.0)), "quack-ql-markdown", query, target_match);
            }
            counter(ui, palette, footer, position);
            let tip = match (has_raw_source(entry), state.md_source) {
                (false, _) => tr!("Ctrl C copies the text", "Ctrl C copia o texto"),
                (true, true) => tr!("Tab formatted · Alt+Z wrap · Ctrl+F search", "Tab formatado · Alt+Z quebrar · Ctrl+F buscar"),
                (true, false) => tr!("Tab source · Ctrl+F search", "Tab código · Ctrl+F buscar"),
            };
            hint(ui, palette, footer, tip);
        }
        Some(PreviewBody::Video) => {
            video(ui, palette, state, body, footer, requests);
        }
        Some(PreviewBody::Folder) => {
            art::paint_entry(ui.painter(), Rect::from_center_size(body.center(), Vec2::splat(BIG_ART)), entry);
            counter(ui, palette, footer, position);
            hint(ui, palette, footer, step_hint());
        }
        Some(PreviewBody::Audio(audio)) => {
            audio_view(ui, palette, state, audio, texture.as_ref(), body, footer, requests);
        }
        Some(PreviewBody::Archive(tree)) => {
            if let Some(crate::archive_view::ArchiveAction::ExtractSelected(entries)) =
                crate::archive_view::tree(ui, palette, &tree.entries, body.shrink2(vec2(28.0, 18.0)), "quack-ql-archive", &entry.path, true)
            {
                requests.action = Some(QuickLookAction::ExtractSelected(entries));
            }
            counter(ui, palette, footer, position);
            hint(ui, palette, footer, step_hint());
        }
        Some(PreviewBody::Torrent(torrent)) => {
            let _ = crate::archive_view::tree(ui, palette, &torrent.files, body.shrink2(vec2(28.0, 18.0)), "quack-ql-torrent", &entry.path, false);
            counter(ui, palette, footer, position);
            hint(ui, palette, footer, step_hint());
        }
        Some(PreviewBody::Nothing(message)) => {
            big_icon(ui, palette, entry, body, message);
            counter(ui, palette, footer, position);
            hint(ui, palette, footer, step_hint());
        }
        None => {
            // Still decoding: the previous page stays out of the way.
            if state.page > 0 {
                if let Some(Some(PreviewBody::Pdf { pages, .. })) =
                    cache.get(&entry.path, 0).map(|p| Some(p.body.clone()))
                {
                    pdf_footer(ui, palette, state, footer, state.page, pages, requests);
                }
            } else {
                counter(ui, palette, footer, position);
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn head_bar(
    ui: &Ui,
    palette: &Palette,
    state: &QuickLookState,
    entry: &Entry,
    body: Option<&PreviewBody>,
    open_with: Option<&str>,
    about: Option<&(String, Vec<(String, String)>)>,
    head: Rect,
    requests: &mut Requests,
) {
    let painter = ui.painter();
    deco::rule(painter, head.left_bottom(), head.right_bottom(), palette.separator, palette);

    // Right side: close, full window, open with.
    let close = Rect::from_center_size(pos2(head.right() - 24.0, head.center().y), Vec2::splat(28.0));
    if icon_button(ui, palette, close, "close", Icon::Close) {
        requests.action = Some(QuickLookAction::Close);
    }
    let expand = Rect::from_center_size(pos2(head.right() - 58.0, head.center().y), Vec2::splat(28.0));
    if icon_button(ui, palette, expand, "expand", Icon::Expand) {
        requests.toggle_full = true;
    }
    let mut right = expand.left() - 10.0;
    if let Some(app) = open_with {
        let label = trf!("Open with {app}", "Abrir com {app}");
        let text_w = deco::line(ui, &label, palette.text_font(13.0), palette.text, 300.0).size().x;
        let width = text_w + 14.0 + 10.0 + 48.0;
        let rect = Rect::from_min_size(pos2(right - width, head.center().y - 15.0), vec2(width, 30.0));
        let response = ui.interact(rect, Id::unique("quack-ql-open-with"), egui::Sense::click());
        let fill = if response.hovered() { palette.hover } else { Color32::TRANSPARENT };
        painter.rect_filled(rect, CornerRadius::same(7), fill);
        painter.rect_stroke(
            rect,
            CornerRadius::same(7),
            Stroke::new(palette.hairline(), palette.separator_strong),
            StrokeKind::Inside,
        );
        deco::label_in(ui, rect.shrink2(vec2(12.0, 0.0)), &label, palette.text_font(13.0), palette.text);
        deco::keycap(ui, palette, pos2(rect.right() - 10.0, rect.center().y), "Enter", palette.text_tertiary);
        if response.hovered() {
            ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
        }
        if response.clicked() {
            requests.action = Some(QuickLookAction::OpenExternal);
        }
        right = rect.left() - 12.0;
    }

    let name_rect = Rect::from_min_max(pos2(head.left() + 18.0, head.top()), pos2(right, head.bottom()));
    let name = deco::label_in(ui, name_rect, &entry.display_name(), palette.medium_font(13.0), palette.text);
    let meta = match about {
        // A book's title and author, a font's family and style.
        Some((_, rows)) => {
            let mut parts: Vec<String> = rows.iter().map(|(_, value)| value.clone()).collect();
            parts.extend(entry.size.map(format_size));
            parts.join(" · ")
        }
        None => head_meta(state, entry, body),
    };
    let meta_rect = Rect::from_min_max(pos2(name.right() + 12.0, head.top()), name_rect.max);
    deco::label_in(ui, meta_rect, &meta, palette.text_font(12.5), palette.text_tertiary);
}

/// Markdown or delimited tables whose raw source is worth toggling via Tab.
fn has_raw_source(entry: &Entry) -> bool {
    entry.extension().is_some_and(|ext| {
        ext.eq_ignore_ascii_case("md")
            || ext.eq_ignore_ascii_case("markdown")
            || ext.eq_ignore_ascii_case("csv")
            || ext.eq_ignore_ascii_case("tsv")
    })
}

/// "2400 × 3600 · 3.1 MB", "Markdown · 18 lines · UTF-8", "6 pages · A4 · 2.4 MB",
/// "FLAC · 48 kHz · 24 bits · 7,8 MB".
fn head_meta(state: &QuickLookState, entry: &Entry, body: Option<&PreviewBody>) -> String {
    let size = entry.size.filter(|_| entry.kind != EntryKind::Dir).map(format_size);
    let mut parts: Vec<String> = Vec::new();
    match body {
        Some(PreviewBody::Image { source, .. }) => parts.push(format!("{} × {}", source[0], source[1])),
        Some(PreviewBody::Animated { delays, source, .. }) => {
            parts.push(trf!("{} × {} · {} frames", "{} × {} · {} quadros", source[0], source[1], delays.len()));
        }
        Some(PreviewBody::Pdf { pages, paper, .. }) => {
            parts.push(if *pages == 1 { tr!("1 page", "1 página").into() } else { trf!("{pages} pages", "{pages} páginas") });
            parts.extend(paper.clone());
        }
        // An office file read as text: what it is and how big, not its lines.
        Some(PreviewBody::Markdown(_)) if !has_raw_source(entry) => {
            parts.push(kind_label(entry));
        }
        Some(PreviewBody::Markdown(doc)) => {
            let lines = doc.lines;
            parts.push(kind_label(entry));
            parts.push(if lines == 1 { tr!("1 line", "1 linha").into() } else { trf!("{lines} lines", "{lines} linhas") });
            parts.push("UTF-8".into());
            return parts.join(" · ");
        }
        Some(PreviewBody::Text { lines, .. }) => {
            parts.push(kind_label(entry));
            parts.push(if *lines == 1 { tr!("1 line", "1 linha").into() } else { trf!("{lines} lines", "{lines} linhas") });
            parts.push("UTF-8".into());
            return parts.join(" · ");
        }
        Some(PreviewBody::Audio(audio)) => {
            parts.extend(entry.extension().map(|ext| ext.to_uppercase()));
            parts.extend(audio.rate.map(rate));
            parts.extend(audio.bits.map(|bits| format!("{bits} bits")));
        }
        Some(PreviewBody::Archive(tree)) => {
            parts.push(crate::archive_view::count_line(tree.count, tree.partial));
            parts.push(trf!("{} uncompressed", "{} descompactado", format_size(tree.total)));
        }
        Some(PreviewBody::Torrent(torrent)) => {
            parts.push(crate::archive_view::files_line(torrent.file_count()));
            parts.push(format_size(torrent.total));
            return parts.join(" · ");
        }
        Some(PreviewBody::Video) => {
            if let Some(texture) = &state.media_tex {
                let [w, h] = texture.size();
                parts.push(format!("{w} × {h}"));
            }
        }
        _ => parts.push(kind_label(entry)),
    }
    parts.extend(size);
    parts.join(" · ")
}

fn icon_button(ui: &Ui, palette: &Palette, rect: Rect, salt: &str, icon: Icon) -> bool {
    deco::icon_button(ui, palette, rect, &format!("ql-{salt}"), icon, true).clicked()
}

/// `texture` fitted inside `body` less `margin`, then zoomed: the wheel or a
/// pinch zooms around the pointer, a drag moves it, a double click goes
/// between fitted and real size, `+` `-` `0` from the keyboard. `natural` is
/// the picture's real size in points.
#[allow(clippy::too_many_arguments)]
fn zoomed_image(
    ui: &Ui,
    zoom: &mut Zoom,
    texture: &egui::TextureHandle,
    body: Rect,
    margin: f32,
    natural: Vec2,
    ctrl_wheel_zooms: bool,
    keyboard_zoom: bool,
    salt: &str,
) {
    let fitted = crate::preview_cache::fit_rect(texture, body.shrink(margin), ui.ctx().pixels_per_point());
    let response = ui.interact(body, Id::unique(salt), egui::Sense::click_and_drag());
    // Read input first: calling into the context inside `input` would deadlock.
    let (scroll, pinch, pointer, zoom_in, zoom_out, reset) = ui.input(|i| {
        let plain = keyboard_zoom && !i.modifiers.ctrl && !i.modifiers.command && !i.modifiers.alt;
        (
            i.smooth_scroll_delta.y + i.smooth_scroll_delta.x,
            if ctrl_wheel_zooms {
                i.zoom_delta()
            } else {
                // Only a pinch: Ctrl+wheel is the page turner here.
                i.events.iter().map(|e| if let egui::Event::Zoom(f) = e { *f } else { 1.0 }).product()
            },
            i.pointer.hover_pos(),
            plain && (i.key_pressed(egui::Key::Plus) || i.key_pressed(egui::Key::Equals)),
            plain && i.key_pressed(egui::Key::Minus),
            plain && i.key_pressed(egui::Key::Num0),
        )
    });
    let over = pointer.filter(|p| body.contains(*p) && response.contains_pointer());
    let mut factor = 1.0;
    if over.is_some() {
        factor *= pinch * (scroll / ZOOM_WHEEL).exp();
    }
    if zoom_in {
        factor *= ZOOM_STEP;
    }
    if zoom_out {
        factor /= ZOOM_STEP;
    }
    let anchor = over.unwrap_or(body.center());
    if reset {
        *zoom = Zoom::default();
    } else if response.double_clicked() {
        if zoom.level > 1.0 {
            *zoom = Zoom::default();
        } else {
            // Real size when that is larger than fitted, otherwise twice.
            let real = (natural.x / fitted.width().max(1.0)).max(natural.y / fitted.height().max(1.0));
            factor = if real > 1.05 { real } else { 2.0 };
            zoom_to(zoom, fitted, (zoom.level * factor).clamp(1.0, ZOOM_MAX), anchor);
        }
    } else if factor != 1.0 {
        zoom_to(zoom, fitted, (zoom.level * factor).clamp(1.0, ZOOM_MAX), anchor);
    }
    if zoom.level > 1.0 {
        zoom.pan += response.drag_delta();
        let cursor = if response.dragged() { egui::CursorIcon::Grabbing } else { egui::CursorIcon::Grab };
        response.on_hover_cursor(cursor);
    }
    clamp_pan(zoom, fitted, body);

    let rect = Rect::from_center_size(fitted.center() + zoom.pan, fitted.size() * zoom.level);
    ui.painter().with_clip_rect(body).image(
        texture.id(),
        rect,
        Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)),
        Color32::WHITE,
    );
}

/// Zooms to `level`, keeping the point under `anchor` where it is.
fn zoom_to(zoom: &mut Zoom, fitted: Rect, level: f32, anchor: egui::Pos2) {
    let center = fitted.center() + zoom.pan;
    let center = anchor + (center - anchor) * (level / zoom.level);
    zoom.level = level;
    zoom.pan = center - fitted.center();
}

/// A zoomed picture always covers the body on each side it overflows, and
/// stays centered on a side it does not.
fn clamp_pan(zoom: &mut Zoom, fitted: Rect, body: Rect) {
    let size = fitted.size() * zoom.level;
    let room = ((size - body.size()) * 0.5).max(Vec2::ZERO);
    let offset = fitted.center() - body.center();
    zoom.pan.x = (zoom.pan.x + offset.x).clamp(-room.x, room.x) - offset.x;
    zoom.pan.y = (zoom.pan.y + offset.y).clamp(-room.y, room.y) - offset.y;
}

/// The footer hint: the zoom while zoomed, otherwise `idle`.
fn zoom_hint(zoom: Zoom, idle: &str) -> String {
    if zoom.level > 1.0 { format!("{:.0} %", zoom.level * 100.0) } else { idle.to_string() }
}

/// "05 / 12" at the left of the footer.
fn counter(ui: &Ui, palette: &Palette, footer: Rect, position: Option<(usize, usize)>) {
    if let Some((index, total)) = position {
        let text = format!("{index:02} / {total:02}");
        deco::label_in(
            ui,
            footer.shrink2(vec2(18.0, 0.0)),
            &text,
            palette.text_font(12.5),
            palette.text_secondary,
        );
    }
}

/// The keyboard hint at the right of the footer; returns its left edge.
fn hint(ui: &Ui, palette: &Palette, footer: Rect, text: &str) -> f32 {
    let area = Rect::from_min_max(footer.min, pos2(footer.right() - 18.0, footer.bottom()));
    deco::label_right(ui, area, text, palette.text_font(12.5), palette.text_tertiary).left()
}

fn step_hint() -> &'static str {
    tr!("← → previous · next", "← → anterior · próximo")
}

fn page_hint() -> &'static str {
    tr!("Shift ← → or Ctrl + wheel: page", "Shift ← → ou Ctrl + roda: página")
}

/// Wheel points that turn one page with Ctrl: a mouse notch.
const PAGE_WHEEL: f32 = 80.0;

/// Pages the Ctrl+wheel turned this frame over `panel`, forward positive.
/// A touchpad's small steps add up in `travel` until they make a page.
fn page_wheel(ctx: &egui::Context, travel: &mut f32, panel: Rect) -> i32 {
    let over = ctx.input(|i| i.pointer.hover_pos()).is_some_and(|p| panel.contains(p));
    let delta: f32 = ctx.input(|i| {
        i.events
            .iter()
            .filter_map(|e| match e {
                egui::Event::MouseWheel { unit, delta, modifiers, .. } if modifiers.command => Some(match unit {
                    egui::MouseWheelUnit::Point => delta.y,
                    egui::MouseWheelUnit::Line => delta.y * PAGE_WHEEL,
                    egui::MouseWheelUnit::Page => delta.y * PAGE_WHEEL * 10.0,
                }),
                _ => None,
            })
            .sum()
    });
    if !over || delta == 0.0 {
        return 0;
    }
    // Turning back cancels what was gathered forward, and the reverse.
    if delta.signum() != travel.signum() {
        *travel = 0.0;
    }
    *travel -= delta;
    let pages = (*travel / PAGE_WHEEL).trunc();
    *travel -= pages * PAGE_WHEEL;
    pages as i32
}

fn pdf_footer(
    ui: &mut Ui,
    palette: &Palette,
    state: &mut QuickLookState,
    footer: Rect,
    page: u32,
    pages: u32,
    requests: &mut Requests,
) {
    let y = footer.center().y;
    let back = Rect::from_center_size(pos2(footer.left() + 32.0, y), Vec2::splat(28.0));
    if page_button(ui, palette, back, "pdf-back", Icon::Back, page > 0) {
        requests.page = Some(page - 1);
    }
    let label = format!("{} / {}", page + 1, pages);
    let text_rect = Rect::from_min_size(pos2(back.right() + 6.0, footer.top()), vec2(68.0, footer.height()));
    let drawn = if state.page_edit_open {
        let edit_rect = Rect::from_center_size(text_rect.center(), vec2(58.0, 24.0));
        let mut child = ui.new_child(egui::UiBuilder::new().max_rect(edit_rect));
        let resp = child.add(
            egui::TextEdit::singleline(&mut state.page_edit)
                .id(Id::unique("quack-ql-page-edit"))
                .font(palette.text_font(12.5))
                .align(egui::Align2::CENTER_CENTER)
                .desired_width(58.0)
                .margin(Margin::symmetric(4, 2)),
        );
        if resp.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
            if let Ok(num) = state.page_edit.trim().parse::<u32>() {
                let target = num.clamp(1, pages.max(1)) - 1;
                if target != page {
                    requests.page = Some(target);
                }
            }
            state.page_edit_open = false;
        } else if resp.lost_focus() {
            state.page_edit_open = false;
        }
        edit_rect
    } else {
        let resp = ui
            .interact(text_rect, Id::unique("quack-ql-page-label"), egui::Sense::click())
            .on_hover_text(tr!("Click to go to a page", "Clique para ir para uma página"));
        if resp.hovered() {
            ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
        }
        if resp.clicked() && pages > 1 {
            state.page_edit_open = true;
            state.page_edit = (page + 1).to_string();
            ui.ctx().memory_mut(|m| m.request_focus(Id::unique("quack-ql-page-edit")));
        }
        deco::label_center(ui, text_rect, &label, palette.text_font(12.5), if resp.hovered() { palette.text } else { palette.text_secondary })
    };
    let forward = Rect::from_center_size(pos2(drawn.right() + 26.0, y), Vec2::splat(28.0));
    if page_button(ui, palette, forward, "pdf-forward", Icon::Forward, page + 1 < pages) {
        requests.page = Some(page + 1);
    }

    let copy_rect = Rect::from_min_size(pos2(forward.right() + 14.0, y - 13.0), vec2(96.0, 26.0));
    let copy_resp = ui.interact(copy_rect, Id::unique("quack-ql-pdf-copy"), egui::Sense::click());
    let copy_fill = if copy_resp.hovered() { palette.hover } else { Color32::TRANSPARENT };
    ui.painter().rect_filled(copy_rect, CornerRadius::same(6), copy_fill);
    ui.painter().rect_stroke(
        copy_rect,
        CornerRadius::same(6),
        Stroke::new(palette.hairline(), palette.separator_strong),
        StrokeKind::Inside,
    );
    let copy_label = if state.pdf_copy_pending { tr!("Reading…", "Lendo…") } else { tr!("Copy text", "Copiar texto") };
    deco::label_center(ui, copy_rect, copy_label, palette.text_font(12.0), if copy_resp.hovered() { palette.text } else { palette.text_secondary });
    if copy_resp.hovered() {
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
    }
    if copy_resp.clicked() {
        requests.copy_pdf_text = true;
    }
}

fn find_text_lines(text: &str, query: &str) -> Vec<usize> {
    let q = query.trim().to_lowercase();
    if q.is_empty() {
        return Vec::new();
    }
    let mut matches = Vec::new();
    for (idx, line) in text.lines().enumerate() {
        let low = line.to_lowercase();
        let mut from = 0;
        while let Some(pos) = low[from..].find(&q) {
            matches.push(idx);
            from += pos + q.len();
        }
    }
    matches
}

fn find_pdf_pages(text: &str, query: &str) -> Vec<u32> {
    let q = query.trim().to_lowercase();
    if q.is_empty() {
        return Vec::new();
    }
    let mut matches = Vec::new();
    for (page_idx, page_text) in text.split('\x0c').enumerate() {
        let low = page_text.to_lowercase();
        let mut from = 0;
        while let Some(pos) = low[from..].find(&q) {
            matches.push(page_idx as u32);
            from += pos + q.len();
        }
    }
    matches
}

type FindCache<T> = Option<((usize, usize, String), Vec<T>)>;

fn cached_text_matches(
    cache: &mut FindCache<usize>,
    text: &Arc<str>,
    query: &str,
) -> Vec<usize> {
    let key = (text.as_ptr().cast::<u8>() as usize, text.len(), query.to_owned());
    if let Some((k, v)) = cache.as_ref() {
        if *k == key {
            return v.clone();
        }
    }
    let found = find_text_lines(text, query);
    *cache = Some((key, found.clone()));
    found
}

fn cached_pdf_matches(
    cache: &mut FindCache<u32>,
    text: &Arc<str>,
    query: &str,
) -> Vec<u32> {
    let key = (text.as_ptr().cast::<u8>() as usize, text.len(), query.to_owned());
    if let Some((k, v)) = cache.as_ref() {
        if *k == key {
            return v.clone();
        }
    }
    let found = find_pdf_pages(text, query);
    *cache = Some((key, found.clone()));
    found
}

fn step_find(state: &mut QuickLookState, cache: &PreviewCache, entry: &Entry, delta: i32) {
    let body = shown(cache, entry, state.page).map(|p| &p.body);
    let total = match body {
        Some(PreviewBody::Text { body, .. }) => {
            cached_text_matches(&mut state.find_text_cache, body, &state.find_query).len()
        }
        Some(PreviewBody::Markdown(doc)) => {
            cached_text_matches(&mut state.find_text_cache, &doc.source, &state.find_query).len()
        }
        Some(PreviewBody::Pdf { .. }) => match &state.pdf_text {
            Some((_, Ok(text))) => {
                cached_pdf_matches(&mut state.find_pdf_cache, text, &state.find_query).len()
            }
            _ => 0,
        },
        _ => 0,
    };
    if total == 0 {
        state.find_index = 0;
        return;
    }
    let next = (state.find_index as i64 + delta as i64).rem_euclid(total as i64) as usize;
    state.find_index = next;
    state.find_scroll_pending = true;
    if let (Some(PreviewBody::Pdf { .. }), Some((_, Ok(text)))) = (body, &state.pdf_text) {
        let pages = cached_pdf_matches(&mut state.find_pdf_cache, text, &state.find_query);
        if let Some(&target_page) = pages.get(next) {
            let max_page = state.pages.saturating_sub(1);
            state.page = if state.pages > 0 { target_page.min(max_page) } else { target_page };
            state.zoom = Zoom::default();
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn find_bar(
    ui: &mut Ui,
    palette: &Palette,
    state: &mut QuickLookState,
    rect: Rect,
    matched: usize,
    total: usize,
    body_kind: Option<&PreviewBody>,
    requests: &mut Requests,
) {
    let painter = ui.painter();
    painter.rect_filled(rect, CornerRadius::ZERO, palette.toolbar);
    deco::rule(painter, rect.left_bottom(), rect.right_bottom(), palette.separator, palette);

    let close = Rect::from_center_size(pos2(rect.right() - 22.0, rect.center().y), Vec2::splat(24.0));
    if icon_button(ui, palette, close, "find-close", Icon::Close) {
        requests.close_find = true;
    }
    let next = Rect::from_center_size(pos2(close.left() - 18.0, rect.center().y), Vec2::splat(24.0));
    if icon_button(ui, palette, next, "find-next", Icon::ChevronDown) {
        requests.find_step = 1;
    }
    let prev = Rect::from_center_size(pos2(next.left() - 16.0, rect.center().y), Vec2::splat(24.0));
    if icon_button(ui, palette, prev, "find-prev", Icon::ChevronUp) {
        requests.find_step = -1;
    }
    let count_rect = Rect::from_min_max(pos2(prev.left() - 78.0, rect.top()), pos2(prev.left() - 8.0, rect.bottom()));
    let status = if matches!(body_kind, Some(PreviewBody::Pdf { .. })) && state.pdf_text.is_none() {
        tr!("Reading…", "Lendo…").to_string()
    } else if state.find_query.trim().is_empty() {
        String::new()
    } else {
        format!("{matched} / {total}")
    };
    deco::label_right(ui, count_rect, &status, palette.text_font(12.0), palette.text_tertiary);

    let field_rect = Rect::from_min_max(pos2(rect.left() + 18.0, rect.top() + 5.0), pos2(count_rect.left() - 10.0, rect.bottom() - 5.0));
    let mut child = ui.new_child(egui::UiBuilder::new().max_rect(field_rect));
    let edit_id = Id::unique("quack-ql-find-input");
    let resp = child.add(
        egui::TextEdit::singleline(&mut state.find_query)
            .id(edit_id)
            .hint_text(tr!("Search in this file…", "Buscar neste arquivo…"))
            .font(palette.text_font(12.5))
            .desired_width(field_rect.width())
            .margin(Margin::symmetric(8, 3)),
    );
    if state.find_focus {
        state.find_focus = false;
        resp.request_focus();
    }
    if resp.changed() {
        state.find_index = 0;
        state.find_scroll_pending = true;
        state.find_just_edited = true;
    }
}

/// A page arrow; drawn faint and inert at the first or last page.
fn page_button(ui: &Ui, palette: &Palette, rect: Rect, salt: &str, icon: Icon, enabled: bool) -> bool {
    if enabled {
        return icon_button(ui, palette, rect, salt, icon);
    }
    paint(
        ui.painter(),
        Rect::from_center_size(rect.center(), Vec2::splat(16.0)),
        icon,
        palette.text_disabled,
    );
    false
}

/// Side of the folder or file art when there is nothing else to show.
const BIG_ART: f32 = 144.0;

fn big_icon(ui: &Ui, palette: &Palette, entry: &Entry, body: Rect, message: &str) {
    let painter = ui.painter();
    let icon = Rect::from_center_size(pos2(body.center().x, body.center().y - 18.0), Vec2::splat(BIG_ART));
    art::paint_entry(painter, icon, entry);
    if !message.is_empty() {
        let line = Rect::from_center_size(
            pos2(body.center().x, icon.bottom() + 28.0),
            vec2(body.width() - 80.0, 20.0),
        );
        deco::label_center(ui, line, message, palette.text_font(13.0), palette.text_tertiary);
    }
}

/// Code and plain text: line numbers, mono, headings and `**bold**` brighter,
/// with the markup left in sight.
struct TextLayout {
    text: Arc<str>,
    key: Id,
    lines: Vec<std::ops::Range<usize>>,
    width: std::sync::atomic::AtomicU32,
    gutter: f32,
}

fn text_layout(ui: &Ui, palette: &Palette, text: &Arc<str>, lang: Lang) -> Arc<TextLayout> {
    let id = Id::unique("quack-ql-text-layout");
    let key = Id::unique((
        palette.mono_font(13.3),
        palette.mono_medium_font(13.3),
        palette.ppp.to_bits(),
        palette.text,
        palette.text_secondary,
        palette.text_tertiary,
        lang as u8,
    ));
    let kept: Option<Arc<TextLayout>> = ui.ctx().data(|d| d.get_temp(id));
    if let Some(layout) = kept.filter(|l| l.key == key && Arc::ptr_eq(&l.text, text)) {
        return layout;
    }
    let lines: Vec<_> = text.lines().map(|line| {
        let start = line.as_ptr() as usize - text.as_ptr() as usize;
        start..start + line.len()
    }).collect();
    let gutter = 55.0 + lines.len().max(1).to_string().len() as f32 * 8.0;
    let mut columns = 0;
    let mut measured: f32 = 0.0;
    for range in &lines {
        let line = &text[range.clone()];
        let cells = line.bytes().try_fold(0, |cells, byte| match byte {
            b'\t' => Some(cells + 4),
            b' '..=b'~' => Some(cells + 1),
            _ => None,
        });
        if let Some(cells) = cells {
            columns = columns.max(cells);
        } else {
            measured = measured.max(ui.fonts_mut(|f| f.layout_job(styled_line(palette, line, lang, ""))).size().x);
        }
    }
    let advance = ui.fonts_mut(|f| f.glyph_width(&palette.mono_font(13.3), 'M')
        .max(f.glyph_width(&palette.mono_medium_font(13.3), 'M')));
    let width = (columns as f32 * advance).ceil().max(measured) + gutter + 22.0;
    let layout = Arc::new(TextLayout { text: Arc::clone(text), key, lines, width: std::sync::atomic::AtomicU32::new(width.to_bits()), gutter });
    ui.ctx().data_mut(|d| d.insert_temp(id, layout.clone()));
    layout
}

#[allow(clippy::too_many_arguments)]
fn text_body(
    ui: &mut Ui,
    palette: &Palette,
    text: &Arc<str>,
    body: Rect,
    lang: Lang,
    query: &str,
    wrap: bool,
    scroll_to_line: Option<usize>,
) {
    let layout = text_layout(ui, palette, text, lang);
    let area = body.shrink2(vec2(0.0, 26.0));
    let mut child = ui.new_child(egui::UiBuilder::new().max_rect(area));
    child.spacing_mut().item_spacing = vec2(0.0, 0.0);
    if wrap {
        let content_w = (area.width() - layout.gutter - 42.0).max(120.0);
        let width_px = content_w.round() as u32;
        let wrap_cache_id = Id::unique(("quack-ql-wrap-heights", ui.ctx().viewport_id()));
        let wrap_key = (
            text.as_ptr().cast::<u8>() as usize,
            text.len(),
            lang as u8,
            width_px,
            query.to_owned(),
            ui.ctx().pixels_per_point().to_bits(),
        );
        type CachedWrap = ((usize, usize, u8, u32, String, u32), f32, Arc<Vec<(f32, f32)>>);
        let cached = ui.ctx().data(|d| {
            d.get_temp::<CachedWrap>(wrap_cache_id)
                .filter(|(k, _, _)| *k == wrap_key)
                .map(|(_, total, offsets)| (total, offsets))
        });
        let (total_h, offsets): (f32, Arc<Vec<(f32, f32)>>) = if let Some(hit) = cached {
            hit
        } else {
            let mut offsets = Vec::with_capacity(layout.lines.len());
            let mut top = 0.0f32;
            let char_w = ui.fonts_mut(|f| f.glyph_width(&palette.mono_font(13.3), 'M')).max(4.0);
            let chars_per_row = (content_w / char_w).floor().max(1.0) as usize;
            for range in &layout.lines {
                let line = &layout.text[range.clone()];
                let est_rows = (line.chars().count().max(1).div_ceil(chars_per_row)).max(1);
                let h = if est_rows == 1 && line.is_ascii() {
                    23.5
                } else {
                    let mut job = styled_line(palette, line, lang, query);
                    job.wrap.max_width = content_w;
                    ui.fonts_mut(|f| f.layout_job(job)).size().y.max(20.0) + 3.5
                };
                offsets.push((top, h));
                top += h;
            }
            let offsets = Arc::new(offsets);
            ui.ctx().data_mut(|d| {
                d.insert_temp(wrap_cache_id, (wrap_key, top, Arc::clone(&offsets)));
            });
            (top, offsets)
        };
        let mut scroll = egui::ScrollArea::vertical().id_salt("quack-ql-text-wrap").auto_shrink([false, false]);
        if let Some(target) = scroll_to_line {
            if let Some(&(y, _)) = offsets.get(target) {
                scroll = scroll.vertical_scroll_offset((y - area.height() * 0.4).max(0.0));
            }
        }
        scroll.show_viewport(&mut child, |ui, viewport| {
            let (canvas, _) = ui.allocate_exact_size(vec2(area.width(), total_h.max(1.0)), egui::Sense::hover());
            let first = offsets.partition_point(|&(y, h)| y + h < viewport.min.y);
            for (number, &(y, h)) in offsets.iter().enumerate().skip(first) {
                if y > viewport.max.y {
                    break;
                }
                let row = Rect::from_min_size(pos2(canvas.left(), canvas.top() + y), vec2(area.width(), h));
                let line = &layout.text[layout.lines[number].clone()];
                let mut job = styled_line(palette, line, lang, query);
                job.wrap.max_width = content_w;
                let galley = ui.fonts_mut(|f| f.layout_job(job));
                let number_rect = Rect::from_min_size(row.min, vec2(layout.gutter, 20.0));
                deco::label_right(ui, number_rect, &(number + 1).to_string(), palette.mono_font(12.5), palette.line_number);
                ui.painter().galley(pos2(row.left() + layout.gutter + 22.0, row.top() + 1.5), galley, palette.text);
            }
        });
        return;
    }
    let mut scroll = egui::ScrollArea::both().id_salt("quack-ql-text").auto_shrink([false, false]);
    if let Some(target) = scroll_to_line {
        scroll = scroll.vertical_scroll_offset((target as f32 * 23.5 - area.height() * 0.4).max(0.0));
    }
    scroll.show_rows(&mut child, 23.5, layout.lines.len(), |ui, rows| {
        ui.set_min_width(f32::from_bits(layout.width.load(Ordering::Relaxed)).max(400.0));
        for number in rows {
            let line = &layout.text[layout.lines[number].clone()];
            let (row, _) =
                ui.allocate_exact_size(vec2(ui.available_width().max(400.0), 23.5), egui::Sense::hover());
            let number_rect = Rect::from_min_max(row.min, pos2(row.left() + layout.gutter, row.bottom()));
            deco::label_right(
                ui,
                number_rect,
                &(number + 1).to_string(),
                palette.mono_font(12.5),
                palette.line_number,
            );
            let galley = ui.fonts_mut(|f| f.layout_job(styled_line(palette, line, lang, query)));
            let width = galley.size().x + layout.gutter + 22.0;
            layout.width.fetch_max(width.to_bits(), Ordering::Relaxed);
            ui.set_min_width(width.max(400.0));
            ui.painter().galley(
                pos2(row.left() + layout.gutter + 22.0, row.center().y - galley.size().y * 0.5),
                galley,
                palette.text,
            );
        }
    });
}

fn styled_line(palette: &Palette, line: &str, lang: Lang, query: &str) -> egui::text::LayoutJob {
    let plain = palette.mono_font(13.3);
    let strong = palette.mono_medium_font(13.3);
    let mut job = egui::text::LayoutJob::default();
    let needle = query.trim().to_lowercase();
    let match_ranges: Vec<(usize, usize)> = if needle.is_empty() {
        Vec::new()
    } else {
        // Map lowercase match spans back to original char boundaries so chars
        // whose lowercase changes byte length (e.g. 'İ') never panic.
        let mut ranges = Vec::new();
        let mut char_starts = Vec::new();
        let mut low = String::with_capacity(line.len());
        let mut low_starts = Vec::new();
        for (byte_idx, ch) in line.char_indices() {
            char_starts.push(byte_idx);
            for lch in ch.to_lowercase() {
                low_starts.push((low.len(), char_starts.len() - 1));
                low.push(lch);
            }
        }
        let mut from = 0;
        while let Some(pos) = low[from..].find(&needle) {
            let start_low = from + pos;
            let end_low = start_low + needle.len();
            let s_char = low_starts.binary_search_by_key(&start_low, |&(b, _)| b).ok().map(|i| low_starts[i].1);
            let e_char = if end_low == low.len() {
                Some(char_starts.len())
            } else {
                low_starts.binary_search_by_key(&end_low, |&(b, _)| b).ok().map(|i| low_starts[i].1)
            };
            if let (Some(sc), Some(ec)) = (s_char, e_char) {
                let s = char_starts[sc];
                let e = char_starts.get(ec).copied().unwrap_or(line.len());
                if s < e && line.is_char_boundary(s) && line.is_char_boundary(e) {
                    ranges.push((s, e));
                }
            }
            from = end_low;
        }
        ranges
    };

    for span in highlight_line(lang, line) {
        let (font, color) = match span.tone {
            Tone::Keyword | Tone::Type => (strong.clone(), palette.text),
            Tone::Number => (plain.clone(), palette.text),
            Tone::String => (plain.clone(), palette.text_secondary),
            Tone::Comment | Tone::Punct => (plain.clone(), palette.text_tertiary),
            Tone::Plain => (plain.clone(), palette.text_secondary),
        };
        if match_ranges.is_empty() {
            job.append(&line[span.start..span.end], 0.0, egui::TextFormat { font_id: font, color, ..Default::default() });
            continue;
        }
        let mut pos = span.start;
        for &(ms, me) in &match_ranges {
            if me <= pos || ms >= span.end {
                continue;
            }
            let hi_s = ms.max(pos);
            let hi_e = me.min(span.end);
            if hi_s > pos {
                job.append(&line[pos..hi_s], 0.0, egui::TextFormat { font_id: font.clone(), color, ..Default::default() });
            }
            job.append(
                &line[hi_s..hi_e],
                0.0,
                egui::TextFormat {
                    font_id: strong.clone(),
                    color: palette.selection_text,
                    background: palette.selection,
                    ..Default::default()
                },
            );
            pos = hi_e;
        }
        if pos < span.end {
            job.append(&line[pos..span.end], 0.0, egui::TextFormat { font_id: font, color, ..Default::default() });
        }
    }
    job
}

fn video(
    ui: &mut Ui,
    palette: &Palette,
    state: &mut QuickLookState,
    body: Rect,
    footer: Rect,
    requests: &mut Requests,
) {
    let painter = ui.painter().clone();
    painter.rect_filled(body, CornerRadius::ZERO, palette.viewer);
    if let Some((path, error)) = &state.media_error {
        if state.entry.as_ref().map(|e| &e.path) == Some(path) {
            let line = Rect::from_center_size(body.center(), vec2(body.width() - 80.0, 20.0));
            deco::label_center(
                ui,
                line,
                &trf!("Could not play: {error}", "Não foi possível reproduzir: {error}"),
                palette.text_font(13.0),
                palette.text_tertiary,
            );
            return;
        }
    }
    let Some(media) = &state.media else {
        let line = Rect::from_center_size(body.center(), vec2(body.width(), 20.0));
        deco::label_center(ui, line, tr!("Loading…", "Carregando…"), palette.text_font(13.0), palette.text_tertiary);
        let hint_left = hint(ui, palette, footer, "Shift ← → ±5 s");
        let slider = volume_slider(ui, palette, footer, hint_left - 16.0, state.volume, state.muted, requests);
        let volume = Rect::from_center_size(pos2(slider.left() - 16.0, footer.center().y), Vec2::splat(16.0));
        mute_button(ui, palette, volume, state.muted, requests);
        let loop_btn = loop_button(ui, palette, footer, volume.left() - 12.0, state.looping, requests);
        let _ = speed_button(ui, palette, footer, loop_btn.left() - 10.0, state.speed, requests);
        return;
    };
    let media_state = media.state();
    if let Some(error) = media_state.error.lock().unwrap_or_else(|e| e.into_inner()).clone() {
        let line = Rect::from_center_size(body.center(), vec2(body.width() - 80.0, 20.0));
        deco::label_center(
            ui,
            line,
            &trf!("Could not play: {error}", "Não foi possível reproduzir: {error}"),
            palette.text_font(13.0),
            palette.text_tertiary,
        );
        return;
    }

    let frame = media_state.frame.lock().unwrap_or_else(|e| e.into_inner()).take();
    if let Some(frame) = frame {
        let image = egui::ImageData::Color(frame);
        match &mut state.media_tex {
            Some(texture) => texture.set(image, egui::TextureOptions::LINEAR),
            None => {
                state.media_tex =
                    Some(ui.ctx().load_texture("quack-ql-media", image, egui::TextureOptions::LINEAR))
            }
        }
    }
    if let Some(texture) = &state.media_tex {
        let natural = texture.size_vec2() / ui.ctx().pixels_per_point();
        zoomed_image(ui, &mut state.zoom, texture, body, 0.0, natural, true, !state.find_open && !state.page_edit_open, "quack-ql-zoom-video");
    }

    let playing = media_state.playing.load(Ordering::Relaxed);
    let ended = media_state.ended.load(Ordering::Relaxed);
    let position = *media_state.position_ms.lock().unwrap_or_else(|e| e.into_inner());
    let duration = *media_state.duration_ms.lock().unwrap_or_else(|e| e.into_inner());
    let toggle = if ended { MediaControl::Restart } else { MediaControl::PlayPause };

    // Paused: a big play button over the picture.
    if !playing || ended {
        let center = body.center();
        let response = ui.interact(
            Rect::from_center_size(center, Vec2::splat(180.0)),
            Id::unique("quack-ql-big-play"),
            egui::Sense::click(),
        );
        painter.circle_filled(center, 90.0, palette.paper.badge);
        painter.circle_stroke(center, 90.0, Stroke::new(4.0, palette.paper.sheet.gamma_multiply(0.9)));
        play_glyph(&painter, center, 38.0, palette.paper.sheet);
        if response.clicked() {
            requests.media = Some(toggle);
        }
    }

    // Transport: round play button, time, track, total, volume.
    let y = footer.center().y;
    let button = play_button(ui, palette, footer, playing && !ended, toggle, requests);

    let font = palette.text_font(12.5);
    let now = Rect::from_min_size(pos2(button.right() + 14.0, footer.top()), vec2(80.0, footer.height()));
    let drawn_now = deco::label_in(ui, now, &clock(position), font.clone(), palette.text_secondary);
    let hint_left = hint(ui, palette, footer, "Shift ← → ±5 s");
    let slider = volume_slider(ui, palette, footer, hint_left - 16.0, state.volume, state.muted, requests);
    let volume = Rect::from_center_size(pos2(slider.left() - 16.0, y), Vec2::splat(16.0));
    mute_button(ui, palette, volume, state.muted, requests);
    let loop_btn = loop_button(ui, palette, footer, volume.left() - 12.0, state.looping, requests);
    let speed = speed_button(ui, palette, footer, loop_btn.left() - 10.0, state.speed, requests);
    let total = Rect::from_min_max(
        pos2(speed.left() - 62.0, footer.top()),
        pos2(speed.left() - 10.0, footer.bottom()),
    );
    deco::label_right(ui, total, &duration.map(clock).unwrap_or_default(), font, palette.text_secondary);

    let track_left = (drawn_now.right() + 12.0).min((total.left() - 14.0).max(drawn_now.right()));
    let track = Rect::from_min_max(pos2(track_left, y - 1.0), pos2((total.left() - 14.0).max(track_left + 1.0), y + 1.0));
    let track_response =
        ui.interact(track.expand2(vec2(0.0, 8.0)), Id::unique("quack-ql-track"), egui::Sense::click_and_drag());
    painter.rect_filled(track, CornerRadius::same(1), palette.separator_strong);
    if let Some(total) = duration.filter(|total| *total > 0) {
        let ratio = (position as f32 / total as f32).clamp(0.0, 1.0);
        let x = track.left() + track.width() * ratio;
        painter.rect_filled(
            Rect::from_min_max(track.min, pos2(x, track.bottom())),
            CornerRadius::same(1),
            palette.text,
        );
        painter.circle_filled(pos2(x, y), 5.0, palette.text);
        if track_response.clicked() || track_response.dragged() {
            if let Some(pointer) = track_response.interact_pointer_pos() {
                let ratio = ((pointer.x - track.left()) / track.width().max(1.0)).clamp(0.0, 1.0);
                requests.media = Some(MediaControl::SeekTo((total as f32 * ratio) as u64));
            }
        }
        if let Some(hover) = track_response.hover_pos() {
            seek_tooltip(ui, palette, track, hover.x, total);
        }
    }
}

fn volume_slider(
    ui: &Ui,
    palette: &Palette,
    footer: Rect,
    right: f32,
    volume: f32,
    muted: bool,
    requests: &mut Requests,
) -> Rect {
    let rect = Rect::from_min_max(pos2(right - 52.0, footer.center().y - 2.0), pos2(right, footer.center().y + 2.0));
    let response = ui.interact(rect.expand2(vec2(4.0, 10.0)), Id::unique("quack-ql-volume-slider"), egui::Sense::click_and_drag());
    let shown = if muted { 0.0 } else { volume.clamp(0.0, 1.0) };
    ui.painter().rect_filled(rect, CornerRadius::same(2), palette.separator_strong);
    let fill_x = rect.left() + rect.width() * shown;
    ui.painter().rect_filled(Rect::from_min_max(rect.min, pos2(fill_x, rect.bottom())), CornerRadius::same(2), palette.text);
    ui.painter().circle_filled(pos2(fill_x, rect.center().y), 4.5, palette.text);
    if response.clicked() || response.dragged() {
        if let Some(pos) = response.interact_pointer_pos() {
            requests.set_volume = Some(((pos.x - rect.left()) / rect.width().max(1.0)).clamp(0.0, 1.0));
        }
    }
    if response.hovered() {
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
    }
    rect
}

fn loop_button(ui: &Ui, palette: &Palette, footer: Rect, right: f32, active: bool, requests: &mut Requests) -> Rect {
    let rect = Rect::from_min_max(pos2(right - 38.0, footer.center().y - 11.0), pos2(right, footer.center().y + 11.0));
    let response = ui.interact(rect, Id::unique("quack-ql-loop"), egui::Sense::click()).on_hover_text(tr!("Loop (L)", "Repetir (L)"));
    response.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, tr!("Loop", "Repetir")));
    if active || response.hovered() {
        ui.painter().rect_filled(rect, CornerRadius::same(5), palette.raised);
    }
    let color = if active || response.hovered() { palette.text } else { palette.text_tertiary };
    deco::label_center(ui, rect, "Loop", palette.medium_font(11.5), color);
    if response.clicked() {
        requests.toggle_loop = true;
    }
    if response.hovered() {
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
    }
    rect
}

fn seek_tooltip(ui: &Ui, palette: &Palette, track: Rect, hover_x: f32, total_ms: u64) {
    let ratio = ((hover_x - track.left()) / track.width().max(1.0)).clamp(0.0, 1.0);
    let ms = (total_ms as f32 * ratio) as u64;
    let label = clock(ms);
    let x = hover_x.clamp(track.left() + 20.0, track.right() - 20.0);
    let pill = Rect::from_center_size(pos2(x, track.top() - 18.0), vec2(46.0, 20.0));
    ui.painter().rect_filled(pill, CornerRadius::same(5), palette.dialog);
    ui.painter().rect_stroke(pill, CornerRadius::same(5), Stroke::new(palette.hairline(), palette.separator_strong), StrokeKind::Inside);
    deco::label_center(ui, pill, &label, palette.text_font(11.0), palette.text);
}

/// The speaker beside the total time: a click turns the sound off or back on.
fn mute_button(ui: &Ui, palette: &Palette, icon: Rect, muted: bool, requests: &mut Requests) {
    let response = ui.interact(icon.expand(6.0), Id::unique("quack-ql-mute"), egui::Sense::click());
    response.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, if muted { tr!("Unmute", "Ativar som") } else { tr!("Mute", "Silenciar") }));
    let color = if response.hovered() { palette.text } else { palette.text_secondary };
    paint(ui.painter(), icon, if muted { Icon::VolumeOff } else { Icon::Volume }, color);
    if response.clicked() {
        requests.toggle_mute = true;
    }
    if response.hovered() {
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
    }
}

/// The speed beside the speaker, ending at `right`: a click steps 1× → 1.5× → 2×.
fn speed_button(ui: &Ui, palette: &Palette, footer: Rect, right: f32, speed: usize, requests: &mut Requests) -> Rect {
    let label = match SPEEDS[speed] {
        rate if rate.fract() == 0.0 => format!("{rate}×"),
        rate => qk_core::lang::decimal(format!("{rate}×")),
    };
    let rect = Rect::from_min_max(pos2(right - 32.0, footer.center().y - 10.0), pos2(right, footer.center().y + 10.0));
    let response = ui.interact(rect, Id::unique("quack-ql-speed"), egui::Sense::click());
    response.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, trf!("Speed {label}", "Velocidade {label}")));
    // Faster than normal stays lit, so it is never forgotten on.
    let color = if response.hovered() || speed != 0 { palette.text } else { palette.text_secondary };
    deco::label_center(ui, rect, &label, palette.medium_font(12.5), color);
    if response.clicked() {
        requests.cycle_speed = true;
    }
    if response.hovered() {
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
    }
    rect
}

/// The round play or pause button at the left of the footer.
fn play_button(
    ui: &Ui,
    palette: &Palette,
    footer: Rect,
    playing: bool,
    toggle: MediaControl,
    requests: &mut Requests,
) -> Rect {
    let painter = ui.painter();
    let button = Rect::from_center_size(pos2(footer.left() + 35.0, footer.center().y), Vec2::splat(34.0));
    let response = ui.interact(button, Id::unique("quack-ql-play"), egui::Sense::click());
    response.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, if playing { tr!("Pause", "Pausar") } else { tr!("Play", "Reproduzir") }));
    painter.circle_filled(button.center(), 17.0, palette.primary_fill);
    if playing {
        paint(
            painter,
            Rect::from_center_size(button.center(), Vec2::splat(14.0)),
            Icon::Pause,
            palette.primary_text,
        );
    } else {
        play_glyph(painter, button.center(), 6.0, palette.primary_text);
    }
    if response.clicked() {
        requests.media = Some(toggle);
    }
    if response.hovered() {
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
    }
    button
}

/// Where playback is, from the player once it runs.
struct Playback {
    playing: bool,
    ended: bool,
    position: u64,
    duration: Option<u64>,
}

fn playback(state: &QuickLookState) -> Option<Playback> {
    let media = state.media.as_ref()?.state();
    Some(Playback {
        playing: media.playing.load(Ordering::Relaxed),
        ended: media.ended.load(Ordering::Relaxed),
        position: *media.position_ms.lock().unwrap_or_else(|e| e.into_inner()),
        duration: *media.duration_ms.lock().unwrap_or_else(|e| e.into_inner()),
    })
}

/// A song: cover, title, artist, the wave lit up to where it plays, and a
/// transport bar under it.
#[allow(clippy::too_many_arguments)]
fn audio_view(
    ui: &Ui,
    palette: &Palette,
    state: &QuickLookState,
    audio: &AudioFacts,
    cover: Option<&egui::TextureHandle>,
    body: Rect,
    footer: Rect,
    requests: &mut Requests,
) {
    let m = &palette.m;
    let painter = ui.painter();
    let play = playback(state);
    let failed = state
        .media_error
        .as_ref()
        .filter(|(path, _)| state.entry.as_ref().map(|e| &e.path) == Some(path))
        .map(|(_, error)| error.clone())
        .or_else(|| {
            state.media.as_ref().and_then(|m| m.state().error.lock().unwrap_or_else(|e| e.into_inner()).clone())
        });
    let duration = play.as_ref().and_then(|p| p.duration).or(audio.duration_ms);
    let position = play.as_ref().map_or(0, |p| if p.ended { duration.unwrap_or(0) } else { p.position });
    let played = duration.filter(|d| *d > 0).map_or(0.0, |d| (position as f32 / d as f32).clamp(0.0, 1.0));

    // Cover and text side by side, centred in the body.
    let width = (body.width() - 56.0).min(m.audio_w);
    let cover_side = m.audio_cover;
    let block = Rect::from_center_size(body.center(), vec2(width, cover_side));
    let art = Rect::from_min_size(block.min, Vec2::splat(cover_side));
    let radius = CornerRadius::same(m.item_radius + 2);
    painter.add(deco::float_shadow(palette, 20, 40).as_shape(art, radius));
    match cover {
        Some(texture) => {
            painter.add(
                egui::epaint::RectShape::filled(art, radius, Color32::WHITE)
                    .with_texture(texture.id(), Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0))),
            );
        }
        None => {
            painter.rect_filled(art, radius, palette.raised);
            paint(painter, Rect::from_center_size(art.center(), Vec2::splat(m.audio_icon)), Icon::Music, palette.text_tertiary);
        }
    }

    let left = art.right() + m.audio_gap;
    let column = Rect::from_min_max(pos2(left, block.top()), block.max);
    let title_font = palette.text_font(m.audio_title);
    let by_font = palette.text_font(13.0);
    let title_h = deco::line(ui, "Ag", title_font.clone(), palette.text, f32::INFINITY).size().y;
    let by_h = deco::line(ui, "Ag", by_font.clone(), palette.text, f32::INFINITY).size().y;
    let text_h = title_h + 4.0 + by_h + m.audio_wave_gap + m.audio_wave_h + m.audio_times_gap + 14.0;
    let mut y = column.center().y - text_h * 0.5;
    let title = Rect::from_min_size(pos2(left, y), vec2(column.width(), title_h));
    deco::label_in(ui, title, &audio.title, title_font, palette.text);
    y += title_h + 4.0;
    if let Some(by) = &audio.by {
        deco::label_in(ui, Rect::from_min_size(pos2(left, y), vec2(column.width(), by_h)), by, by_font, palette.text_tertiary);
    }
    y += by_h + m.audio_wave_gap;

    // The wave: one bar per slice, bright up to where it plays.
    let wave = Rect::from_min_size(pos2(left, y), vec2(column.width(), m.audio_wave_h));
    let bars = audio.peaks.len().max(1);
    let step = wave.width() / bars as f32;
    for (index, peak) in audio.peaks.iter().enumerate() {
        let h = wave.height() * (0.08 + 0.92 * peak.clamp(0.0, 1.0));
        let x = wave.left() + step * index as f32;
        let bar = Rect::from_min_max(
            pos2(x, wave.center().y - h * 0.5),
            pos2(x + (step - 2.0).max(1.0), wave.center().y + h * 0.5),
        );
        let lit = (index as f32 + 0.5) / bars as f32 <= played;
        painter.rect_filled(bar, CornerRadius::same(1), if lit { palette.text } else { palette.separator_strong });
    }
    let wave_response = ui.interact(wave, Id::unique("quack-ql-wave"), egui::Sense::click());
    y = wave.bottom() + m.audio_times_gap;
    let times = Rect::from_min_size(pos2(left, y), vec2(column.width(), 14.0));
    let clock_font = palette.text_font(11.0);
    deco::label_in(ui, times, &clock(position), clock_font.clone(), palette.text_tertiary);
    deco::label_right(ui, times, &duration.map(clock).unwrap_or_default(), clock_font, palette.text_tertiary);
    if let Some(error) = failed {
        let line = Rect::from_min_size(pos2(left, times.bottom() + 12.0), vec2(column.width(), 18.0));
        deco::label_in(ui, line, &trf!("Could not play: {error}", "Não foi possível tocar: {error}"), palette.text_font(12.5), palette.text_tertiary);
    }

    // Transport: round button, track, volume, the key that plays.
    let y = footer.center().y;
    let playing = play.as_ref().is_some_and(|p| p.playing && !p.ended);
    let toggle = if play.as_ref().is_some_and(|p| p.ended) { MediaControl::Restart } else { MediaControl::PlayPause };
    let button = play_button(ui, palette, footer, playing, toggle, requests);
    let hint_left = hint(ui, palette, footer, tr!("Space play · pause", "Espaço tocar · pausar"));
    let slider = volume_slider(ui, palette, footer, hint_left - 16.0, state.volume, state.muted, requests);
    let volume = Rect::from_center_size(pos2(slider.left() - 16.0, y), Vec2::splat(16.0));
    mute_button(ui, palette, volume, state.muted, requests);
    let loop_btn = loop_button(ui, palette, footer, volume.left() - 12.0, state.looping, requests);
    let speed = speed_button(ui, palette, footer, loop_btn.left() - 10.0, state.speed, requests);
    let track = Rect::from_min_max(pos2(button.right() + 14.0, y - 1.5), pos2(speed.left() - 14.0, y + 1.5));
    let track_response =
        ui.interact(track.expand2(vec2(0.0, 8.0)), Id::unique("quack-ql-track"), egui::Sense::click_and_drag());
    painter.rect_filled(track, CornerRadius::same(2), palette.raised);
    let x = track.left() + track.width() * played;
    painter.rect_filled(Rect::from_min_max(track.min, pos2(x, track.bottom())), CornerRadius::same(2), palette.text);
    painter.circle_filled(pos2(x, y), 5.5, palette.text);

    // A click on the wave or the track jumps there.
    if let Some(total) = duration.filter(|total| *total > 0 && state.media.is_some()) {
        for (response, area) in [(wave_response, wave), (track_response.clone(), track)] {
            if let Some(pointer) = (response.clicked() || response.dragged()).then(|| response.interact_pointer_pos()).flatten() {
                let ratio = ((pointer.x - area.left()) / area.width().max(1.0)).clamp(0.0, 1.0);
                requests.media = Some(MediaControl::SeekTo((total as f32 * ratio) as u64));
            }
        }
        if let Some(hover) = track_response.hover_pos() {
            seek_tooltip(ui, palette, track, hover.x, total);
        }
    }
}

/// "48 kHz", "44.1 kHz".
fn rate(hz: u32) -> String {
    let tenths = (hz + 50) / 100;
    if tenths.is_multiple_of(10) { format!("{} kHz", tenths / 10) } else { qk_core::lang::decimal(format!("{}.{} kHz", tenths / 10, tenths % 10)) }
}

fn play_glyph(painter: &egui::Painter, center: egui::Pos2, size: f32, color: Color32) {
    painter.add(egui::Shape::convex_polygon(
        vec![
            pos2(center.x - size * 0.45, center.y - size * 0.75),
            pos2(center.x - size * 0.45, center.y + size * 0.75),
            pos2(center.x + size * 0.8, center.y),
        ],
        color,
        Stroke::NONE,
    ));
}

/// "0:42", "12:03", "1:02:03".
fn clock(ms: u64) -> String {
    let total = ms / 1000;
    let (hours, minutes, seconds) = (total / 3600, (total / 60) % 60, total % 60);
    if hours > 0 { format!("{hours}:{minutes:02}:{seconds:02}") } else { format!("{minutes}:{seconds:02}") }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn offscreen_unicode_width_matches_the_original_full_layout_on_open() {
        let ctx = egui::Context::default();
        crate::theme::apply(&ctx, crate::theme::Look::from_config(&qk_core::Config::default()));
        let mut output = ctx.run_ui(egui::RawInput::default(), |ui| {
            for scale in [1.0, 1.5] {
                let mut palette = Palette::new(true);
                palette.text_scale *= scale;
                for longest in ["中文漢字".repeat(120), "a\u{301}".repeat(240), "a\u{301}\t**e\u{301}**".repeat(80), "x\u{7f}".repeat(120)] {
                    let text: Arc<str> = Arc::from(format!("{}\n{longest}", "short\n".repeat(200)));
                    let actual = text_layout(ui, &palette, &text, Lang::Plain);
                    // 7e3aa30 measured every styled line before drawing any rows.
                    let expected = text.lines().map(|line| ui.fonts_mut(|f| f.layout_job(styled_line(&palette, line, Lang::Plain, ""))).size().x)
                        .fold(0.0, f32::max) + actual.gutter + 22.0;
                    assert_eq!(f32::from_bits(actual.width.load(Ordering::Relaxed)), expected, "offscreen line at scale {scale}: {longest:?}");
                }
            }
        });
        output.textures_delta.clear();
    }

    #[test]
    fn text_index_matches_lines_and_rebuilds_for_content_font_and_scale() {
        let ctx = egui::Context::default();
        crate::theme::apply(&ctx, crate::theme::Look::from_config(&qk_core::Config::default()));
        let mut output = ctx.run_ui(egui::RawInput::default(), |ui| {
                let palette = Palette::new(true);
                let text: Arc<str> = Arc::from("a\r\n\n中文 **ação**\nlast\r");
                let first = text_layout(ui, &palette, &text, Lang::Plain);
                assert!(Arc::ptr_eq(&first.text, &text), "retain the preview text without copying it");
                assert_eq!(first.lines.iter().map(|r| &first.text[r.clone()]).collect::<Vec<_>>(), text.lines().collect::<Vec<_>>());
                assert!(Arc::ptr_eq(&first, &text_layout(ui, &palette, &text, Lang::Plain)));
                let same_content: Arc<str> = Arc::from(text.as_ref());
                assert!(!Arc::ptr_eq(&first, &text_layout(ui, &palette, &same_content, Lang::Plain)), "a different preview allocation invalidates the cache");
                let mut scaled = palette;
                scaled.text_scale *= 1.5;
                let bigger = text_layout(ui, &scaled, &text, Lang::Plain);
                assert!(!Arc::ptr_eq(&first, &bigger));
                assert!(f32::from_bits(bigger.width.load(Ordering::Relaxed)) > f32::from_bits(first.width.load(Ordering::Relaxed)));
                scaled.ppp = 2.0;
                assert!(!Arc::ptr_eq(&bigger, &text_layout(ui, &scaled, &text, Lang::Plain)));
                assert_eq!(text_layout(ui, &palette, &Arc::from(""), Lang::Plain).lines.len(), 0);
                assert_eq!(text_layout(ui, &palette, &Arc::from("new\ntext"), Lang::Plain).lines.len(), 2);
        });
        output.textures_delta.clear();
    }
    use super::{clock, rate};

    #[test]
    fn zoom_keeps_the_point_under_the_pointer_and_never_uncovers_the_body() {
        let body = Rect::from_min_size(pos2(0.0, 0.0), vec2(800.0, 600.0));
        let fitted = Rect::from_center_size(body.center(), vec2(800.0, 400.0));
        let mut zoom = Zoom::default();
        let anchor = pos2(600.0, 300.0);
        // The picture's point under the pointer, as a fraction of its rect.
        let at = |zoom: &Zoom| {
            let rect = Rect::from_center_size(fitted.center() + zoom.pan, fitted.size() * zoom.level);
            (anchor - rect.min) / rect.size()
        };
        let before = at(&zoom);
        zoom_to(&mut zoom, fitted, 3.0, anchor);
        clamp_pan(&mut zoom, fitted, body);
        assert!((at(&zoom) - before).length() < 1e-4);

        // Dragged far past the edge, it stops where the picture's edge meets the body's.
        zoom.pan = vec2(5000.0, -5000.0);
        clamp_pan(&mut zoom, fitted, body);
        assert_eq!(zoom.pan, vec2(800.0 * 3.0 / 2.0 - 400.0, -(400.0 * 3.0 / 2.0 - 300.0)));

        // A side that fits stays centered.
        zoom_to(&mut zoom, fitted, 1.2, anchor);
        clamp_pan(&mut zoom, fitted, body);
        assert_eq!(zoom.pan.y, 0.0);
    }

    #[test]
    fn rate_reads_in_kilohertz() {
        assert_eq!(rate(48_000), "48 kHz");
        assert_eq!(rate(44_100), "44.1 kHz");
        assert_eq!(rate(22_050), "22.1 kHz");
        assert_eq!(rate(11_025), "11 kHz");
    }

    #[test]
    fn clock_reads_like_a_player() {
        assert_eq!(clock(42_000), "0:42");
        assert_eq!(clock(723_000), "12:03");
        assert_eq!(clock(3_723_000), "1:02:03");
    }

    #[test]
    fn styled_line_handles_unicode_case_fold_search_without_panic() {
        let palette = Palette::new(true);
        let job = styled_line(&palette, "let x = \"İstanbül café\"; // CAFÉ", Lang::Rust, "café");
        let joined: String = job.sections.iter().map(|s| &job.text[s.byte_range.start.0..s.byte_range.end.0]).collect();
        assert_eq!(joined, "let x = \"İstanbül café\"; // CAFÉ");
        let highlighted = job.sections.iter().filter(|s| s.format.background == palette.selection).count();
        assert_eq!(highlighted, 2);
    }

    #[test]
    fn speed_and_mute_render_while_video_is_still_loading() {
        let ctx = egui::Context::default();
        crate::theme::apply(&ctx, crate::theme::Look::from_config(&qk_core::Config::default()));
        let palette = Palette::new(true);
        let mut state = QuickLookState::default();
        let (_tx, rx) = std::sync::mpsc::channel();
        state.pending = Some((PathBuf::from("/tmp/clip.mp4"), rx));

        let body = Rect::from_min_size(pos2(0.0, 0.0), vec2(600.0, 340.0));
        let footer = Rect::from_min_size(pos2(0.0, 340.0), vec2(600.0, 60.0));
        let mut requests = Requests::default();
        let mut speed_center = pos2(0.0, 0.0);
        let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
            video(ui, &palette, &mut state, body, footer, &mut requests);
            let hint_left = hint(ui, &palette, footer, "Shift ← → ±5 s");
            let slider = Rect::from_min_max(pos2(hint_left - 16.0 - 52.0, footer.center().y - 2.0), pos2(hint_left - 16.0, footer.center().y + 2.0));
            let volume = Rect::from_center_size(pos2(slider.left() - 16.0, footer.center().y), Vec2::splat(16.0));
            let loop_btn = Rect::from_min_max(pos2(volume.left() - 12.0 - 38.0, footer.center().y - 11.0), pos2(volume.left() - 12.0, footer.center().y + 11.0));
            speed_center = Rect::from_min_max(
                pos2(loop_btn.left() - 10.0 - 32.0, footer.center().y - 10.0),
                pos2(loop_btn.left() - 10.0, footer.center().y + 10.0),
            ).center();
        });
        out.textures_delta.clear();

        let click = |pressed: bool| egui::RawInput {
            events: vec![
                egui::Event::PointerMoved(speed_center),
                egui::Event::PointerButton {
                    pos: speed_center,
                    button: egui::PointerButton::Primary,
                    pressed,
                    modifiers: egui::Modifiers::NONE,
                },
            ],
            ..Default::default()
        };
        let mut out = ctx.run_ui(click(true), |ui| {
            video(ui, &palette, &mut state, body, footer, &mut requests);
        });
        out.textures_delta.clear();
        let mut out = ctx.run_ui(click(false), |ui| {
            video(ui, &palette, &mut state, body, footer, &mut requests);
        });
        out.textures_delta.clear();

        assert!(requests.cycle_speed, "clicking speed button while loading must queue a rate change");
        state.cycle_speed();
        state.toggle_mute();
        assert_eq!(SPEEDS[state.speed], 1.5);
        assert!(state.muted);
    }
}
