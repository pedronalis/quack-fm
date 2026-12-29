//! What the pane and Quick Look show for a file, decoded by a worker and kept
//! here. The UI only turns decoded pixels into textures; it never reads a file.

use std::collections::{HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use egui::{ColorImage, TextureHandle};
use serde::{Deserialize, Serialize};

/// Facts about a file that the listing does not carry.
#[derive(Clone, Debug, Default)]
pub struct FileFacts {
    pub bytes: Option<u64>,
    pub created: Option<SystemTime>,
    pub modified: Option<SystemTime>,
    pub accessed: Option<SystemTime>,
    /// Name of the application that opens this file by default.
    pub open_with: Option<String>,
    /// Permission bits, and who owns the file (names, or the ids when the
    /// system has no name for them).
    pub mode: Option<u32>,
    pub owner: Option<String>,
    pub group: Option<String>,
    /// A picture's colour model and depth: "RGBA · 8 bits".
    pub color: Option<String>,
    /// What the file says about itself, under a title: a book's title and
    /// author, a font's family and style.
    pub about: Option<(String, Vec<(String, String)>)>,
    /// Sections by kind, in the order shown: a video's tracks, a photo's
    /// camera, a text's counts. A "General" one is joined to the pane's own.
    pub details: Vec<(String, Vec<(String, String)>)>,
    /// A picture's brightness in 64 steps, the tallest 1.
    pub histogram: Option<Arc<[f32; 64]>>,
    /// A folder's make-up: "12 videos", how many, their bytes.
    pub breakdown: Vec<(String, usize, u64)>,
}

pub type AnimatedFrames = Arc<Vec<(Arc<ColorImage>, Duration)>>;
pub type AnimatedTextures = (Vec<(TextureHandle, Duration)>, [usize; 2]);

/// Serialized without its pictures: from the process that decodes the file
/// they come beside it, as raw pixels.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub enum PreviewBody {
    /// A picture, downscaled for display; `source` is the original size.
    /// `image` is released once uploaded to a GPU texture.
    Image {
        #[serde(skip)]
        image: Option<Arc<ColorImage>>,
        source: [usize; 2],
    },
    /// An animated picture (GIF) with per-frame durations.
    /// `frames` is released once uploaded to GPU textures.
    Animated {
        #[serde(skip)]
        frames: Option<AnimatedFrames>,
        delays: Vec<Duration>,
        source: [usize; 2],
    },
    /// One rendered page of a PDF.
    /// `image` is released once uploaded to a GPU texture.
    Pdf {
        #[serde(skip)]
        image: Option<Arc<ColorImage>>,
        page: u32,
        pages: u32,
        paper: Option<String>,
    },
    Text {
        body: Arc<str>,
        lines: usize,
        truncated: bool,
    },
    Video,
    /// A song: the shape of its wave and what its tags say.
    Audio(Box<AudioFacts>),
    Folder,
    /// What a zip, tar, 7z, rar or iso holds.
    Archive(Arc<ArchiveTree>),
    Torrent(Arc<TorrentInfo>),
    Markdown(Arc<MarkdownDoc>),
    /// Nothing to draw; the message says why, or is empty for "no preview".
    Nothing(String),
}

/// A Markdown file, read into blocks; `source` is the text as written.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct MarkdownDoc {
    pub blocks: Vec<MdBlock>,
    pub source: Arc<str>,
    /// Lines of `source`, counted once.
    pub lines: usize,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum MdBlock {
    Heading { level: u8, spans: Vec<MdSpan> },
    Paragraph(Vec<MdSpan>),
    /// A list item `depth` lists in, with its number when the list is ordered.
    Item { depth: u8, number: Option<u64>, spans: Vec<MdSpan> },
    Quote(Vec<MdSpan>),
    Code { lang: String, text: String },
    Rule,
    /// Rows of cells, as plain text; the first row is a header when `header`.
    Table { rows: Vec<Vec<String>>, header: bool },
}

