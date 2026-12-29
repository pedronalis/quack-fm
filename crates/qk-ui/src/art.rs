//! Colour art for files and folders: sheets with a folded corner and slate
//! folders, Papirus-like but muted to the tag colours (`assets/art/`, made
//! by `scripts/gen-art.py` from the line icons).
//!
//! The SVGs are compiled in and rendered once per pixel size into a texture,
//! like the duck mark: drawing never touches the disk.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use egui::epaint::RectShape;
use egui::{Color32, CornerRadius, Id, Painter, Rect, Stroke, StrokeKind, TextureHandle, TextureId, Vec2, pos2, vec2};

use qk_core::{Entry, EntryKind, Place, PlaceIcon};

use crate::icons::{self, Icon};

/// Below this side, in points, a symbol is a smudge: the plain sheet is drawn.
const SMALL: f32 = 28.0;

/// The folders that carry their place's symbol.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Folder {
    Plain,
    Home,
    Desktop,
    Documents,
    Downloads,
    Pictures,
    Music,
    Videos,
    /// The two layers of a plain folder that photos stick out of.
    BehindPhotos,
    OverPhotos,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Art {
    Folder(Folder),
    /// A file type: one of the `Icon::Type*` (or `Icon::Code`).
    File(Icon),
}

impl Art {
    fn name(self) -> &'static str {
        match self {
            Art::Folder(Folder::Plain) => "folder",
            Art::Folder(Folder::Home) => "folder-home",
            Art::Folder(Folder::Desktop) => "folder-desktop",
            Art::Folder(Folder::Documents) => "folder-documents",
            Art::Folder(Folder::Downloads) => "folder-downloads",
            Art::Folder(Folder::Pictures) => "folder-pictures",
            Art::Folder(Folder::Music) => "folder-music",
            Art::Folder(Folder::Videos) => "folder-videos",
            Art::Folder(Folder::BehindPhotos) => "folder-photos-back",
            Art::Folder(Folder::OverPhotos) => "folder-photos-front",
            Art::File(Icon::Code) => "type-code",
            Art::File(icon) => icon.name(),
        }
    }

    /// The SVG for this art, the small one at row sizes. Every folder is
    /// plain at row sizes: the place's symbol needs room.
    fn source(self, small: bool) -> Option<&'static [u8]> {
        match (self, small) {
            (Art::Folder(_), true) => source("folder-16"),
            (art, false) => source(art.name()),
            (art, true) => source(&format!("{}-16", art.name())),
        }
    }
}

macro_rules! art_assets {
    ($($name:literal),* $(,)?) => {
        fn source(name: &str) -> Option<&'static [u8]> {
            match name {
                $($name => Some(include_bytes!(concat!("../../../assets/art/", $name, ".svg"))),)*
                _ => None,
            }
        }

        #[cfg(test)]
        const NAMES: &[&str] = &[$($name),*];
    };
}

