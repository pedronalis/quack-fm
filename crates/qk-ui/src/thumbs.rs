//! Thumbnails as the views draw them. Pixels come from the thumbnail worker
//! (`qk_media::thumb`); text files arrive as an excerpt and are drawn here as
//! a page, a sheet or a code card. Folders and archives are drawn, not loaded.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::SystemTime;

use egui::{
    Color32, ColorImage, CornerRadius, FontId, Painter, Rect, Stroke, TextureHandle, TextureId, Vec2, pos2, vec2,
};

use qk_core::{Entry, EntryKind};
use qk_media::thumb::{ThumbEvent, ThumbRequest, ThumbSize, ThumbSource, source_for};

use crate::icons;
use crate::theme::Palette;

enum Body {
    Picture { image: Option<ColorImage>, texture: Option<TextureHandle>, length_ms: Option<u64> },
    Text(String),
    /// The photos of a folder; their pictures are slots of their own.
    Folder(Arc<[(PathBuf, SystemTime)]>),
    Failed,
}

struct Slot {
    mtime: SystemTime,
    size: ThumbSize,
    body: Body,
    /// Frame counter of the last draw, for least-recently-used eviction.
    used: u64,
}

/// Decoded thumbnails, most recent last, and what the views asked for this frame.
#[derive(Default)]
pub struct ThumbCache {
    slots: HashMap<PathBuf, Slot>,
    clock: u64,
    /// The mtime and requested size each path had when it was asked for; an
    /// answer is filed under it, so a file that changed meanwhile or upgraded
    /// from Normal to Large is asked again / kept.
    requested: HashMap<PathBuf, (SystemTime, ThumbSize)>,
    seen: Vec<ThumbRequest>,
    seen_index: HashMap<PathBuf, usize>,
    // Stable owned paths, reused until the next screen.
    spare: Vec<ThumbRequest>,
    spare_index: HashMap<PathBuf, usize>,
    sent: Vec<ThumbRequest>,
}

/// Thumbnails kept at once: a few screens of a large folder.
const CAPACITY: usize = 400;

impl ThumbCache {
    /// A video's length, once its thumbnail has come back with it.
    pub fn length_ms(&self, path: &std::path::Path, mtime: Option<SystemTime>) -> Option<u64> {
        match self.slots.get(path) {
            Some(Slot { mtime: at, body: Body::Picture { length_ms, .. }, .. }) if Some(*at) == mtime => {
                *length_ms
            }
            _ => None,
        }
    }

    /// Records a worker's answer, unless it is for a version of the file that
    /// is no longer the one on screen.
    pub fn fill(&mut self, event: ThumbEvent) {
        let (path, mtime, size, body) = match event {
            ThumbEvent::Ready(ready) => (
                ready.path,
                ready.mtime,
                ready.size,
                Body::Picture { image: Some(ready.image), texture: None, length_ms: ready.length_ms },
            ),
            ThumbEvent::Text { path, mtime, excerpt } => (path, mtime, ThumbSize::Large, Body::Text(excerpt)),
            ThumbEvent::Folder { path, mtime, photos } => (path, mtime, ThumbSize::Large, Body::Folder(photos)),
            ThumbEvent::Failed(failed) if failed.transient => {
                // No slot: the next time the screen changes, it is asked again.
                if self.requested.get(&failed.path).is_some_and(|(m, _)| *m == failed.mtime) {
                    self.requested.remove(&failed.path);
                    self.sent.retain(|r| r.path != failed.path);
                }
                return;
            }
            ThumbEvent::Failed(failed) => (failed.path, failed.mtime, ThumbSize::Large, Body::Failed),
        };
        let Some(&(req_mtime, req_size)) = self.requested.get(&path) else {
            return;
        };
        if req_mtime != mtime {
            return;
        }
        // Keep the slot upgraded, and only clear `requested` once the delivered
        // size satisfies the requested size (or it permanently failed).
        let is_permanent_fail = matches!(body, Body::Failed);
        if size >= req_size || is_permanent_fail {
            self.requested.remove(&path);
        }
        self.clock += 1;
        self.slots.insert(path, Slot { mtime, size, body, used: self.clock });
        if self.slots.len() > CAPACITY {
            // Drop the eighth that was drawn longest ago; textures go with them.
            // Never what the last frame drew: it would be asked for again at once.
            let off_screen = self.slots.iter().filter(|(path, _)| !self.spare_index.contains_key(*path));
            let mut ages: Vec<(u64, PathBuf)> = off_screen.map(|(p, s)| (s.used, p.clone())).collect();
            ages.sort_unstable_by_key(|(used, _)| *used);
            for (_, old) in ages.into_iter().take(CAPACITY / 8) {
                self.slots.remove(&old);
            }
        }
    }

