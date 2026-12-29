//! Line icons in the prototype's stroke (24-unit box, 1.6 stroke, round ends).
//!
//! The SVGs live in `assets/icons/` and are compiled into the binary, so drawing
//! an icon never touches the disk. Each file is parsed once into polylines
//! (`path`, `rect` and `circle` elements; absolute and relative commands, arcs
//! included) and painted through egui's vector shapes.

use std::collections::HashMap;
use std::sync::OnceLock;

use egui::{Color32, Painter, Pos2, Rect, Shape, Stroke, pos2};

use qk_core::{Entry, EntryKind};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Icon {
    ChevronLeft,
    ChevronRight,
    ChevronUp,
    ChevronDown,
    Back,
    Forward,
    House,
    Desktop,
    Documents,
    Downloads,
    Pictures,
    Music,
    Videos,
    Folder,
    FolderPlus,
    File,
    Code,
    Table,
    Archive,
    Trash,
    Restore,
    Drive,
    Eject,
    Plug,
    Mount,
    Search,
    Grid,
    List,
    Columns,
    Gallery,
    Pane,
    Sort,
    SortAsc,
    SortDesc,
    Dots,
    Plus,
    Close,
    Minimize,
    Maximize,
    Expand,
    Tag,
    Info,
    Terminal,
    Pen,
    Copy,
    Cut,
    Paste,
    Open,
    Play,
    Pause,
    Volume,
    VolumeOff,
    Check,
    Lock,
    Stack,
    Gear,
    Appearance,
    Accessibility,
    Keyboard,
    Grip,
    Tv,
    Film,
    Book,
    Briefcase,
    Game,
    Star,
    Heart,
    Camera,
    Cloud,
    Globe,
    Cap,
    Brush,
    Mic,
    Coin,
    Chart,
    Flag,
    Pin,
    Reset,
    Shortcut,
    Redo,
    Convert,
    Wand,
    Phone,
    // File types, one per kind of file (`assets/icons/type-*.svg`).
    TypeGeneric,
    TypeImage,
    TypeVector,
    TypeVideo,
    TypeAudio,
    TypePdf,
    TypeText,
    TypeDocument,
    TypeSpreadsheet,
    TypePresentation,
    TypeArchive,
    TypeDiskImage,
    TypePackage,
    TypeExecutable,
    TypeFont,
    TypeEbook,
    TypeComic,
    Type3d,
    TypeDatabase,
    TypeData,
    TypeLog,
    TypeKey,
    TypeNes,
    TypeSnes,
    TypeGameboy,
    TypeGba,
    TypeN64,
    TypeDs,
    TypeSwitch,
    TypeMegadrive,
    TypeGame,
    TypeSave,
    TypePatch,
    TypeTorrent,
    TypeIso,
    TypePsp,
    TypeGamecube,
    TypeWii,
    TypeRust,
    TypePython,
    TypeGo,
    TypeDart,
    TypeJavascript,
    TypeTypescript,
    TypeReact,
    TypeHtml,
    TypeCss,
    TypeMarkdown,
    TypeShell,
    TypeC,
    TypeCpp,
    TypeLua,
    TypeJava,
    TypeKotlin,
    TypeDocker,
    TypeGit,
}

macro_rules! icon_assets {
    ($($icon:ident => $name:literal),* $(,)?) => {
        impl Icon {
            pub const ALL: &'static [Icon] = &[$(Icon::$icon),*];

            /// Embedded SVG, also rendered by the native drag worker.
            pub fn source(self) -> &'static str {
                match self {
                    $(Icon::$icon => include_str!(concat!("../../../assets/icons/", $name, ".svg")),)*
                }
            }

            /// The asset's file name, without `.svg`.
            pub fn name(self) -> &'static str {
                match self {
                    $(Icon::$icon => $name,)*
                }
            }
        }
    };
}