art_assets! {
    "folder-16",
    "folder-desktop",
    "folder-documents",
    "folder-photos-back",
    "folder-photos-front",
    "folder-downloads",
    "folder-home",
    "folder-music",
    "folder-pictures",
    "folder-videos",
    "folder",
    "type-3d-16",
    "type-3d",
    "type-archive-16",
    "type-archive",
    "type-audio-16",
    "type-audio",
    "type-c-16",
    "type-c",
    "type-code-16",
    "type-code",
    "type-comic-16",
    "type-comic",
    "type-cpp-16",
    "type-cpp",
    "type-css-16",
    "type-css",
    "type-dart-16",
    "type-dart",
    "type-data-16",
    "type-data",
    "type-database-16",
    "type-database",
    "type-disk-image-16",
    "type-disk-image",
    "type-docker-16",
    "type-docker",
    "type-document-16",
    "type-document",
    "type-ds-16",
    "type-ds",
    "type-ebook-16",
    "type-ebook",
    "type-executable-16",
    "type-executable",
    "type-font-16",
    "type-font",
    "type-game-16",
    "type-game",
    "type-gameboy-16",
    "type-gameboy",
    "type-gamecube-16",
    "type-gamecube",
    "type-gba-16",
    "type-gba",
    "type-generic-16",
    "type-generic",
    "type-git-16",
    "type-git",
    "type-go-16",
    "type-go",
    "type-html-16",
    "type-html",
    "type-image-16",
    "type-image",
    "type-iso-16",
    "type-iso",
    "type-java-16",
    "type-java",
    "type-javascript-16",
    "type-javascript",
    "type-key-16",
    "type-key",
    "type-kotlin-16",
    "type-kotlin",
    "type-log-16",
    "type-log",
    "type-lua-16",
    "type-lua",
    "type-markdown-16",
    "type-markdown",
    "type-megadrive-16",
    "type-megadrive",
    "type-n64-16",
    "type-n64",
    "type-nes-16",
    "type-nes",
    "type-package-16",
    "type-package",
    "type-patch-16",
    "type-patch",
    "type-pdf-16",
    "type-pdf",
    "type-presentation-16",
    "type-presentation",
    "type-psp-16",
    "type-psp",
    "type-python-16",
    "type-python",
    "type-react-16",
    "type-react",
    "type-rust-16",
    "type-rust",
    "type-save-16",
    "type-save",
    "type-shell-16",
    "type-shell",
    "type-snes-16",
    "type-snes",
    "type-spreadsheet-16",
    "type-spreadsheet",
    "type-switch-16",
    "type-switch",
    "type-text-16",
    "type-text",
    "type-torrent-16",
    "type-torrent",
    "type-typescript-16",
    "type-typescript",
    "type-vector-16",
    "type-vector",
    "type-video-16",
    "type-video",
    "type-wii-16",
    "type-wii",
}

fn key() -> Id {
    Id::unique("quack-art-places")
}

/// The home and XDG folders, set by the app at start: their folders wear the
/// place's symbol.
pub fn set_places(ctx: &egui::Context, places: &[Place]) {
    let special: Vec<(PathBuf, Folder)> = places
        .iter()
        .filter_map(|p| {
            let folder = match p.icon {
                PlaceIcon::Home => Folder::Home,
                PlaceIcon::Desktop => Folder::Desktop,
                PlaceIcon::Documents => Folder::Documents,
                PlaceIcon::Downloads => Folder::Downloads,
                PlaceIcon::Pictures => Folder::Pictures,
                PlaceIcon::Music => Folder::Music,
                PlaceIcon::Videos => Folder::Videos,
                _ => return None,
            };
            Some((p.path.clone(), folder))
        })
        .collect();
    ctx.data_mut(|d| d.insert_temp(key(), Arc::new(special)));
}

fn folder_at(ctx: &egui::Context, path: &Path) -> Folder {
    ctx.data(|d| d.get_temp::<Arc<Vec<(PathBuf, Folder)>>>(key()))
        .and_then(|list| list.iter().find(|(p, _)| p == path).map(|(_, f)| *f))
        .unwrap_or(Folder::Plain)
}

/// The art for an entry: its place's folder, or its file type's sheet.
pub fn for_entry(ctx: &egui::Context, entry: &Entry) -> Art {
    if entry.kind == EntryKind::Dir {
        return Art::Folder(folder_at(ctx, &entry.path));
    }
    Art::File(icons::icon_for(entry))
}

/// Same, where only the name and kind are known (search hits, archives).
pub fn for_name(name: &str, kind: EntryKind) -> Art {
    match icons::icon_for_name(name, kind) {
        Icon::Folder => Art::Folder(Folder::Plain),
        icon => Art::File(icon),
    }
}

/// The SVG of an entry's art, for the native drag image.
pub fn svg_for(entry: &Entry) -> &'static [u8] {
    let art = match entry.kind {
        EntryKind::Dir => Art::Folder(Folder::Plain),
        _ => Art::File(icons::icon_for(entry)),
    };
    art.source(false).or_else(|| source("type-generic")).unwrap_or_default()
}