    /// What the views drew this frame and has no thumbnail yet, in drawing
    /// order. `Some` only when that list changed; an empty list clears the
    /// worker's queue.
    pub fn take_wanted(&mut self) -> Option<Vec<ThumbRequest>> {
        self.spare_index.clear();
        std::mem::swap(&mut self.seen_index, &mut self.spare_index);
        let same = self.seen.iter()
            .filter(|r| self.slots.get(&r.path).is_none_or(|slot| !slot.answers(r)))
            .eq(self.sent.iter());
        if same {
            self.spare.clear();
            std::mem::swap(&mut self.seen, &mut self.spare);
            return None;
        }
        let wanted: Vec<_> = self.seen.iter()
            .filter(|r| self.slots.get(&r.path).is_none_or(|slot| !slot.answers(r)))
            .cloned().collect();
        self.spare.clear();
        std::mem::swap(&mut self.seen, &mut self.spare);
        // Answers for what left the screen are dropped: the disk cache keeps them.
        self.requested = wanted.iter().map(|r| (r.path.clone(), (r.mtime, r.size))).collect();
        self.sent = wanted.clone();
        Some(wanted)
    }

    fn note(&mut self, entry: &Entry, size: ThumbSize) -> Option<SystemTime> {
        // Files (and links, which the worker follows and checks): never a pipe
        // or a device.
        if !matches!(entry.kind, EntryKind::File | EntryKind::Symlink) {
            return None;
        }
        let mtime = entry.mtime?;
        source_for(&entry.path)?;
        self.ask(&entry.path, mtime, size);
        Some(mtime)
    }

    fn ask(&mut self, path: &Path, mtime: SystemTime, size: ThumbSize) {
        if let Some(&index) = self.seen_index.get(path) {
            self.seen[index].size = self.seen[index].size.max(size);
        } else {
            let (key, request) = if let Some((key, index)) = self.spare_index.remove_entry(path) {
                let path = std::mem::take(&mut self.spare[index].path);
                (key, ThumbRequest { path, mtime, size })
            } else {
                (path.to_path_buf(), ThumbRequest { path: path.to_path_buf(), mtime, size })
            };
            self.seen_index.insert(key, self.seen.len());
            self.seen.push(request);
        }
    }

    /// The photos that stick out of a folder's icon, as textures and their
    /// sizes. None until every one of them came back, so the icon changes once.
    pub fn folder_photos(&mut self, ctx: &egui::Context, folder: &Entry, size: ThumbSize) -> [Option<(TextureId, Vec2)>; 2] {
        let mut pictures = [None; 2];
        let Some(mtime) = folder.mtime else { return pictures };
        self.ask(&folder.path, mtime, ThumbSize::Normal);
        let Some(Slot { body: Body::Folder(photos), .. }) = self.current(&folder.path, mtime) else { return pictures };
        let photos = photos.clone();
        let mut waiting = false;
        for (picture, (path, mtime)) in pictures.iter_mut().zip(photos.iter()) {
            self.ask(path, *mtime, size);
            waiting |= self.current(path, *mtime).is_none();
            if let Some(Art::Picture(texture, _)) = self.drawn(ctx, path, *mtime) {
                *picture = Some((texture.id(), texture.size_vec2()));
            }
        }
        if waiting { [None; 2] } else { pictures }
    }