/// A run of text in one style.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct MdSpan {
    pub text: String,
    pub strong: bool,
    pub emph: bool,
    pub code: bool,
}

/// One file or folder inside an archive or a torrent. The path is as the
/// archive spells it, decoded for drawing only: nothing is ever opened by it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ArchiveEntry {
    pub path: String,
    pub size: u64,
    pub dir: bool,
}

/// The entries of an archive, the first ones when it holds many; `count`
/// and `total` (bytes uncompressed) cover all of them.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ArchiveTree {
    pub entries: Vec<ArchiveEntry>,
    pub total: u64,
    pub count: usize,
    /// Not every entry is listed: there were more than `entries` holds.
    pub truncated: bool,
    /// Reading stopped early (too big, too slow): `count` and `total` cover
    /// only what was read.
    pub partial: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TorrentInfo {
    pub name: String,
    pub total: u64,
    pub files: Vec<ArchiveEntry>,
    pub trackers: Vec<String>,
    /// Files in the torrent, all of them (`files` lists the first ones).
    pub count: usize,
    /// SHA-1 of the bencoded `info` dictionary.
    pub info_hash: [u8; 20],
}

impl TorrentInfo {
    /// The info hash as magnet links write it.
    pub fn file_count(&self) -> usize {
        self.count
    }

    pub fn hash_hex(&self) -> String {
        self.info_hash.iter().map(|b| format!("{b:02x}")).collect()
    }
}

impl ArchiveEntry {
    /// How deep it sits: 0 at the top.
    pub fn depth(&self) -> usize {
        self.path.matches('/').count()
    }

    pub fn name(&self) -> &str {
        self.path.rsplit('/').next().unwrap_or(&self.path)
    }
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct AudioFacts {
    /// Loudness of each slice of the song, 0 to 1.
    pub peaks: Vec<f32>,
    pub duration_ms: Option<u64>,
    /// The tagged title, or the file name.
    pub title: String,
    /// Artist and album: "Night Drive · version 2".
    pub by: Option<String>,
    pub rate: Option<u32>,
    pub bits: Option<u32>,
    #[serde(skip)]
    pub cover: Option<Arc<ColorImage>>,
}

#[derive(Clone, Debug)]
pub struct Preview {
    pub body: PreviewBody,
    pub facts: FileFacts,
    /// The body's picture reduced for small places (the pane, the gallery
    /// stage): the GPU has no mipmaps, so a big texture drawn small shimmers.
    pub small: Option<Arc<ColorImage>>,
}

/// One page of one file: PDFs are previewed page by page.
pub type PreviewKey = (PathBuf, u32);

enum Slot {
    Requested(u64),
    Ready {
        preview: Box<Preview>,
        texture: Option<TextureHandle>,
        small: Option<TextureHandle>,
        frame_textures: Vec<TextureHandle>,
        bytes: usize,
        gpu_bytes: usize,
    },
}

/// A small cache shared by the pane and Quick Look.
#[derive(Default)]
pub struct PreviewCache {
    slots: HashMap<PreviewKey, Slot>,
    order: VecDeque<PreviewKey>,
    bytes: usize,
    gpu_bytes: usize,
    generation: u64,
}

/// Entries kept at once; decoded images are a few MB each.
const CAPACITY: usize = 24;
/// Decoded content retained by the cache, independently of the item count.
const BYTE_CAPACITY: usize = 256 * 1024 * 1024;
/// Approximate uploaded GPU RGBA texture bytes retained by the cache.
const GPU_BYTE_CAPACITY: usize = 192 * 1024 * 1024;

impl Preview {
    fn bytes(&self) -> usize {
        let image_bytes = |image: &Arc<ColorImage>| image.pixels.len() * std::mem::size_of::<egui::Color32>();
        let body = match &self.body {
            PreviewBody::Image { image, .. } | PreviewBody::Pdf { image, .. } => {
                image.as_ref().map_or(0, image_bytes)
            }
            PreviewBody::Animated { frames, .. } => frames
                .as_ref()
                .map_or(0, |f| f.iter().map(|(image, _)| image_bytes(image)).sum()),
            PreviewBody::Audio(audio) => audio.cover.as_ref().map_or(0, image_bytes) + audio.peaks.len() * 4,
            PreviewBody::Text { body, .. } => body.len(),
            PreviewBody::Markdown(doc) => doc.source.len() + doc.blocks.iter().map(|block| match block {
                MdBlock::Heading { spans, .. } | MdBlock::Paragraph(spans) | MdBlock::Item { spans, .. }
                | MdBlock::Quote(spans) => spans.iter().map(|s| s.text.len()).sum(),
                MdBlock::Code { text, .. } => text.len(),
                MdBlock::Table { rows, .. } => rows.iter().flatten().map(String::len).sum(),
                MdBlock::Rule => 0,
            }).sum::<usize>(),
            _ => 0,
        };
        body + self.small.as_ref().map_or(0, image_bytes)
    }
}

impl PreviewCache {
    fn touch(&mut self, key: &PreviewKey) {
        if let Some(pos) = self.order.iter().position(|k| k == key) {
            if pos + 1 != self.order.len() {
                if let Some(moved) = self.order.remove(pos) {
                    self.order.push_back(moved);
                }
            }
        }
    }