/// Paints `art` in the largest square that fits `rect`, centred.
pub fn paint(painter: &Painter, rect: Rect, art: Art) {
    let side = rect.width().min(rect.height());
    let ppp = painter.pixels_per_point();
    let px = (side * ppp).round().max(1.0) as u32;
    // On the pixel grid: the texture is drawn one texel per pixel.
    let snap = |v: f32| (v * ppp).round() / ppp;
    let min = pos2(snap(rect.center().x - side / 2.0), snap(rect.center().y - side / 2.0));
    let square = Rect::from_min_size(min, Vec2::splat(px as f32 / ppp));
    let Some(texture) = texture(painter.ctx(), art, side < SMALL, px) else { return };
    painter.image(texture.id(), square, Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)), Color32::WHITE);
}

/// Paints a plain folder with one or two photos sticking out of it: textures
/// and their sizes, the first one in front.
pub fn paint_folder_with(painter: &Painter, rect: Rect, photos: [Option<(TextureId, Vec2)>; 2]) {
    let square = Rect::from_center_size(rect.center(), Vec2::splat(rect.width().min(rect.height())));
    // The art's own 64-unit grid.
    let unit = square.width() / 64.0;
    let place = |x: f32, y: f32, w: f32, h: f32| Rect::from_min_size(square.min + vec2(x, y) * unit, vec2(w, h) * unit);
    let photo = |(texture, size): (TextureId, Vec2), area: Rect, degrees: f32| {
        let (angle, pivot) = (degrees.to_radians(), area.center_bottom());
        let radius = CornerRadius::same((1.6 * unit).round() as u8);
        let shadow = Rect::from_min_max(area.min - vec2(0.6, 0.4) * unit, area.max + vec2(0.6, 1.0) * unit);
        painter.add(RectShape::filled(shadow, CornerRadius::same((2.1 * unit).round() as u8), Color32::from_black_alpha(56)).with_angle_and_pivot(angle, pivot));
        // Covers the area: what does not fit is cut evenly from both sides.
        let kept = area.size() / size / (area.size() / size).max_elem();
        let uv = Rect::from_center_size(pos2(0.5, 0.5), kept);
        painter.add(RectShape::filled(area, radius, Color32::WHITE).with_texture(texture, uv).with_angle_and_pivot(angle, pivot));
        let edge = Stroke::new(0.4 * unit, Color32::from_white_alpha(71));
        painter.add(RectShape::stroke(area, radius, edge, StrokeKind::Inside).with_angle_and_pivot(angle, pivot));
    };
    paint(painter, square, Art::Folder(Folder::BehindPhotos));
    match photos {
        [Some(front), Some(back)] => {
            photo(back, place(27.0, 6.0, 28.0, 36.0), 5.0);
            photo(front, place(8.5, 14.0, 31.0, 32.0), -2.0);
        }
        [one, other] => {
            if let Some(only) = one.or(other) {
                photo(only, place(9.0, 14.0, 46.0, 30.0), 0.0);
            }
        }
    }
    paint(painter, square, Art::Folder(Folder::OverPhotos));
}

/// Paints an entry's art (see [`for_entry`]).
pub fn paint_entry(painter: &Painter, rect: Rect, entry: &Entry) {
    paint(painter, rect, for_entry(painter.ctx(), entry));
}

const ART_CACHE_CAP: usize = 64;
const ART_BUCKETS: [u32; 8] = [24, 32, 48, 64, 96, 128, 192, 256];

fn quantize_px(px: u32) -> u32 {
    ART_BUCKETS.iter().copied().find(|&b| b >= px).unwrap_or(256)
}

#[derive(Default, Clone)]
struct ArtTextureCache {
    map: std::collections::HashMap<(Art, bool, u32), Option<TextureHandle>>,
    order: std::collections::VecDeque<(Art, bool, u32)>,
}