    fn art(&mut self, ctx: &egui::Context, entry: &Entry, size: ThumbSize) -> Option<Art<'_>> {
        let mtime = self.note(entry, size)?;
        self.drawn(ctx, &entry.path, mtime)
    }

    /// The slot of this version of the file, marked as just drawn.
    fn current(&mut self, path: &Path, mtime: SystemTime) -> Option<&mut Slot> {
        self.clock += 1;
        // A smaller picture still beats an icon while the larger one decodes.
        let slot = self.slots.get_mut(path).filter(|slot| slot.mtime == mtime)?;
        slot.used = self.clock;
        Some(slot)
    }

    fn drawn(&mut self, ctx: &egui::Context, path: &Path, mtime: SystemTime) -> Option<Art<'_>> {
        let slot = self.current(path, mtime)?;
        match &mut slot.body {
            Body::Picture { image, texture, length_ms } => {
                if texture.is_none() {
                    let image = image.take()?;
                    *texture = Some(ctx.load_texture(
                        format!("quack-thumb-{}", path.display()),
                        image,
                        egui::TextureOptions::LINEAR,
                    ));
                }
                Some(Art::Picture(texture.as_ref()?, *length_ms))
            }
            Body::Text(text) => Some(Art::Text(text)),
            Body::Folder(_) | Body::Failed => None,
        }
    }
}

impl Slot {
    /// Whether this slot already satisfies `request`.
    fn answers(&self, request: &ThumbRequest) -> bool {
        let big_enough = match self.body {
            Body::Picture { .. } => self.size >= request.size,
            _ => true,
        };
        self.mtime == request.mtime && big_enough
    }
}

enum Art<'a> {
    Picture(&'a TextureHandle, Option<u64>),
    Text(&'a str),
}

/// Draws a folder's art in `area`, with its photos sticking out if it has any
/// and no symbol of its own.
pub fn paint_folder(ui: &egui::Ui, cache: &mut ThumbCache, folder: &Entry, area: Rect) {
    if crate::art::for_entry(ui.ctx(), folder) == crate::art::Art::Folder(crate::art::Folder::Plain) {
        let side = area.width() * ui.ctx().pixels_per_point();
        let photos = cache.folder_photos(ui.ctx(), folder, ThumbSize::for_side(side));
        if photos.iter().any(Option::is_some) {
            return crate::art::paint_folder_with(ui.painter(), area, photos);
        }
    }
    crate::art::paint_entry(ui.painter(), area, folder);
}

/// Draws the thumbnail of `entry` inside `area`. False when there is none (yet)
/// and the caller should draw the icon. `mini` is the list's 26 px slot.
pub fn paint(
    ui: &egui::Ui,
    palette: &Palette,
    cache: &mut ThumbCache,
    entry: &Entry,
    area: Rect,
    mini: bool,
) -> bool {
    if !area.is_positive() || entry.kind == EntryKind::Dir {
        return false;
    }
    let painter = ui.painter();
    // Archives have no picture of their own: their type icon stands in. A
    // comic's is its first page.
    if is_archive(&entry.path) && source_for(&entry.path) != Some(ThumbSource::Comic) {
        return false;
    }
    // As many pixels as the picture takes on screen, at least the list's.
    let side = area.width().max(area.height()) * ui.ctx().pixels_per_point();
    let size = if mini { ThumbSize::for_side(side) } else { ThumbSize::for_side(side).max(ThumbSize::Large) };
    match cache.art(ui.ctx(), entry, size) {
        Some(Art::Picture(texture, length_ms)) => {
            let rect = fit(area, texture.size_vec2());
            if source_for(&entry.path) != Some(ThumbSource::Svg) {
                shadow(painter, palette, rect, mini);
            }
            painter.image(
                texture.id(),
                rect,
                Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)),
                Color32::WHITE,
            );
            if let Some(ms) = length_ms.filter(|_| !mini) {
                video_badge(painter, palette, rect, ms);
            }
            true
        }
        // An empty page or card says nothing: the type's art does.
        Some(Art::Text(text)) if text.trim().is_empty() => false,
        Some(Art::Text(text)) => {
            let ext = extension(&entry.path);
            match ext.as_str() {
                "csv" | "tsv" => {
                    sheet(painter, palette, area, text, if ext == "tsv" { '\t' } else { ',' }, mini)
                }
                "txt" | "log" => page(painter, palette, area, text, mini),
                // At 26 px a code card is a dark block; the language icon says more.
                _ if mini => return false,
                _ => code_card(painter, palette, area, text, icons::icon_for(entry)),
            }
            true
        }
        None => false,
    }
}

fn extension(path: &Path) -> String {
    path.extension().map(|e| e.to_string_lossy().to_ascii_lowercase()).unwrap_or_default()
}