    /// Returns `Some(generation)` when the caller should send a request for
    /// this key (neither loaded nor already on its way).
    pub fn want(&mut self, path: &Path, page: u32) -> Option<u64> {
        let key = (path.to_path_buf(), page);
        if self.slots.contains_key(&key) {
            self.touch(&key);
            return None;
        }
        let generation = self.generation;
        self.slots.insert(key.clone(), Slot::Requested(generation));
        self.order.push_back(key);
        self.trim();
        Some(generation)
    }

    fn remove(&mut self, key: &PreviewKey) {
        if let Some(Slot::Ready { bytes, gpu_bytes, .. }) = self.slots.remove(key) {
            self.bytes = self.bytes.saturating_sub(bytes);
            self.gpu_bytes = self.gpu_bytes.saturating_sub(gpu_bytes);
        }
    }

    /// Drops cached previews for `dirs` and their immediate children (called
    /// when external changes happen in those directories).
    pub fn invalidate_dirs(&mut self, dirs: &[PathBuf]) {
        if dirs.is_empty() {
            return;
        }
        let keys: Vec<PreviewKey> = self
            .slots
            .keys()
            .filter(|(path, _)| {
                dirs.iter().any(|dir| path == dir)
                    || path.parent().is_some_and(|parent| dirs.iter().any(|dir| parent == dir))
            })
            .cloned()
            .collect();
        if keys.is_empty() {
            return;
        }
        self.generation = self.generation.wrapping_add(1);
        for key in &keys {
            self.remove(key);
        }
        self.order.retain(|key| self.slots.contains_key(key));
    }

    fn trim(&mut self) {
        while self.order.len() > 1
            && (self.order.len() > CAPACITY
                || self.bytes > BYTE_CAPACITY
                || self.gpu_bytes > GPU_BYTE_CAPACITY)
        {
            if let Some(old) = self.order.pop_front() {
                self.remove(&old);
            } else {
                break;
            }
        }
    }

    /// Stores a worker's answer if its `generation` still matches the pending
    /// request; `None` means the worker skipped it, so the next `want` asks again.
    pub fn fill(&mut self, path: PathBuf, page: u32, generation: u64, preview: Option<Preview>) {
        let key = (path, page);
        let matches = matches!(self.slots.get(&key), Some(Slot::Requested(slot_gen)) if *slot_gen == generation);
        if !matches {
            return;
        }
        match preview {
            Some(preview) => {
                self.remove(&key);
                let bytes = preview.bytes();
                self.bytes += bytes;
                self.slots.insert(
                    key.clone(),
                    Slot::Ready {
                        preview: Box::new(preview),
                        texture: None,
                        small: None,
                        frame_textures: Vec::new(),
                        bytes,
                        gpu_bytes: 0,
                    },
                );
                if self.order.iter().any(|k| k == &key) {
                    self.touch(&key);
                } else {
                    self.order.push_back(key);
                }
                self.trim();
            }
            None => {
                self.remove(&key);
                self.order.retain(|k| k != &key);
            }
        }
    }