impl ArtTextureCache {
    fn touch(&mut self, key: (Art, bool, u32)) {
        if let Some(pos) = self.order.iter().position(|k| *k == key) {
            if pos + 1 != self.order.len() {
                if let Some(moved) = self.order.remove(pos) {
                    self.order.push_back(moved);
                }
            }
        }
    }

    fn get(&mut self, key: (Art, bool, u32)) -> Option<Option<TextureHandle>> {
        let hit = self.map.get(&key).cloned()?;
        self.touch(key);
        Some(hit)
    }

    fn insert(&mut self, key: (Art, bool, u32), value: Option<TextureHandle>) {
        if let std::collections::hash_map::Entry::Occupied(mut e) = self.map.entry(key) {
            e.insert(value);
            self.touch(key);
            return;
        }
        while self.order.len() >= ART_CACHE_CAP {
            if let Some(old) = self.order.pop_front() {
                self.map.remove(&old);
            } else {
                break;
            }
        }
        self.map.insert(key, value);
        self.order.push_back(key);
    }
}

fn texture(ctx: &egui::Context, art: Art, small: bool, px: u32) -> Option<TextureHandle> {
    let bucket = quantize_px(px);
    let key = (art, small, bucket);
    let cache_id = Id::unique("quack-art-cache");
    if let Some(hit) = ctx.data_mut(|d| {
        d.get_temp_mut_or_default::<ArtTextureCache>(cache_id).get(key)
    }) {
        return hit;
    }
    let texture = render(ctx, art, small, bucket);
    ctx.data_mut(|d| {
        d.get_temp_mut_or_default::<ArtTextureCache>(cache_id).insert(key, texture.clone());
    });
    texture
}

fn render(ctx: &egui::Context, art: Art, small: bool, px: u32) -> Option<TextureHandle> {
    let (image, _) = qk_media::thumb::svg_data_without_fonts(art.source(small)?, px)?;
    let image = image.to_rgba8();
    let size = [image.width() as usize, image.height() as usize];
    Some(ctx.load_texture(
        format!("quack-art-{}-{small}-{px}", art.name()),
        egui::ColorImage::from_rgba_unmultiplied(size, image.as_raw()),
        egui::TextureOptions::LINEAR,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_file_type_has_art_in_both_sizes() {
        for icon in Icon::ALL.iter().filter(|i| i.name().starts_with("type-") || **i == Icon::Code) {
            let art = Art::File(*icon);
            assert!(art.source(false).is_some(), "{icon:?} has no art");
            assert!(art.source(true).is_some(), "{icon:?} has no small art");
        }
    }

    #[test]
    fn every_art_renders() {
        for name in NAMES {
            let svg = source(name).unwrap();
            assert!(qk_media::thumb::svg_data_without_fonts(svg, 48).is_some(), "{name} does not render");
        }
    }

    #[test]
    fn folders_and_files_pick_their_art() {
        assert_eq!(for_name("Fotos", EntryKind::Dir), Art::Folder(Folder::Plain));
        assert_eq!(for_name("main.rs", EntryKind::File).name(), "type-rust");
        assert_eq!(for_name("x.rb", EntryKind::File).name(), "type-code");
    }

    #[test]
    fn texture_cache_quantizes_and_bounds_lru() {
        assert_eq!(quantize_px(1), 24);
        assert_eq!(quantize_px(33), 48);
        assert_eq!(quantize_px(130), 192);
        assert_eq!(quantize_px(999), 256);

        let mut cache = ArtTextureCache::default();
        for i in 0..(ART_CACHE_CAP + 20) {
            cache.insert((Art::Folder(Folder::Plain), false, i as u32), None);
        }
        assert!(cache.map.len() <= ART_CACHE_CAP);
        assert_eq!(cache.order.len(), cache.map.len());
    }
}