fn is_archive(path: &Path) -> bool {
    path.file_name().is_some_and(qk_core::is_archive)
}

/// The largest rect with `size`'s proportions inside `area`, centered.
fn fit(area: Rect, size: Vec2) -> Rect {
    let scale = (area.width() / size.x.max(1.0)).min(area.height() / size.y.max(1.0));
    Rect::from_center_size(area.center(), size * scale)
}

fn shadow(painter: &Painter, palette: &Palette, rect: Rect, mini: bool) {
    let (offset, blur) = if mini { (1, 3) } else { (3, 8) };
    let shadow = egui::epaint::Shadow { offset: [0, offset], blur, spread: 0, color: palette.paper.shadow };
    painter.add(shadow.as_shape(rect, CornerRadius::same(1)));
}

/// Play mark in the middle, running time at the bottom right.
fn video_badge(painter: &Painter, palette: &Palette, rect: Rect, ms: u64) {
    let s = rect.width() / 320.0;
    let center = rect.center();
    painter.circle(
        center,
        25.0 * s,
        palette.paper.badge,
        Stroke::new(1.5 * s.max(0.7), palette.paper.code_text.gamma_multiply(0.75)),
    );
    let tip = 9.0 * s;
    painter.add(egui::Shape::convex_polygon(
        vec![
            pos2(center.x - tip * 0.8, center.y - tip * 1.4),
            pos2(center.x - tip * 0.8, center.y + tip * 1.4),
            pos2(center.x + tip * 1.6, center.y),
        ],
        palette.paper.code_text,
        Stroke::NONE,
    ));
    let total = ms / 1000;
    let label = if total >= 3600 {
        format!("{}:{:02}:{:02}", total / 3600, total / 60 % 60, total % 60)
    } else {
        format!("{}:{:02}", total / 60, total % 60)
    };
    let font = palette.medium_font(13.0 * s);
    let galley = painter.layout_no_wrap(label, font, palette.paper.code_text);
    let pill_w = (galley.size().x + 12.0 * s).max(46.0 * s);
    let pill = Rect::from_min_size(
        pos2(rect.right() - pill_w - 10.0 * s, rect.bottom() - 36.0 * s),
        vec2(pill_w, 22.0 * s),
    );
    painter.rect_filled(pill, CornerRadius::same((5.0 * s) as u8), palette.paper.badge_label);
    painter.galley(
        pos2(pill.center().x - galley.size().x * 0.5, pill.center().y - galley.size().y * 0.5),
        galley,
        palette.paper.code_text,
    );
}

/// Very small drawings get bars instead of letters.
const MIN_TEXT: f32 = 3.5;

fn text_or_bar(painter: &Painter, at: egui::Pos2, text: &str, font: FontId, color: Color32, max_x: f32) {
    let size = font.size;
    if size < MIN_TEXT {
        let width = (text.chars().count() as f32 * size * 0.6).min(max_x - at.x);
        if width > 0.0 {
            let bar = Rect::from_min_size(pos2(at.x, at.y - size * 0.7), vec2(width, (size * 0.5).max(0.8)));
            painter.rect_filled(bar, CornerRadius::ZERO, color.gamma_multiply(0.8));
        }
        return;
    }
    let capped: String = if text.len() > 160 * 4 || text.chars().nth(160).is_some() {
        text.chars().take(160).collect()
    } else {
        text.to_string()
    };
    let galley = painter.layout_no_wrap(capped, font, color);
    let clip = Rect::from_min_max(pos2(at.x, at.y - size * 1.2), pos2(max_x, at.y + size));
    painter.with_clip_rect(clip).galley(pos2(at.x, at.y - galley.size().y * 0.78), galley, color);
}