    /// Drops every preview; answers still on their way are ignored.
    pub fn clear(&mut self) {
        *self = Self { generation: self.generation.wrapping_add(1), ..Self::default() };
    }

    /// Drops everything about a path, after it changed on disk.
    pub fn forget(&mut self, path: &Path) {
        self.generation = self.generation.wrapping_add(1);
        let keys: Vec<_> = self.slots.keys().filter(|key| key.0 == path).cloned().collect();
        for key in keys { self.remove(&key); }
        self.order.retain(|key| key.0 != path);
    }

    pub fn get(&self, path: &Path, page: u32) -> Option<&Preview> {
        match self.slots.get(&(path.to_path_buf(), page)) {
            Some(Slot::Ready { preview, .. }) => Some(preview),
            _ => None,
        }
    }

    pub fn is_pending(&self, path: &Path, page: u32) -> bool {
        matches!(self.slots.get(&(path.to_path_buf(), page)), Some(Slot::Requested(_)))
    }

    /// The texture for an image, a PDF page or a song's cover, uploaded on
    /// first use. Drops the retained CPU copy after upload.
    pub fn texture(
        &mut self,
        ctx: &egui::Context,
        path: &Path,
        page: u32,
    ) -> Option<(TextureHandle, [usize; 2])> {
        let key = (path.to_path_buf(), page);
        if !matches!(self.slots.get(&key), Some(Slot::Ready { .. })) {
            return None;
        }
        self.touch(&key);
        let (result, uploaded) = {
            let Some(Slot::Ready { preview, texture, frame_textures, bytes, gpu_bytes, .. }) = self.slots.get_mut(&key) else {
                return None;
            };
            let mut freed = 0usize;
            let mut uploaded = 0usize;
            let result = match &mut preview.body {
                PreviewBody::Image { image, source } => {
                    if let Some(handle) = texture.as_ref() {
                        Some((handle.clone(), *source))
                    } else {
                        let img = image.take()?;
                        freed = img.pixels.len() * std::mem::size_of::<egui::Color32>();
                        uploaded = freed;
                        let handle = ctx.load_texture(
                            format!("quack-preview-{}-{page}", path.display()),
                            egui::ImageData::Color(img),
                            egui::TextureOptions::LINEAR,
                        );
                        *texture = Some(handle.clone());
                        Some((handle, *source))
                    }
                }
                PreviewBody::Animated { frames, source, .. } => {
                    if let Some(handle) = frame_textures.first().or(texture.as_ref()) {
                        Some((handle.clone(), *source))
                    } else {
                        let first = &frames.as_ref()?.first()?.0;
                        uploaded = first.pixels.len() * std::mem::size_of::<egui::Color32>();
                        let handle = ctx.load_texture(
                            format!("quack-preview-{}-{page}", path.display()),
                            egui::ImageData::Color(Arc::clone(first)),
                            egui::TextureOptions::LINEAR,
                        );
                        *texture = Some(handle.clone());
                        Some((handle, *source))
                    }
                }
                PreviewBody::Pdf { image, .. } => {
                    if let Some(handle) = texture.as_ref() {
                        let sz = handle.size();
                        Some((handle.clone(), sz))
                    } else {
                        let img = image.take()?;
                        let sz = img.size;
                        freed = img.pixels.len() * std::mem::size_of::<egui::Color32>();
                        uploaded = freed;
                        let handle = ctx.load_texture(
                            format!("quack-preview-{}-{page}", path.display()),
                            egui::ImageData::Color(img),
                            egui::TextureOptions::LINEAR,
                        );
                        *texture = Some(handle.clone());
                        Some((handle, sz))
                    }
                }
                PreviewBody::Audio(audio) => {
                    if let Some(handle) = texture.as_ref() {
                        let sz = handle.size();
                        Some((handle.clone(), sz))
                    } else {
                        let img = audio.cover.take()?;
                        let sz = img.size;
                        freed = img.pixels.len() * std::mem::size_of::<egui::Color32>();
                        uploaded = freed;
                        let handle = ctx.load_texture(
                            format!("quack-preview-{}-{page}", path.display()),
                            egui::ImageData::Color(img),
                            egui::TextureOptions::LINEAR,
                        );
                        *texture = Some(handle.clone());
                        Some((handle, sz))
                    }
                }
                _ => None,
            };
            if freed > 0 {
                *bytes = bytes.saturating_sub(freed);
                self.bytes = self.bytes.saturating_sub(freed);
            }
            if uploaded > 0 {
                *gpu_bytes = gpu_bytes.saturating_add(uploaded);
                self.gpu_bytes = self.gpu_bytes.saturating_add(uploaded);
            }
            (result, uploaded)
        };
        if uploaded > 0 {
            self.trim();
        }
        result
    }