icon_assets! {
    ChevronLeft => "chevron-left",
    ChevronRight => "chevron-right",
    ChevronUp => "chevron-up",
    ChevronDown => "chevron-down",
    Back => "back",
    Forward => "forward",
    House => "house",
    Desktop => "desktop",
    Documents => "documents",
    Downloads => "downloads",
    Pictures => "pictures",
    Music => "music",
    Videos => "videos",
    Folder => "folder",
    FolderPlus => "folder-plus",
    File => "file",
    Code => "code",
    Table => "table",
    Archive => "archive",
    Trash => "trash",
    Restore => "restore",
    Drive => "drive",
    Eject => "eject",
    Plug => "plug",
    Mount => "mount",
    Search => "search",
    Grid => "grid",
    List => "list",
    Columns => "columns",
    Gallery => "gallery",
    Pane => "pane",
    Sort => "sort",
    SortAsc => "sort-asc",
    SortDesc => "sort-desc",
    Dots => "dots",
    Plus => "plus",
    Close => "close",
    Minimize => "minimize",
    Maximize => "maximize",
    Expand => "expand",
    Tag => "tag",
    Info => "info",
    Terminal => "terminal",
    Pen => "pen",
    Copy => "copy",
    Cut => "cut",
    Paste => "paste",
    Open => "open",
    Play => "play",
    Pause => "pause",
    Volume => "volume",
    VolumeOff => "volume-off",
    Check => "check",
    Lock => "lock",
    Stack => "stack",
    Gear => "gear",
    Appearance => "appearance",
    Accessibility => "accessibility",
    Keyboard => "keyboard",
    Grip => "grip",
    Tv => "tv",
    Film => "film",
    Book => "book",
    Briefcase => "briefcase",
    Game => "game",
    Star => "star",
    Heart => "heart",
    Camera => "camera",
    Cloud => "cloud",
    Globe => "globe",
    Cap => "cap",
    Brush => "brush",
    Mic => "mic",
    Coin => "coin",
    Chart => "chart",
    Flag => "flag",
    Pin => "pin",
    Reset => "reset",
    Shortcut => "shortcut",
    Redo => "redo",
    Convert => "convert",
    Wand => "wand",
    Phone => "phone",
    TypeGeneric => "type-generic",
    TypeImage => "type-image",
    TypeVector => "type-vector",
    TypeVideo => "type-video",
    TypeAudio => "type-audio",
    TypePdf => "type-pdf",
    TypeText => "type-text",
    TypeDocument => "type-document",
    TypeSpreadsheet => "type-spreadsheet",
    TypePresentation => "type-presentation",
    TypeArchive => "type-archive",
    TypeDiskImage => "type-disk-image",
    TypePackage => "type-package",
    TypeExecutable => "type-executable",
    TypeFont => "type-font",
    TypeEbook => "type-ebook",
    TypeComic => "type-comic",
    Type3d => "type-3d",
    TypeDatabase => "type-database",
    TypeData => "type-data",
    TypeLog => "type-log",
    TypeKey => "type-key",
    TypeNes => "type-nes",
    TypeSnes => "type-snes",
    TypeGameboy => "type-gameboy",
    TypeGba => "type-gba",
    TypeN64 => "type-n64",
    TypeDs => "type-ds",
    TypeSwitch => "type-switch",
    TypeMegadrive => "type-megadrive",
    TypeGame => "type-game",
    TypeSave => "type-save",
    TypePatch => "type-patch",
    TypeTorrent => "type-torrent",
    TypeIso => "type-iso",
    TypePsp => "type-psp",
    TypeGamecube => "type-gamecube",
    TypeWii => "type-wii",
    TypeRust => "type-rust",
    TypePython => "type-python",
    TypeGo => "type-go",
    TypeDart => "type-dart",
    TypeJavascript => "type-javascript",
    TypeTypescript => "type-typescript",
    TypeReact => "type-react",
    TypeHtml => "type-html",
    TypeCss => "type-css",
    TypeMarkdown => "type-markdown",
    TypeShell => "type-shell",
    TypeC => "type-c",
    TypeCpp => "type-cpp",
    TypeLua => "type-lua",
    TypeJava => "type-java",
    TypeKotlin => "type-kotlin",
    TypeDocker => "type-docker",
    TypeGit => "type-git",
}

/// One drawable run of an icon, in the 24-unit box.
#[derive(Clone, Debug)]
struct Run {
    points: Vec<(f32, f32)>,
    closed: bool,
    fill: bool,
    /// Stroke width in box units.
    width: f32,
}

fn parsed() -> &'static HashMap<Icon, Vec<Run>> {
    static CACHE: OnceLock<HashMap<Icon, Vec<Run>>> = OnceLock::new();
    CACHE.get_or_init(|| Icon::ALL.iter().map(|icon| (*icon, parse_svg(icon.source()))).collect())
}