/// Markdown and code: a dark card with the language's mark on top and the line
/// numbers of non-empty lines.
fn code_card(painter: &Painter, palette: &Palette, area: Rect, text: &str, icon: icons::Icon) {
    let rect = fit(area, vec2(300.0, 210.0));
    let s = rect.width() / 300.0;
    let paper = palette.paper;
    shadow(painter, palette, rect, false);
    painter.rect_filled(rect, CornerRadius::same((10.0 * s).round() as u8), paper.code);
    let mark = Rect::from_center_size(pos2(rect.right() - 30.0 * s, rect.top() + 26.0 * s), Vec2::splat(30.0 * s));
    icons::paint(painter, mark, icon, paper.code_text.gamma_multiply(0.7));
    let mut y = 62.0;
    for (number, line) in text.lines().enumerate() {
        if line.trim().is_empty() {
            continue;
        }
        if y > 196.0 {
            break;
        }
        let base = rect.top() + y * s;
        let gutter = (number + 1).to_string();
        let font = palette.mono_font(13.0 * s);
        let gutter_x = rect.left() + 24.0 * s - gutter.len() as f32 * 7.8 * s;
        text_or_bar(painter, pos2(gutter_x, base), &gutter, font.clone(), paper.code_gutter, rect.right());
        let trimmed = line.trim_start();
        let (font, color) = if trimmed.starts_with('#') {
            (palette.mono_medium_font(13.0 * s), paper.code_head)
        } else if trimmed.starts_with('>') || trimmed.starts_with("//") {
            (font, paper.code_gutter)
        } else {
            (font, paper.code_text)
        };
        text_or_bar(painter, pos2(rect.left() + 38.0 * s, base), line, font, color, rect.right() - 10.0 * s);
        y += 22.0;
    }
}

/// CSV: a sheet with a dark header row and banded rows.
fn sheet(painter: &Painter, palette: &Palette, area: Rect, text: &str, separator: char, mini: bool) {
    let rect = fit(area, vec2(320.0, 210.0));
    let s = rect.width() / 320.0;
    let paper = palette.paper;
    shadow(painter, palette, rect, mini);
    painter.rect_filled(rect, CornerRadius::ZERO, paper.sheet);
    painter.rect_filled(
        Rect::from_min_size(rect.min, vec2(rect.width(), 28.0 * s)),
        CornerRadius::ZERO,
        paper.ink,
    );
    let columns = [12.0, 92.0, 168.0, 246.0];
    for (row, line) in text.lines().take(8).enumerate() {
        let top = if row == 0 { 0.0 } else { 28.0 + (row - 1) as f32 * 26.0 };
        if top + 18.0 > 210.0 {
            break;
        }
        if row > 0 && row % 2 == 0 {
            let band =
                Rect::from_min_size(pos2(rect.left(), rect.top() + top * s), vec2(rect.width(), 26.0 * s));
            painter.rect_filled(band, CornerRadius::ZERO, paper.zebra);
        }
        let base = rect.top() + (top + if row == 0 { 18.0 } else { 17.0 }) * s;
        let (font, color) = if row == 0 {
            (palette.mono_medium_font(11.5 * s), paper.sheet)
        } else {
            (palette.mono_font(11.5 * s), paper.ink)
        };
        for (cell, x) in line.split(separator).zip(columns) {
            let right = rect.left() + (x + 74.0) * s;
            text_or_bar(
                painter,
                pos2(rect.left() + x * s, base),
                cell.trim(),
                font.clone(),
                color,
                right.min(rect.right()),
            );
        }
    }
}