    /// Frame textures and delays for animated previews, uploaded lazily once,
    /// releasing CPU pixel copies immediately afterwards.
    pub fn animated_textures(
        &mut self,
        ctx: &egui::Context,
        path: &Path,
        page: u32,
    ) -> Option<AnimatedTextures> {
        let key = (path.to_path_buf(), page);
        if !matches!(self.slots.get(&key), Some(Slot::Ready { .. })) {
            return None;
        }
        self.touch(&key);
        let (pairs, src, uploaded) = {
            let Some(Slot::Ready { preview, texture, frame_textures, bytes, gpu_bytes, .. }) = self.slots.get_mut(&key) else {
                return None;
            };
            let PreviewBody::Animated { frames, delays, source } = &mut preview.body else {
                return None;
            };
            let mut freed = 0usize;
            let mut uploaded = 0usize;
            if frame_textures.is_empty() {
                let cpu_frames = frames.take()?;
                for (idx, (image, _)) in cpu_frames.iter().enumerate() {
                    let px_bytes = image.pixels.len() * std::mem::size_of::<egui::Color32>();
                    freed = freed.saturating_add(px_bytes);
                    if idx == 0 {
                        if let Some(first_tex) = texture.take() {
                            frame_textures.push(first_tex);
                            continue;
                        }
                    }
                    uploaded = uploaded.saturating_add(px_bytes);
                    frame_textures.push(ctx.load_texture(
                        format!("quack-preview-anim-{}-{page}-{idx}", path.display()),
                        egui::ImageData::Color(Arc::clone(image)),
                        egui::TextureOptions::LINEAR,
                    ));
                }
            }
            let pairs = frame_textures
                .iter()
                .cloned()
                .zip(delays.iter().copied())
                .collect();
            let src = *source;
            if freed > 0 {
                *bytes = bytes.saturating_sub(freed);
                self.bytes = self.bytes.saturating_sub(freed);
            }
            if uploaded > 0 {
                *gpu_bytes = gpu_bytes.saturating_add(uploaded);
                self.gpu_bytes = self.gpu_bytes.saturating_add(uploaded);
            }
            (pairs, src, uploaded)
        };
        if uploaded > 0 {
            self.trim();
        }
        Some((pairs, src))
    }