fn parse_svg(text: &str) -> Vec<Run> {
    let default_width = attr(text, "stroke-width").and_then(|v| v.parse().ok()).unwrap_or(1.6);
    let mut runs = Vec::new();
    for chunk in text.split('<').skip(1) {
        let tag: String = chunk.chars().take_while(|c| c.is_ascii_alphabetic()).collect();
        let fill = attr(chunk, "fill").map(|f| f != "none").unwrap_or(false);
        let width = attr(chunk, "stroke-width").and_then(|v| v.parse().ok()).unwrap_or(default_width);
        let num = |name: &str| attr(chunk, name).and_then(|v| v.parse::<f32>().ok()).unwrap_or(0.0);
        let mut push = |points: Vec<(f32, f32)>, closed: bool| {
            runs.push(Run { points, closed, fill, width });
        };
        match tag.as_str() {
            "path" => {
                if let Some(data) = attr(chunk, "d") {
                    for (points, closed) in parse_path(&data) {
                        push(points, closed);
                    }
                }
            }
            "rect" => push(rounded_rect(num("x"), num("y"), num("width"), num("height"), num("rx")), true),
            "circle" => push(ellipse(num("cx"), num("cy"), num("r"), num("r")), true),
            _ => {}
        }
    }
    runs
}

fn attr(chunk: &str, name: &str) -> Option<String> {
    let needle = format!(" {name}=\"");
    let start = chunk.find(&needle)? + needle.len();
    let rest = &chunk[start..];
    let end = rest.find('"')?;
    Some(rest[..end].to_string())
}

fn ellipse(cx: f32, cy: f32, rx: f32, ry: f32) -> Vec<(f32, f32)> {
    const STEPS: usize = 24;
    (0..STEPS)
        .map(|i| {
            let t = i as f32 / STEPS as f32 * std::f32::consts::TAU;
            (cx + rx * t.cos(), cy + ry * t.sin())
        })
        .collect()
}

fn rounded_rect(x: f32, y: f32, w: f32, h: f32, r: f32) -> Vec<(f32, f32)> {
    let r = r.min(w * 0.5).min(h * 0.5);
    if r <= 0.0 {
        return vec![(x, y), (x + w, y), (x + w, y + h), (x, y + h)];
    }
    let mut points = Vec::new();
    let corners = [
        (x + w - r, y + r, -90.0f32),
        (x + w - r, y + h - r, 0.0),
        (x + r, y + h - r, 90.0),
        (x + r, y + r, 180.0),
    ];
    for (cx, cy, start) in corners {
        for step in 0..=4 {
            let angle = (start + step as f32 * 22.5).to_radians();
            points.push((cx + r * angle.cos(), cy + r * angle.sin()));
        }
    }
    points
}