/// Plain text: a light page, first line a little heavier.
fn page(painter: &Painter, palette: &Palette, area: Rect, text: &str, mini: bool) {
    let rect = fit(area, vec2(210.0, 260.0));
    let s = rect.width() / 210.0;
    let paper = palette.paper;
    shadow(painter, palette, rect, mini);
    painter.rect_filled(rect, CornerRadius::ZERO, paper.sheet);
    for (index, line) in text.lines().enumerate() {
        let y = 32.0 + index as f32 * 22.0;
        if y > 244.0 {
            break;
        }
        let font = if index == 0 { palette.mono_medium_font(11.5 * s) } else { palette.mono_font(11.5 * s) };
        let at = pos2(rect.left() + 16.0 * s, rect.top() + y * s);
        text_or_bar(painter, at, line, font, paper.ink, rect.right() - 12.0 * s);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use qk_media::thumb::{ThumbFailed, ThumbReady};
    use std::time::Duration;

    const L: ThumbSize = ThumbSize::Large;

    fn entry(path: &str, mtime: SystemTime) -> Entry {
        let mut entry = Entry::new(Path::new(path).file_name().unwrap().into(), path.into(), EntryKind::File);
        entry.mtime = Some(mtime);
        entry
    }

    fn picture(path: &str, mtime: SystemTime, size: ThumbSize) -> ThumbEvent {
        ThumbEvent::Ready(ThumbReady {
            path: path.into(),
            mtime,
            size,
            image: ColorImage::filled([4, 4], Color32::WHITE),
            length_ms: None,
        })
    }

    #[test]
    fn a_folder_shows_its_photos_once_all_came_back() {
        let (ctx, mut cache) = (egui::Context::default(), ThumbCache::default());
        let now = SystemTime::UNIX_EPOCH;
        let mut folder = entry("/f/trip", now);
        folder.kind = EntryKind::Dir;
        let wanted = |cache: &mut ThumbCache| cache.take_wanted().unwrap_or_default().iter().map(|r| r.path.clone()).collect::<Vec<_>>();
        let shown = |cache: &mut ThumbCache, folder: &Entry| cache.folder_photos(&ctx, folder, L).iter().flatten().count();
        assert_eq!(shown(&mut cache, &folder), 0);
        assert_eq!(wanted(&mut cache), [Path::new("/f/trip")]);
        let photos: Arc<[_]> = [("/f/trip/a.jpg".into(), now), ("/f/trip/b.jpg".into(), now)].into();
        cache.fill(ThumbEvent::Folder { path: "/f/trip".into(), mtime: now, photos });
        assert_eq!(shown(&mut cache, &folder), 0);
        assert_eq!(wanted(&mut cache), [Path::new("/f/trip/a.jpg"), Path::new("/f/trip/b.jpg")]);
        cache.fill(picture("/f/trip/a.jpg", now, L));
        assert_eq!(shown(&mut cache, &folder), 0);
        assert_eq!(wanted(&mut cache), [Path::new("/f/trip/b.jpg")]);
        // One that cannot be read leaves the other alone on the icon.
        cache.fill(ThumbEvent::Failed(ThumbFailed { path: "/f/trip/b.jpg".into(), mtime: now, transient: false }));
        assert_eq!(shown(&mut cache, &folder), 1);
        assert!(wanted(&mut cache).is_empty());
        // A file put in or taken out makes the folder new.
        folder.mtime = Some(now + Duration::from_secs(1));
        assert_eq!(shown(&mut cache, &folder), 0);
        assert_eq!(wanted(&mut cache), [Path::new("/f/trip")]);
    }

    #[test]
    fn a_screen_with_more_pictures_than_the_limit_keeps_them_all() {
        let mut cache = ThumbCache::default();
        let now = SystemTime::UNIX_EPOCH;
        let screen = |folder: &str| (0..CAPACITY + 50).map(|n| entry(&format!("/{folder}/{n}.png"), now)).collect::<Vec<_>>();
        for folder in ["first", "second"] {
            let entries = screen(folder);
            entries.iter().for_each(|e| { cache.note(e, L); });
            assert_eq!(cache.take_wanted().unwrap().len(), entries.len());
            entries.iter().for_each(|e| cache.fill(picture(e.path.to_str().unwrap(), now, L)));
            entries.iter().for_each(|e| { cache.note(e, L); });
            assert!(cache.take_wanted().is_some_and(|w| w.is_empty()), "nothing is asked for twice");
        }
        assert!(cache.slots.len() < 2 * CAPACITY, "what left the screen goes");
    }

    #[test]
    fn repeated_frames_reuse_paths_and_keep_drawing_order_and_max_size() {
        let mut cache = ThumbCache::default();
        let a = entry("/f/a.png", SystemTime::UNIX_EPOCH);
        let b = entry("/f/b.jpg", SystemTime::UNIX_EPOCH);
        cache.note(&a, ThumbSize::Normal);
        cache.note(&b, L);
        cache.note(&a, ThumbSize::XLarge);
        assert_eq!(cache.take_wanted().unwrap().iter().map(|r| (&r.path, r.size)).collect::<Vec<_>>(), vec![(&a.path, ThumbSize::XLarge), (&b.path, L)]);
        let path_address = cache.spare[0].path.as_os_str().as_encoded_bytes().as_ptr();
        cache.note(&a, ThumbSize::Normal);
        cache.note(&b, L);
        cache.note(&a, ThumbSize::XLarge);
        assert_eq!(cache.seen[0].path.as_os_str().as_encoded_bytes().as_ptr(), path_address);
        assert!(cache.take_wanted().is_none());
        // Reordering is a new queue; duplicate stage/strip draws stay deduplicated.
        cache.note(&b, L);
        cache.note(&a, L);
        let changed = cache.take_wanted().unwrap();
        assert_eq!(changed[0].path, b.path);
        assert_eq!(changed[1].size, L);
        // A new version updates the reused path rather than keeping the old stamp.
        let mut newer = a.clone();
        newer.mtime = Some(SystemTime::UNIX_EPOCH + Duration::from_secs(1));
        cache.note(&newer, L);
        let changed = cache.take_wanted().unwrap();
        assert_eq!(changed[0].mtime, newer.mtime.unwrap());
        assert_eq!(cache.take_wanted(), Some(Vec::new()));
    }

    #[test]
    fn asks_for_what_was_drawn_once_and_stops_when_it_arrives() {
        let ctx = egui::Context::default();
        let mut cache = ThumbCache::default();
        let now = SystemTime::UNIX_EPOCH + Duration::from_secs(100);
        let photo = entry("/f/a.png", now);
        let notes = entry("/f/b.md", now);
        let other = entry("/f/c.bin", now);
        for e in [&photo, &notes, &other] {
            let _ = cache.art(&ctx, e, L);
        }
        let wanted = cache.take_wanted().expect("first list");
        assert_eq!(
            wanted.iter().map(|r| r.path.to_str().unwrap()).collect::<Vec<_>>(),
            ["/f/a.png", "/f/b.md"]
        );
        // Same screen, same list: nothing new to send.
        let _ = cache.art(&ctx, &photo, L);
        let _ = cache.art(&ctx, &notes, L);
        assert!(cache.take_wanted().is_none());

        cache.fill(picture("/f/a.png", now, L));
        cache.fill(ThumbEvent::Failed(ThumbFailed { path: "/f/b.md".into(), mtime: now, transient: false }));
        assert!(matches!(cache.art(&ctx, &photo, L), Some(Art::Picture(..))));
        assert!(cache.art(&ctx, &notes, L).is_none());
        assert_eq!(cache.take_wanted(), Some(Vec::new()));
    }

    #[test]
    fn an_answer_for_an_older_version_is_dropped() {
        let ctx = egui::Context::default();
        let mut cache = ThumbCache::default();
        let then = SystemTime::UNIX_EPOCH + Duration::from_secs(100);
        let later = then + Duration::from_secs(9);
        let _ = cache.art(&ctx, &entry("/f/a.png", then), L);
        cache.take_wanted();
        // The file changed before the answer came back.
        let _ = cache.art(&ctx, &entry("/f/a.png", later), L);
        assert_eq!(cache.take_wanted().map(|w| w[0].mtime), Some(later));
        cache.fill(picture("/f/a.png", then, L));
        assert!(cache.art(&ctx, &entry("/f/a.png", later), L).is_none());
        cache.fill(picture("/f/a.png", later, L));
        assert!(cache.art(&ctx, &entry("/f/a.png", later), L).is_some());
    }

    #[test]
    fn a_small_picture_is_replaced_when_a_large_one_is_needed() {
        let ctx = egui::Context::default();
        let mut cache = ThumbCache::default();
        let now = SystemTime::UNIX_EPOCH + Duration::from_secs(100);
        let photo = entry("/f/a.png", now);
        let _ = cache.art(&ctx, &photo, ThumbSize::Normal);
        assert_eq!(cache.take_wanted().map(|w| w[0].size), Some(ThumbSize::Normal));
        cache.fill(picture("/f/a.png", now, ThumbSize::Normal));
        // The list's picture shows in the grid meanwhile, and the large one is asked for.
        assert!(cache.art(&ctx, &photo, L).is_some());
        assert_eq!(cache.take_wanted().map(|w| w[0].size), Some(L));
    }

    #[test]
    fn pipes_and_devices_are_never_asked_for() {
        let ctx = egui::Context::default();
        let mut cache = ThumbCache::default();
        let mut pipe = entry("/f/saida.txt", SystemTime::UNIX_EPOCH);
        pipe.kind = EntryKind::Other;
        let _ = cache.art(&ctx, &pipe, L);
        assert!(cache.take_wanted().is_none());
    }
}