    /// The texture to draw `px` physical pixels across at most: the reduced
    /// picture when it is big enough, the full one otherwise.
    pub fn texture_for(&mut self, ctx: &egui::Context, path: &Path, page: u32, px: f32) -> Option<TextureHandle> {
        let key = (path.to_path_buf(), page);
        if matches!(self.slots.get(&key), Some(Slot::Ready { .. })) {
            self.touch(&key);
        }
        let mut uploaded = None;
        if let Some(Slot::Ready { preview, small, bytes, gpu_bytes, .. }) = self.slots.get_mut(&key) {
            if let Some(handle) = small.as_ref() {
                let sz = handle.size();
                if sz[0].max(sz[1]) as f32 >= px {
                    return Some(handle.clone());
                }
            } else if preview.small.as_ref().is_some_and(|i| i.size[0].max(i.size[1]) as f32 >= px) {
                if let Some(image) = preview.small.take() {
                    let freed = image.pixels.len() * std::mem::size_of::<egui::Color32>();
                    let handle = ctx.load_texture(
                        format!("quack-preview-small-{}-{page}", path.display()),
                        egui::ImageData::Color(image),
                        egui::TextureOptions::LINEAR,
                    );
                    *small = Some(handle.clone());
                    *bytes = bytes.saturating_sub(freed);
                    self.bytes = self.bytes.saturating_sub(freed);
                    *gpu_bytes = gpu_bytes.saturating_add(freed);
                    self.gpu_bytes = self.gpu_bytes.saturating_add(freed);
                    uploaded = Some(handle);
                }
            }
        }
        if let Some(handle) = uploaded {
            self.trim();
            return Some(handle);
        }
        self.texture(ctx, path, page).map(|(handle, _)| handle)
    }
}

/// Where `texture` sits, fitted inside `area` and never past one texel per
/// physical pixel: a small picture stays sharp instead of growing soft.
pub fn fit_rect(texture: &TextureHandle, area: egui::Rect, ppp: f32) -> egui::Rect {
    let size = texture.size_vec2();
    if size.x <= 0.0 || size.y <= 0.0 || area.width() <= 0.0 || area.height() <= 0.0 {
        return egui::Rect::from_center_size(area.center(), egui::Vec2::ZERO);
    }
    let scale = (area.width() / size.x).min(area.height() / size.y).min(1.0 / ppp.max(0.1)).max(0.0);
    egui::Rect::from_center_size(area.center(), size * scale)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text(body: &str) -> Preview {
        Preview {
            body: PreviewBody::Text { body: body.into(), lines: 1, truncated: false },
            facts: FileFacts::default(),
            small: None,
        }
    }

    #[test]
    fn asks_once_and_keeps_the_answer() {
        let mut cache = PreviewCache::default();
        let path = Path::new("/a.txt");
        let gen = cache.want(path, 0).unwrap();
        assert!(cache.want(path, 0).is_none());
        assert!(cache.is_pending(path, 0));
        cache.fill(path.into(), 0, gen, Some(text("x")));
        assert!(cache.get(path, 0).is_some());
        assert!(cache.want(path, 0).is_none());
    }

    #[test]
    fn a_skipped_request_is_asked_again() {
        let mut cache = PreviewCache::default();
        let path = Path::new("/a.txt");
        let gen = cache.want(path, 0).unwrap();
        cache.fill(path.into(), 0, gen, None);
        assert!(cache.want(path, 0).is_some());
    }

    #[test]
    fn old_entries_leave_first() {
        let mut cache = PreviewCache::default();
        for i in 0..CAPACITY + 3 {
            cache.want(&PathBuf::from(format!("/f{i}")), 0);
        }
        assert!(cache.want(Path::new("/f0"), 0).is_some());
        assert!(cache.want(&PathBuf::from(format!("/f{}", CAPACITY + 2)), 0).is_none());
    }

    #[test]
    fn uploaded_images_release_cpu_copies_and_share_the_workers_pixels() {
        let image = Arc::new(ColorImage::filled([8, 8], egui::Color32::WHITE));
        let mut cache = PreviewCache::default();
        let path = Path::new("/image.png");
        let gen = cache.want(path, 0).unwrap();
        cache.fill(path.into(), 0, gen, Some(Preview {
            body: PreviewBody::Image { image: Some(image.clone()), source: image.size },
            facts: FileFacts::default(), small: Some(image.clone()),
        }));
        assert!(cache.bytes > 0);
        let ctx = egui::Context::default();
        let _ = cache.texture(&ctx, path, 0).unwrap();
        let _ = cache.texture_for(&ctx, path, 0, 4.0).unwrap();
        assert_eq!(cache.bytes, 0, "CPU pixel copies must be released after GPU upload");
        assert_eq!(Arc::strong_count(&image), 3, "test local + two uploaded textures in egui");
    }

    #[test]
    fn lru_touch_keeps_recently_accessed_entry() {
        let mut cache = PreviewCache::default();
        for i in 0..CAPACITY {
            let p = PathBuf::from(format!("/f{i}"));
            let gen = cache.want(&p, 0).unwrap();
            cache.fill(p, 0, gen, Some(text("ok")));
        }
        // Touch /f0 so /f1 becomes the oldest entry.
        assert!(cache.want(Path::new("/f0"), 0).is_none());
        let extra = PathBuf::from("/extra");
        cache.want(&extra, 0);
        assert!(cache.get(Path::new("/f0"), 0).is_some(), "recently touched entry stays");
        assert!(cache.get(Path::new("/f1"), 0).is_none(), "least recently used entry is evicted");
    }

    #[test]
    fn decoded_pixels_are_bounded_even_below_the_item_limit() {
        let image = Arc::new(ColorImage::filled([4096, 4096], egui::Color32::WHITE));
        let mut cache = PreviewCache::default();
        for i in 0..5 {
            let path = PathBuf::from(format!("/image{i}.png"));
            let gen = cache.want(&path, 0).unwrap();
            cache.fill(path, 0, gen, Some(Preview {
                body: PreviewBody::Image { image: Some(image.clone()), source: image.size },
                facts: FileFacts::default(), small: None,
            }));
        }
        assert!(cache.get(Path::new("/image0.png"), 0).is_none());
        assert!(cache.get(Path::new("/image4.png"), 0).is_some());
    }

    #[test]
    fn invalidate_dirs_drops_changed_folders_and_their_children() {
        let mut cache = PreviewCache::default();
        for p in ["/a", "/a/file.txt", "/b/other.txt"] {
            let path = Path::new(p);
            let gen = cache.want(path, 0).unwrap();
            cache.fill(path.into(), 0, gen, Some(text("hi")));
        }
        cache.invalidate_dirs(&[PathBuf::from("/a")]);
        assert!(cache.get(Path::new("/a"), 0).is_none());
        assert!(cache.get(Path::new("/a/file.txt"), 0).is_none());
        assert!(cache.get(Path::new("/b/other.txt"), 0).is_some());
    }

    #[test]
    fn stale_generation_does_not_overwrite_newer_request() {
        let mut cache = PreviewCache::default();
        let path = Path::new("/a/file.txt");
        let old_gen = cache.want(path, 0).unwrap();
        cache.invalidate_dirs(&[PathBuf::from("/a")]);
        let new_gen = cache.want(path, 0).unwrap();
        assert_ne!(old_gen, new_gen);
        cache.fill(path.into(), 0, old_gen, Some(text("stale")));
        assert!(cache.is_pending(path, 0));
        cache.fill(path.into(), 0, new_gen, Some(text("fresh")));
        assert!(matches!(&cache.get(path, 0).unwrap().body, PreviewBody::Text { body, .. } if body.as_ref() == "fresh"));
    }

    #[test]
    fn fill_touches_existing_key_before_trim() {
        let mut cache = PreviewCache::default();
        for i in 0..CAPACITY {
            let p = PathBuf::from(format!("/t{i}"));
            let gen = cache.want(&p, 0).unwrap();
            if i > 0 {
                cache.fill(p, 0, gen, Some(text("ok")));
            }
        }
        // /t0 is the oldest key but still pending; filling it touches it before trim.
        let p0 = PathBuf::from("/t0");
        cache.fill(p0.clone(), 0, 0, Some(text("newest")));
        let extra = PathBuf::from("/extra-touch");
        cache.want(&extra, 0);
        assert!(cache.get(&p0, 0).is_some(), "filled entry must move to MRU before trim");
        assert!(cache.get(Path::new("/t1"), 0).is_none(), "next oldest entry is evicted");
    }

    #[test]
    fn texture_drops_audio_cover_and_animated_reuses_frame_zero_and_evicts_gpu_bytes() {
        let ctx = egui::Context::default();
        let mut out = ctx.run_ui(egui::RawInput::default(), |_| {});
        out.textures_delta.clear();
        let mut cache = PreviewCache::default();

        // Audio cover CPU copy is dropped once uploaded.
        let song = PathBuf::from("/song.mp3");
        let gen = cache.want(&song, 0).unwrap();
        let cover = Arc::new(ColorImage::filled([16, 16], egui::Color32::RED));
        cache.fill(song.clone(), 0, gen, Some(Preview {
            body: PreviewBody::Audio(Box::new(AudioFacts { cover: Some(cover), ..AudioFacts::default() })),
            facts: FileFacts::default(),
            small: None,
        }));
        assert!(cache.texture(&ctx, &song, 0).is_some());
        if let PreviewBody::Audio(audio) = &cache.get(&song, 0).unwrap().body {
            assert!(audio.cover.is_none(), "audio cover CPU copy must be dropped after upload");
        } else {
            panic!("expected audio preview");
        }

        // Animated preview reuses frame 0 texture from texture() without duplicate upload.
        let gif = PathBuf::from("/anim.gif");
        let gen = cache.want(&gif, 0).unwrap();
        let frame0 = Arc::new(ColorImage::filled([8, 8], egui::Color32::GREEN));
        let frame1 = Arc::new(ColorImage::filled([8, 8], egui::Color32::BLUE));
        cache.fill(gif.clone(), 0, gen, Some(Preview {
            body: PreviewBody::Animated {
                frames: Some(Arc::new(vec![(frame0, Duration::from_millis(50)), (frame1, Duration::from_millis(50))])),
                delays: vec![Duration::from_millis(50), Duration::from_millis(50)],
                source: [8, 8],
            },
            facts: FileFacts::default(),
            small: None,
        }));
        let (first_tex, _) = cache.texture(&ctx, &gif, 0).unwrap();
        let animated = cache.animated_textures(&ctx, &gif, 0).unwrap();
        assert_eq!(animated.0.len(), 2);
        assert_eq!(animated.0[0].0.id(), first_tex.id(), "frame 0 must be reused");
        if let PreviewBody::Animated { frames, .. } = &cache.get(&gif, 0).unwrap().body {
            assert!(frames.is_none(), "animated CPU frames must be released after upload");
        } else {
            panic!("expected animated preview");
        }

        // GPU byte budget evicts older textures while keeping the newest slot.
        // Headless egui caps texture sides at 2048 (16 MiB each), so 14 > 192 MiB.
        let big = Arc::new(ColorImage::filled([2048, 2048], egui::Color32::WHITE));
        let mut gpu_cache = PreviewCache::default();
        for i in 0..14 {
            let p = PathBuf::from(format!("/gpu{i}.png"));
            let g = gpu_cache.want(&p, 0).unwrap();
            gpu_cache.fill(p.clone(), 0, g, Some(Preview {
                body: PreviewBody::Image { image: Some(big.clone()), source: big.size },
                facts: FileFacts::default(),
                small: None,
            }));
            assert!(gpu_cache.texture(&ctx, &p, 0).is_some());
        }
        assert!(gpu_cache.gpu_bytes <= GPU_BYTE_CAPACITY);
        assert!(gpu_cache.get(Path::new("/gpu0.png"), 0).is_none());
        assert!(gpu_cache.get(Path::new("/gpu13.png"), 0).is_some());
    }
}