/// Path data into polylines. Supports M L H V C S Q A Z, absolute and relative,
/// with implicit command repetition.
fn parse_path(data: &str) -> Vec<(Vec<(f32, f32)>, bool)> {
    let tokens = tokenize(data);
    let mut out = Vec::new();
    let mut current: Vec<(f32, f32)> = Vec::new();
    let mut cursor = (0.0f32, 0.0f32);
    let mut start = cursor;
    let mut last_control: Option<(f32, f32)> = None;
    let mut command = 'M';
    let mut i = 0;

    let flush = |current: &mut Vec<(f32, f32)>, out: &mut Vec<(Vec<(f32, f32)>, bool)>, closed: bool| {
        if !current.is_empty() {
            out.push((std::mem::take(current), closed));
        }
    };

    while i < tokens.len() {
        if let Token::Command(c) = tokens[i] {
            command = c;
            i += 1;
            if c == 'Z' || c == 'z' {
                // A path that already came back to its start would close onto a
                // zero-length segment, and the stroke draws a spike there.
                if current.len() > 2 {
                    let (first, last) = (current[0], current[current.len() - 1]);
                    if (first.0 - last.0).abs() < 0.05 && (first.1 - last.1).abs() < 0.05 {
                        current.pop();
                    }
                }
                flush(&mut current, &mut out, true);
                cursor = start;
                continue;
            }
        }
        let relative = command.is_ascii_lowercase();
        let arity = match command.to_ascii_uppercase() {
            'M' | 'L' | 'T' => 2,
            'H' | 'V' => 1,
            'C' => 6,
            'S' | 'Q' => 4,
            'A' => 7,
            _ => {
                i += 1;
                continue;
            }
        };
        let mut n = Vec::with_capacity(arity);
        while n.len() < arity {
            match tokens.get(i) {
                Some(Token::Number(v)) => {
                    n.push(*v);
                    i += 1;
                }
                _ => break,
            }
        }
        if n.len() < arity {
            break;
        }
        let (ox, oy) = if relative { cursor } else { (0.0, 0.0) };
        match command.to_ascii_uppercase() {
            'M' => {
                flush(&mut current, &mut out, false);
                cursor = (ox + n[0], oy + n[1]);
                start = cursor;
                current.push(cursor);
                // Further pairs after a move are line-tos.
                command = if relative { 'l' } else { 'L' };
                last_control = None;
            }
            'L' => {
                cursor = (ox + n[0], oy + n[1]);
                current.push(cursor);
                last_control = None;
            }
            'H' => {
                cursor = (if relative { cursor.0 + n[0] } else { n[0] }, cursor.1);
                current.push(cursor);
                last_control = None;
            }
            'V' => {
                cursor = (cursor.0, if relative { cursor.1 + n[0] } else { n[0] });
                current.push(cursor);
                last_control = None;
            }
            'C' | 'S' => {
                let (c1, c2, end) = if command.eq_ignore_ascii_case(&'C') {
                    ((ox + n[0], oy + n[1]), (ox + n[2], oy + n[3]), (ox + n[4], oy + n[5]))
                } else {
                    let c1 = match last_control {
                        Some((lx, ly)) => (2.0 * cursor.0 - lx, 2.0 * cursor.1 - ly),
                        None => cursor,
                    };
                    (c1, (ox + n[0], oy + n[1]), (ox + n[2], oy + n[3]))
                };
                let p0 = cursor;
                for step in 1..=10 {
                    let t = step as f32 / 10.0;
                    let u = 1.0 - t;
                    let x = u * u * u * p0.0
                        + 3.0 * u * u * t * c1.0
                        + 3.0 * u * t * t * c2.0
                        + t * t * t * end.0;
                    let y = u * u * u * p0.1
                        + 3.0 * u * u * t * c1.1
                        + 3.0 * u * t * t * c2.1
                        + t * t * t * end.1;
                    current.push((x, y));
                }
                cursor = end;
                last_control = Some(c2);
            }
            'Q' => {
                let (q, end) = ((ox + n[0], oy + n[1]), (ox + n[2], oy + n[3]));
                let p0 = cursor;
                for step in 1..=8 {
                    let t = step as f32 / 8.0;
                    let u = 1.0 - t;
                    current.push((
                        u * u * p0.0 + 2.0 * u * t * q.0 + t * t * end.0,
                        u * u * p0.1 + 2.0 * u * t * q.1 + t * t * end.1,
                    ));
                }
                cursor = end;
                last_control = None;
            }
            'A' => {
                let end = (ox + n[5], oy + n[6]);
                arc(&mut current, cursor, n[0], n[1], n[2], n[3] != 0.0, n[4] != 0.0, end);
                cursor = end;
                last_control = None;
            }
            _ => {}
        }
        if current.is_empty() {
            current.push(cursor);
        }
    }
    flush(&mut current, &mut out, false);
    out
}

/// SVG elliptical arc (endpoint form) sampled into `out`.
#[allow(clippy::too_many_arguments)]
fn arc(
    out: &mut Vec<(f32, f32)>,
    from: (f32, f32),
    rx: f32,
    ry: f32,
    rotation: f32,
    large: bool,
    sweep: bool,
    to: (f32, f32),
) {
    let (mut rx, mut ry) = (rx.abs(), ry.abs());
    if rx == 0.0 || ry == 0.0 {
        out.push(to);
        return;
    }
    let phi = rotation.to_radians();
    let (cos, sin) = (phi.cos(), phi.sin());
    let dx = (from.0 - to.0) * 0.5;
    let dy = (from.1 - to.1) * 0.5;
    let x1 = cos * dx + sin * dy;
    let y1 = -sin * dx + cos * dy;
    let lambda = (x1 * x1) / (rx * rx) + (y1 * y1) / (ry * ry);
    if lambda > 1.0 {
        rx *= lambda.sqrt();
        ry *= lambda.sqrt();
    }
    let num = rx * rx * ry * ry - rx * rx * y1 * y1 - ry * ry * x1 * x1;
    let den = rx * rx * y1 * y1 + ry * ry * x1 * x1;
    let mut coef = (num / den).max(0.0).sqrt();
    if large == sweep {
        coef = -coef;
    }
    let cx1 = coef * rx * y1 / ry;
    let cy1 = -coef * ry * x1 / rx;
    let cx = cos * cx1 - sin * cy1 + (from.0 + to.0) * 0.5;
    let cy = sin * cx1 + cos * cy1 + (from.1 + to.1) * 0.5;
    let angle = |ux: f32, uy: f32, vx: f32, vy: f32| (ux * vy - uy * vx).atan2(ux * vx + uy * vy);
    let theta = angle(1.0, 0.0, (x1 - cx1) / rx, (y1 - cy1) / ry);
    let mut delta = angle((x1 - cx1) / rx, (y1 - cy1) / ry, (-x1 - cx1) / rx, (-y1 - cy1) / ry);
    if !sweep && delta > 0.0 {
        delta -= std::f32::consts::TAU;
    } else if sweep && delta < 0.0 {
        delta += std::f32::consts::TAU;
    }
    let steps = ((delta.abs() / std::f32::consts::TAU) * 24.0).ceil().max(2.0) as usize;
    for step in 1..=steps {
        let t = theta + delta * step as f32 / steps as f32;
        let (x, y) = (rx * t.cos(), ry * t.sin());
        out.push((cos * x - sin * y + cx, sin * x + cos * y + cy));
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Token {
    Command(char),
    Number(f32),
}

fn tokenize(data: &str) -> Vec<Token> {
    let mut tokens = Vec::new();
    let chars: Vec<char> = data.chars().collect();
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        if c.is_ascii_alphabetic() && c != 'e' && c != 'E' {
            tokens.push(Token::Command(c));
            i += 1;
        } else if c.is_ascii_digit() || c == '.' || c == '-' || c == '+' {
            let start = i;
            let mut seen_dot = false;
            if c == '-' || c == '+' {
                i += 1;
            }
            while i < chars.len() {
                let d = chars[i];
                if d.is_ascii_digit() {
                    i += 1;
                } else if d == '.' && !seen_dot {
                    seen_dot = true;
                    i += 1;
                } else if (d == 'e' || d == 'E') && i + 1 < chars.len() {
                    i += 1;
                    if chars[i] == '-' || chars[i] == '+' {
                        i += 1;
                    }
                } else {
                    break;
                }
            }
            let text: String = chars[start..i].iter().collect();
            if let Ok(value) = text.parse::<f32>() {
                tokens.push(Token::Number(value));
            }
        } else {
            i += 1;
        }
    }
    tokens
}

/// Paints `icon` centred in `rect`, scaled to the smaller side.
pub fn paint(painter: &Painter, rect: Rect, icon: Icon, color: Color32) {
    let Some(runs) = parsed().get(&icon) else { return };
    let scale = rect.width().min(rect.height()) / 24.0;
    // The 24-unit grid starts on a pixel, and strokes are whole pixels: at
    // 125 % or 150 % a 1.5 pt line would otherwise smear across two.
    let ppp = painter.pixels_per_point();
    let snap = |v: f32| (v * ppp).round() / ppp;
    let origin = pos2(snap(rect.center().x - 12.0 * scale), snap(rect.center().y - 12.0 * scale));
    let to_screen = |(x, y): (f32, f32)| -> Pos2 { pos2(origin.x + x * scale, origin.y + y * scale) };

    for run in runs {
        let points: Vec<Pos2> = run.points.iter().copied().map(to_screen).collect();
        let width = ((run.width * scale * ppp).round().max(1.0)) / ppp;
        if run.fill {
            painter.add(Shape::convex_polygon(points, color, Stroke::NONE));
            continue;
        }
        // A zero-length run is a dot (`h.01`): draw the round cap it stands for.
        let extent = points.iter().fold(0.0f32, |acc, p| acc.max((*p - points[0]).length()));
        if extent < 0.5 {
            painter.circle_filled(points[0], width * 0.6, color);
            continue;
        }
        let stroke = Stroke::new(width, color);
        if run.closed {
            painter.add(Shape::closed_line(points, stroke));
        } else {
            // Round caps: egui lines end square, so a small disc softens each end.
            let (first, last) = (points[0], points[points.len() - 1]);
            painter.add(Shape::line(points, stroke));
            painter.circle_filled(first, width * 0.5, color);
            painter.circle_filled(last, width * 0.5, color);
        }
    }
}

/// Icon for a file entry, based on its extension.
pub fn icon_for(entry: &Entry) -> Icon {
    icon_for_name(&entry.display_name(), entry.kind)
}

/// Same mapping for places where only the name and kind exist (search results).
pub fn icon_for_name(name: &str, kind: EntryKind) -> Icon {
    if kind == EntryKind::Dir {
        return Icon::Folder;
    }
    if let Some(icon) = icon_for_whole_name(name) {
        return icon;
    }
    let extension = name
        .rsplit_once('.')
        .map(|(_, ext)| ext)
        .unwrap_or_default();
    // Every recognized extension fits this small ASCII buffer.
    // Unknown/Unicode extensions keep the generic icon without allocating.
    let mut lower = [0_u8; 16];
    if extension.len() > lower.len() || !extension.is_ascii() { return Icon::TypeGeneric; }
    for (out, byte) in lower.iter_mut().zip(extension.bytes()) { *out = byte.to_ascii_lowercase(); }
    let extension = std::str::from_utf8(&lower[..extension.len()]).unwrap_or_default();
    match extension {
        "png" | "jpg" | "jpeg" | "gif" | "webp" | "avif" | "heic" | "heif" | "bmp" | "tif"
        | "tiff" | "ico" | "jxl" | "raw" | "dng" | "cr2" | "cr3" | "nef" | "arw" | "raf" | "orf"
        | "rw2" | "pef" | "psd" | "xcf" | "kra" | "tga" | "exr" | "hdr" | "qoi" | "dds" | "jp2"
        | "pcx" => Icon::TypeImage,
        "svg" | "ai" | "eps" => Icon::TypeVector,
        ext if qk_core::format::is_video(ext) => Icon::TypeVideo,
        ext if qk_core::is_audio(ext) => Icon::TypeAudio,
        "mid" | "midi" | "wma" | "aiff" | "aif" => Icon::TypeAudio,
        "pdf" => Icon::TypePdf,
        "txt" => Icon::TypeText,
        "odt" | "doc" | "docx" | "rtf" | "pages" => Icon::TypeDocument,
        "csv" | "tsv" | "ods" | "xlsx" | "xls" | "numbers" => Icon::TypeSpreadsheet,
        "ppt" | "pptx" | "odp" => Icon::TypePresentation,
        "zip" | "tar" | "gz" | "tgz" | "xz" | "txz" | "7z" | "rar" | "zst" | "bz2" | "lz"
        | "lzma" | "cab" => Icon::TypeArchive,
        // `.iso` holds a game as often as an installer: its own disc, for both.
        "iso" => Icon::TypeIso,
        "img" | "dmg" | "vhd" | "vmdk" | "vdi" | "qcow2" => Icon::TypeDiskImage,
        "deb" | "rpm" | "flatpak" | "flatpakref" | "snap" | "apk" | "msi" | "pkg" => {
            Icon::TypePackage
        }
        "appimage" | "exe" | "bin" | "run" | "out" | "elf" => Icon::TypeExecutable,
        "ttf" | "otf" | "woff" | "woff2" | "pfb" => Icon::TypeFont,
        "epub" | "mobi" | "azw" | "azw3" | "fb2" | "djvu" => Icon::TypeEbook,
        "cbz" | "cbr" | "cb7" | "cbt" => Icon::TypeComic,
        "blend" | "obj" | "stl" | "glb" | "gltf" | "fbx" | "3mf" | "ply" | "step" | "stp" => {
            Icon::Type3d
        }
        "sqlite" | "sqlite3" | "db" | "sql" | "mdb" | "accdb" => Icon::TypeDatabase,
        "json" | "jsonc" | "json5" | "yaml" | "yml" | "toml" | "xml" | "ini" | "conf" | "cfg"
        | "env" | "plist" | "properties" | "lock" => Icon::TypeData,
        "log" => Icon::TypeLog,
        "pem" | "key" | "crt" | "cer" | "gpg" | "asc" | "pub" | "p12" | "pfx" | "csr" => {
            Icon::TypeKey
        }
        // Games: the cartridge or card each console takes.
        "nes" | "fds" | "unf" => Icon::TypeNes,
        "sfc" | "smc" => Icon::TypeSnes,
        "gb" | "gbc" => Icon::TypeGameboy,
        "gba" => Icon::TypeGba,
        "n64" | "z64" | "v64" => Icon::TypeN64,
        "nds" | "3ds" | "cia" | "dsi" => Icon::TypeDs,
        "nsp" | "xci" | "nsz" | "xcz" => Icon::TypeSwitch,
        // `.md` stays Markdown: far more common here than a Mega Drive dump.
        "gen" | "smd" | "sms" | "gg" | "32x" => Icon::TypeMegadrive,
        "cso" | "pbp" => Icon::TypePsp,
        "gcm" | "gcz" => Icon::TypeGamecube,
        "wbfs" | "wia" | "wad" => Icon::TypeWii,
        "cue" | "chd" | "gdi" | "rvz" => Icon::TypeGame,
        "sav" | "srm" | "state" => Icon::TypeSave,
        "ips" | "bps" | "ups" | "xdelta" => Icon::TypePatch,
        "torrent" => Icon::TypeTorrent,
        // Languages.
        "rs" => Icon::TypeRust,
        "py" | "pyw" | "pyi" | "ipynb" => Icon::TypePython,
        "go" => Icon::TypeGo,
        "dart" => Icon::TypeDart,
        "js" | "mjs" | "cjs" => Icon::TypeJavascript,
        "ts" | "mts" | "cts" => Icon::TypeTypescript,
        "jsx" | "tsx" => Icon::TypeReact,
        "html" | "htm" | "xhtml" => Icon::TypeHtml,
        "css" | "scss" | "sass" | "less" => Icon::TypeCss,
        "md" | "markdown" | "mdx" => Icon::TypeMarkdown,
        "sh" | "bash" | "zsh" | "fish" | "bat" | "cmd" | "ps1" => Icon::TypeShell,
        "c" | "h" => Icon::TypeC,
        "cpp" | "cc" | "cxx" | "hpp" | "hh" | "hxx" => Icon::TypeCpp,
        "lua" => Icon::TypeLua,
        "java" | "jar" | "class" => Icon::TypeJava,
        "kt" | "kts" => Icon::TypeKotlin,
        "diff" | "patch" => Icon::TypeGit,
        "rb" | "php" | "swift" | "cs" | "zig" | "nix" | "vue" | "svelte" | "hs" | "ex" | "exs"
        | "erl" | "scala" | "r" | "jl" | "pl" => Icon::Code,
        _ => Icon::TypeGeneric,
    }
}

/// Files known by their whole name rather than an extension (`Dockerfile`, `Cargo.toml`).
fn icon_for_whole_name(name: &str) -> Option<Icon> {
    let groups: &[(&[&str], Icon)] = &[
        (&["makefile", "gnumakefile", "justfile"], Icon::TypeShell),
        (&["cargo.toml", "cargo.lock"], Icon::TypeRust),
        (&["package.json", "package-lock.json"], Icon::TypeJavascript),
        (&["pubspec.yaml", "pubspec.lock"], Icon::TypeDart),
        (&["go.mod", "go.sum"], Icon::TypeGo),
        (&["pyproject.toml", "requirements.txt"], Icon::TypePython),
        (&[".dockerignore"], Icon::TypeDocker),
    ];
    for (names, icon) in groups {
        if names.iter().any(|known| name.eq_ignore_ascii_case(known)) { return Some(*icon); }
    }
    for prefix in ["dockerfile", "containerfile", "docker-compose.", "compose.y", ".git"] {
        if name.get(..prefix.len()).is_some_and(|s| s.eq_ignore_ascii_case(prefix)) {
            return Some(if prefix == ".git" { Icon::TypeGit } else { Icon::TypeDocker });
        }
    }
    None
}

/// Icon for a sidebar place.
pub fn place_icon(icon: qk_core::PlaceIcon) -> Icon {
    use qk_core::PlaceIcon as P;
    match icon {
        P::Home => Icon::House,
        P::Desktop => Icon::Desktop,
        P::Documents => Icon::Documents,
        P::Downloads => Icon::Downloads,
        P::Pictures => Icon::Pictures,
        P::Music => Icon::Music,
        P::Videos => Icon::Videos,
        P::Drive => Icon::Drive,
        P::Trash => Icon::Trash,
        P::Folder => Icon::Folder,
        P::Tv => Icon::Tv,
        P::Film => Icon::Film,
        P::Book => Icon::Book,
        P::Briefcase => Icon::Briefcase,
        P::Code => Icon::Code,
        P::Game => Icon::Game,
        P::Star => Icon::Star,
        P::Heart => Icon::Heart,
        P::Camera => Icon::Camera,
        P::Cloud => Icon::Cloud,
        P::Globe => Icon::Globe,
        P::Cap => Icon::Cap,
        P::Brush => Icon::Brush,
        P::Mic => Icon::Mic,
        P::Coin => Icon::Coin,
        P::Chart => Icon::Chart,
        P::Flag => Icon::Flag,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_relative_commands_and_arcs() {
        let runs = parse_path("m6 9.5 6 6 6-6");
        assert_eq!(runs.len(), 1);
        assert_eq!(runs[0].0, vec![(6.0, 9.5), (12.0, 15.5), (18.0, 9.5)]);

        let closed = parse_path("M7 3h7l4 4v14H7z");
        assert!(closed[0].1, "z fecha o caminho");
        assert_eq!(closed[0].0.last(), Some(&(7.0, 21.0)));

        let arc = parse_path("M3.5 7.5a2 2 0 0 1 2-2H10");
        let end_of_arc = arc[0].0.iter().position(|p| (p.0 - 5.5).abs() < 0.01 && (p.1 - 5.5).abs() < 0.01);
        assert!(end_of_arc.is_some(), "the arc ends at (5.5, 5.5): {:?}", arc[0].0);
    }

    #[test]
    fn file_types_pick_their_icon() {
        let file = |name: &str| icon_for_name(name, EntryKind::File);
        assert_eq!(file("Cargo.toml"), Icon::TypeRust);
        assert_eq!(file("Dockerfile.dev"), Icon::TypeDocker);
        assert_eq!(file(".gitignore"), Icon::TypeGit);
        assert_eq!(file("Zelda.GBA"), Icon::TypeGba);
        assert_eq!(file("notas.md"), Icon::TypeMarkdown);
        assert_eq!(file("Akira 01.cbz"), Icon::TypeComic);
        assert_eq!(file("jogo.cue"), Icon::TypeGame);
        assert_eq!(file("Fedora.iso"), Icon::TypeIso);
        assert_eq!(file("Gran Turismo.cso"), Icon::TypePsp);
        assert_eq!(file("Fedora-44.x86_64.TORRENT"), Icon::TypeTorrent);
        assert_eq!(file("sem-extensao"), Icon::TypeGeneric);
        assert_eq!(icon_for_name("src.rs", EntryKind::Dir), Icon::Folder);
    }

    #[test]
    fn no_stroke_turns_back_on_itself() {
        // A stroke that reverses in place draws a spike past the icon's edge.
        for icon in Icon::ALL {
            for run in parsed()[icon].iter().filter(|r| !r.fill) {
                let mut points = run.points.clone();
                if run.closed {
                    points.push(points[0]);
                    points.push(points[1]);
                }
                for w in points.windows(3) {
                    let (a, b) = ((w[1].0 - w[0].0, w[1].1 - w[0].1), (w[2].0 - w[1].0, w[2].1 - w[1].1));
                    let (la, lb) = (a.0.hypot(a.1), b.0.hypot(b.1));
                    if la < 0.01 || lb < 0.01 {
                        continue;
                    }
                    let cos = (a.0 * b.0 + a.1 * b.1) / (la * lb);
                    assert!(cos > -0.95, "{icon:?} turns back on itself at {:?}", w[1]);
                }
            }
        }
    }

    #[test]
    fn every_icon_parses_into_runs() {
        for icon in Icon::ALL {
            let runs = &parsed()[icon];
            assert!(!runs.is_empty(), "empty icon: {icon:?}");
            for run in runs {
                for (x, y) in &run.points {
                    assert!(
                        (-1.0..=25.0).contains(x) && (-1.0..=25.0).contains(y),
                        "{icon:?} outside the box: {x},{y}"
                    );
                }
            }
        }
    }
}
