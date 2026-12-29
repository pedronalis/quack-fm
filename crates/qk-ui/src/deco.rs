//! Shared drawing vocabulary: rules, single-line labels, row surfaces, buttons,
//! keycaps and empty states. Modules use these so the screen keeps one grammar.

use std::sync::Arc;

use egui::{
    Align, Button, Color32, CornerRadius, FontId, Frame, Galley, Margin, Pos2, Rect, RichText, Stroke,
    StrokeKind, Ui, Vec2, pos2, vec2,
};

use crate::icons::Icon;
use crate::theme::Palette;

/// Lays out a single line, cut with an ellipsis at `max_width`.
pub fn line(ui: &Ui, text: &str, font: FontId, color: Color32, max_width: f32) -> Arc<Galley> {
    let mut job = egui::text::LayoutJob::simple_singleline(text.to_owned(), font, color);
    job.wrap = egui::text::TextWrapping {
        max_width: max_width.max(1.0),
        max_rows: 1,
        break_anywhere: true,
        overflow_character: Some('…'),
    };
    ui.painter().layout_job(job)
}

/// Lays out a single line, eliding the middle when wider than `max_width` so
/// common prefixes and suffixes/extensions remain visible. Returns `(galley, truncated)`.
pub fn line_middle(ui: &Ui, text: &str, font: FontId, color: Color32, max_width: f32) -> (Arc<Galley>, bool) {
    let limit = max_width.max(1.0);
    let width_tenths = (limit * 10.0).round().clamp(0.0, u32::MAX as f32) as u32;
    let family = match &font.family {
        egui::FontFamily::Proportional => 0u8,
        egui::FontFamily::Monospace => 1u8,
        egui::FontFamily::Name(_) => 2u8,
    };
    let cache_id = egui::Id::unique("quack-line-middle-cache");
    let key = (
        text.to_owned(),
        family,
        font.size.to_bits(),
        color.to_array(),
        width_tenths,
        ui.ctx().pixels_per_point().to_bits(),
    );
    if family != 2 {
        if let Some(hit) = ui.ctx().data_mut(|d| {
            d.get_temp_mut_or_default::<LineMiddleCache>(cache_id).get(&key)
        }) {
            return hit;
        }
    }
    let full = line(ui, text, font.clone(), color, f32::INFINITY);
    let out = if full.size().x <= limit {
        (full, false)
    } else {
        let candidate = middle_truncate(text, |s| line(ui, s, font.clone(), color, f32::INFINITY).size().x <= limit);
        (line(ui, &candidate, font, color, limit), true)
    };
    if family != 2 {
        ui.ctx().data_mut(|d| {
            d.get_temp_mut_or_default::<LineMiddleCache>(cache_id).insert(key, out.clone());
        });
    }
    out
}

const LINE_MIDDLE_CACHE_CAP: usize = 512;
type LineMiddleKey = (String, u8, u32, [u8; 4], u32, u32);

#[derive(Default, Clone)]
struct LineMiddleCache {
    map: std::collections::HashMap<LineMiddleKey, (Arc<Galley>, bool)>,
    order: std::collections::VecDeque<LineMiddleKey>,
}

impl LineMiddleCache {
    fn touch(&mut self, key: &LineMiddleKey) {
        if let Some(pos) = self.order.iter().position(|k| k == key) {
            if pos + 1 != self.order.len() {
                if let Some(moved) = self.order.remove(pos) {
                    self.order.push_back(moved);
                }
            }
        }
    }

    fn get(&mut self, key: &LineMiddleKey) -> Option<(Arc<Galley>, bool)> {
        let hit = self.map.get(key).cloned()?;
        self.touch(key);
        Some(hit)
    }

    fn insert(&mut self, key: LineMiddleKey, value: (Arc<Galley>, bool)) {
        if self.map.contains_key(&key) {
            self.map.insert(key.clone(), value);
            self.touch(&key);
            return;
        }
        while self.order.len() >= LINE_MIDDLE_CACHE_CAP {
            if let Some(old) = self.order.pop_front() {
                self.map.remove(&old);
            } else {
                break;
            }
        }
        self.map.insert(key.clone(), value);
        self.order.push_back(key);
    }
}

fn is_combining_or_extend(c: char) -> bool {
    matches!(
        c,
        '\u{0300}'..='\u{036F}'
            | '\u{1AB0}'..='\u{1AFF}'
            | '\u{1DC0}'..='\u{1DFF}'
            | '\u{20D0}'..='\u{20FF}'
            | '\u{FE20}'..='\u{FE2F}'
            | '\u{FE00}'..='\u{FE0F}'
            | '\u{1F3FB}'..='\u{1F3FF}'
    )
}

fn is_regional_indicator(c: char) -> bool {
    matches!(c, '\u{1F1E6}'..='\u{1F1FF}')
}

/// Splits `text` into user-perceived grapheme clusters covering combining marks,
/// variation selectors, Fitzpatrick skin tones, ZWJ sequences, and flag pairs.
fn grapheme_clusters(text: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let mut chars = text.char_indices().peekable();
    while let Some((start, first)) = chars.next() {
        let mut end = start + first.len_utf8();
        let mut ri_count = usize::from(is_regional_indicator(first));
        while let Some(&(idx, next)) = chars.peek() {
            if is_combining_or_extend(next) {
                chars.next();
                end = idx + next.len_utf8();
                continue;
            }
            if next == '\u{200D}' {
                chars.next();
                end = idx + next.len_utf8();
                if let Some((j, after)) = chars.next() {
                    end = j + after.len_utf8();
                }
                continue;
            }
            if ri_count == 1 && is_regional_indicator(next) {
                chars.next();
                end = idx + next.len_utf8();
                ri_count += 1;
                continue;
            }
            break;
        }
        out.push(&text[start..end]);
    }
    out
}

/// Pure grapheme-safe middle truncation guided by a `fits` predicate.
fn middle_truncate(text: &str, mut fits: impl FnMut(&str) -> bool) -> String {
    if fits(text) {
        return text.to_owned();
    }
    let clusters = grapheme_clusters(text);
    let n = clusters.len();
    if n == 0 || !fits("…") {
        return "…".to_owned();
    }
    // Keep a short trailing extension intact (e.g. `.pdf`, `.xlsx`) when present.
    let ext_len = clusters
        .iter()
        .rposition(|&c| c == ".")
        .filter(|&dot| dot > 0 && n - dot <= 9 && dot < n - 1)
        .map_or(0, |dot| n - dot);
    let ext: String = if ext_len > 0 { clusters[n - ext_len..].concat() } else { String::new() };
    let body_len = n - ext_len;

    let build = |keep: usize, keep_ext: bool| -> String {
        let mut out = String::with_capacity(text.len() + 3);
        if keep_ext {
            let pre = (keep * 3 + 2) / 5;
            let post = keep - pre;
            for c in &clusters[..pre] {
                out.push_str(c);
            }
            out.push('…');
            for c in &clusters[body_len - post..body_len] {
                out.push_str(c);
            }
            out.push_str(&ext);
        } else {
            let pre = (keep * 3 + 2) / 5;
            let post = keep - pre;
            for c in &clusters[..pre] {
                out.push_str(c);
            }
            out.push('…');
            for c in &clusters[n - post..] {
                out.push_str(c);
            }
        }
        out
    };

    let (max_keep, keep_ext) = if ext_len > 0 && fits(&build(0, true)) {
        (body_len.saturating_sub(1), true)
    } else {
        (n.saturating_sub(1), false)
    };
    let mut lo = 0usize;
    let mut hi = max_keep;
    let mut best = build(0, keep_ext);
    while lo <= hi {
        let mid = lo + (hi - lo) / 2;
        let cand = build(mid, keep_ext);
        if fits(&cand) {
            best = cand;
            lo = mid + 1;
        } else if mid == 0 {
            break;
        } else {
            hi = mid - 1;
        }
    }
    best
}

/// Draws a single line left-aligned and vertically centred in `rect`, using
/// middle ellipsis when truncated. Returns `(drawn_rect, truncated)`.
pub fn label_middle_in(ui: &Ui, rect: Rect, text: &str, font: FontId, color: Color32) -> (Rect, bool) {
    let (galley, truncated) = line_middle(ui, text, font, color, rect.width());
    let pos = pos2(rect.left(), rect.center().y - galley.size().y * 0.5);
    let drawn = Rect::from_min_size(pos, galley.size());
    ui.painter().galley(pos, galley, color);
    (drawn, truncated)
}

/// Draws a line of text left-aligned and vertically centred in `rect`.
pub fn label_in(ui: &Ui, rect: Rect, text: &str, font: FontId, color: Color32) -> Rect {
    let galley = line(ui, text, font, color, rect.width());
    let pos = pos2(rect.left(), rect.center().y - galley.size().y * 0.5);
    let drawn = Rect::from_min_size(pos, galley.size());
    ui.painter().galley(pos, galley, color);
    drawn
}

/// Draws a line of text right-aligned and vertically centred in `rect`.
pub fn label_right(ui: &Ui, rect: Rect, text: &str, font: FontId, color: Color32) -> Rect {
    let galley = line(ui, text, font, color, rect.width());
    let pos = pos2(rect.right() - galley.size().x, rect.center().y - galley.size().y * 0.5);
    let drawn = Rect::from_min_size(pos, galley.size());
    ui.painter().galley(pos, galley, color);
    drawn
}

/// A line that opens a page on the web, right-aligned in `area` with its mark after it.
/// Returns where it is and whether it was clicked.
pub fn web_link(ui: &Ui, palette: &Palette, area: Rect, text: &str, font: FontId, color: Color32) -> (Rect, bool) {
    let mark = Rect::from_center_size(pos2(area.right() - 6.0, area.center().y), egui::Vec2::splat(12.0));
    let words = Rect::from_min_max(area.min, pos2(mark.center().x - 11.0, area.bottom()));
    let drawn = label_right(ui, words, text, font, color).union(mark);
    let response = ui.interact(drawn.expand2(vec2(4.0, 3.0)), egui::Id::unique(("quack-web-link", text)), egui::Sense::click());
    response.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Link, true, text));
    crate::icons::paint(ui.painter(), mark, Icon::Open, if response.hovered() { palette.text } else { color });
    if response.has_focus() {
        focus_ring(ui.painter(), response.rect, CornerRadius::same(4), palette);
    }
    (drawn, response.on_hover_cursor(egui::CursorIcon::PointingHand).clicked())
}

/// Draws a line of text centred in `rect`.
pub fn label_center(ui: &Ui, rect: Rect, text: &str, font: FontId, color: Color32) -> Rect {
    let galley = line(ui, text, font, color, rect.width());
    let pos = pos2(rect.center().x - galley.size().x * 0.5, rect.center().y - galley.size().y * 0.5);
    let drawn = Rect::from_min_size(pos, galley.size());
    ui.painter().galley(pos, galley, color);
    drawn
}

/// The shared action button. Primary is the filled paper button (Open, Create);
/// the rest are outlined.
pub fn button(ui: &mut Ui, palette: &Palette, label: &str, primary: bool) -> bool {
    let text = RichText::new(label).font(palette.medium_font(13.0)).color(if primary {
        palette.primary_text
    } else {
        palette.text
    });
    let radius = CornerRadius::same(8);
    let mut button = Button::new(text).min_size(vec2(84.0, 34.0)).corner_radius(radius);
    button = if primary {
        button.fill(palette.primary_fill).stroke(Stroke::NONE)
    } else {
        button.fill(Color32::TRANSPARENT).stroke(Stroke::new(palette.hairline(), palette.separator_strong))
    };
    let response = ui.add(button);
    response.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, label));
    response.clicked()
}

/// A full-width action with an optional leading icon and trailing shortcut.
#[allow(clippy::too_many_arguments)]
pub fn wide_button_icon(
    ui: &Ui,
    palette: &Palette,
    rect: Rect,
    id_salt: &str,
    icon: Option<Icon>,
    label: &str,
    shortcut: &str,
    primary: bool,
    enabled: bool,
) -> egui::Response {
    let sense = if enabled { egui::Sense::click() } else { egui::Sense::hover() };
    let response = ui.interact(rect, egui::Id::unique(("quack-wide-button", id_salt)), sense);
    let a11y_label = if label.is_empty() { id_salt } else { label };
    response.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, enabled, a11y_label));
    let painter = ui.painter();
    let radius = CornerRadius::same(8);
    let (text_color, fill) = if !enabled {
        (palette.text_disabled, if primary { palette.raised } else { Color32::TRANSPARENT })
    } else if primary {
        let fill = if response.hovered() { palette.primary_fill.gamma_multiply(0.9) } else { palette.primary_fill };
        (palette.primary_text, fill)
    } else {
        (palette.text, if response.hovered() { palette.hover } else { Color32::TRANSPARENT })
    };
    painter.rect_filled(rect, radius, fill);
    if !primary || !enabled {
        painter.rect_stroke(
            rect,
            radius,
            Stroke::new(palette.hairline(), if enabled { palette.separator_strong } else { palette.separator }),
            StrokeKind::Inside,
        );
    }
    let mut inner = rect.shrink2(vec2(14.0, 0.0));
    if let Some(icon) = icon {
        crate::icons::paint(
            painter,
            Rect::from_center_size(pos2(inner.left() + 7.0, rect.center().y), Vec2::splat(14.0)),
            icon,
            text_color,
        );
        inner.min.x += 22.0;
    }
    label_in(ui, inner, label, palette.medium_font(13.0), text_color);
    if !shortcut.is_empty() {
        let key_color = if !enabled {
            palette.text_disabled
        } else if primary {
            palette.primary_text
        } else {
            palette.text_tertiary
        };
        keycap(ui, palette, pos2(inner.right() + 4.0, rect.center().y), shortcut, key_color);
    }
    if enabled && response.hovered() {
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
    }
    response
}

/// A full-width action with its shortcut on the right: filled when primary,
/// outlined otherwise. `id_salt` keeps buttons apart.
pub fn wide_button(
    ui: &Ui,
    palette: &Palette,
    rect: Rect,
    id_salt: &str,
    label: &str,
    shortcut: &str,
    primary: bool,
) -> egui::Response {
    wide_button_icon(ui, palette, rect, id_salt, None, label, shortcut, primary, true)
}

/// A borderless icon that shows a plate on hover; dimmed and inert when disabled.
pub fn icon_button(ui: &Ui, palette: &Palette, rect: Rect, salt: &str, icon: Icon, enabled: bool) -> egui::Response {
    icon_button_labeled(ui, palette, rect, salt, salt, icon, enabled)
}

/// Like [`icon_button`], keeping the widget id separate from the accessible label.
pub fn icon_button_labeled(
    ui: &Ui,
    palette: &Palette,
    rect: Rect,
    salt: &str,
    a11y_label: &str,
    icon: Icon,
    enabled: bool,
) -> egui::Response {
    let response = ui.interact(rect, egui::Id::unique(("quack-icon-button", salt)), egui::Sense::click());
    response.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, enabled, a11y_label));
    let hovered = response.hovered() && enabled;
    if hovered {
        ui.painter().rect_filled(rect, CornerRadius::same(palette.m.icon_button_radius), palette.raised);
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
    }
    let color = if !enabled {
        palette.text_disabled
    } else if hovered {
        palette.text
    } else {
        palette.text_secondary
    };
    crate::icons::paint(ui.painter(), Rect::from_center_size(rect.center(), Vec2::splat(16.0)), icon, color);
    response
}

fn segment_widths(ui: &Ui, palette: &Palette, labels: &[&str]) -> Vec<f32> {
    labels.iter().map(|label| line(ui, label, palette.medium_font(12.5), palette.text, 200.0).size().x + 22.0).collect()
}

/// How wide [`segmented`] draws these labels.
pub fn segmented_width(ui: &Ui, palette: &Palette, labels: &[&str]) -> f32 {
    segment_widths(ui, palette, labels).iter().sum::<f32>() + 6.0
}

/// A small segmented switch; returns the index clicked this frame.
pub fn segmented(ui: &Ui, palette: &Palette, origin: Pos2, id_salt: &str, labels: &[&str], active: usize) -> Option<usize> {
    let font = palette.medium_font(12.5);
    let widths = segment_widths(ui, palette, labels);
    let outer = Rect::from_min_size(origin, vec2(widths.iter().sum::<f32>() + 6.0, 30.0));
    let painter = ui.painter();
    painter.rect_filled(outer, CornerRadius::same(8), palette.sidebar);
    painter.rect_stroke(outer, CornerRadius::same(8), Stroke::new(palette.hairline(), palette.separator), StrokeKind::Inside);
    let mut x = outer.left() + 3.0;
    let mut clicked = None;
    for (index, (label, width)) in labels.iter().zip(&widths).enumerate() {
        let rect = Rect::from_min_size(pos2(x, outer.top() + 3.0), vec2(*width, 24.0));
        let response = ui.interact(rect, egui::Id::unique(("quack-segmented", id_salt, index)), egui::Sense::click());
        let selected = index == active;
        if selected {
            painter.add(float_shadow(palette, 1, 3).as_shape(rect, CornerRadius::same(6)));
            painter.rect_filled(rect, CornerRadius::same(6), palette.raised);
        }
        let color = if selected || response.hovered() { palette.text } else { palette.text_tertiary };
        label_center(ui, rect, label, font.clone(), color);
        if response.clicked() && !selected {
            clicked = Some(index);
        }
        if response.hovered() {
            ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
        }
        x += width;
    }
    clicked
}

/// How wide [`keycap`] draws this key.
pub fn keycap_width(ui: &Ui, palette: &Palette, text: &str) -> f32 {
    line(ui, text, palette.text_font(10.5), palette.text, 120.0).size().x + 10.0
}

/// A keyboard shortcut drawn as a discreet keycap, right-aligned at `right`.
/// Returns the keycap rect.
pub fn keycap(ui: &Ui, palette: &Palette, right: Pos2, text: &str, color: Color32) -> Rect {
    let galley = line(ui, text, palette.text_font(10.5), color, 120.0);
    let size = vec2(galley.size().x + 10.0, 18.0);
    let rect = Rect::from_min_size(pos2(right.x - size.x, right.y - size.y * 0.5), size);
    let painter = ui.painter();
    let border =
        if color == palette.primary_text { color.gamma_multiply(0.35) } else { palette.separator_strong };
    painter.rect_stroke(rect, CornerRadius::same(5), Stroke::new(palette.hairline(), border), StrokeKind::Inside);
    painter.line_segment(
        [pos2(rect.left() + 3.0, rect.bottom() - 0.5), pos2(rect.right() - 3.0, rect.bottom() - 0.5)],
        Stroke::new(palette.hairline(), border),
    );
    painter.galley(
        pos2(rect.center().x - galley.size().x * 0.5, rect.center().y - galley.size().y * 0.5 - 0.5),
        galley,
        color,
    );
    rect
}

/// The colours of the tags a file carries; ids no tag defines any more have none.
pub fn tag_colors(ctx: &egui::Context, tags: &[String]) -> Vec<Color32> {
    if tags.is_empty() {
        return Vec::new();
    }
    crate::tag_set::get(ctx).colors_of(tags).collect()
}

/// Tag dots drawn leftwards from `right`, overlapping slightly like the
/// Finder's. Returns the left edge of what was drawn.
pub fn tag_dots(painter: &egui::Painter, _palette: &Palette, right: Pos2, colors: &[Color32]) -> f32 {
    let mut x = right.x - 3.5;
    for color in colors.iter().rev() {
        painter.circle_filled(pos2(x, right.y), 3.5, *color);
        x -= 6.0;
    }
    if colors.is_empty() { right.x } else { x + 2.5 }
}

/// How wide [`tag_dots`] draws these colours; zero for none.
pub fn tag_dots_width(colors: &[Color32]) -> f32 {
    if colors.is_empty() { 0.0 } else { colors.len() as f32 * 6.0 + 4.0 }
}

/// Hairline, centred on a row of pixels so it stays one pixel sharp.
pub fn rule(painter: &egui::Painter, from: Pos2, to: Pos2, color: Color32, palette: &Palette) {
    let snap = |p: Pos2| {
        if from.y == to.y {
            pos2(p.x, painter.round_to_pixel_center(p.y))
        } else if from.x == to.x {
            pos2(painter.round_to_pixel_center(p.x), p.y)
        } else {
            p
        }
    };
    painter.line_segment([snap(from), snap(to)], Stroke::new(palette.m.rule, color));
}

/// 0 to 1 towards `target` over `secs`, eased out; the target at once
/// under Reduce motion (the style's animation time is zero then).
pub fn ease(ui: &Ui, id: egui::Id, target: bool, secs: f32) -> f32 {
    if ui.style().animation_time == 0.0 {
        return if target { 1.0 } else { 0.0 };
    }
    ui.ctx().animate_bool_with_time_and_easing(id, target, secs, egui::emath::easing::cubic_out)
}

/// How long a hover plate takes to come and go.
pub const HOVER_SECS: f32 = 0.12;

/// The hover plate's fill, fading in and out; `id` follows the item (its
/// path), so the fade stays with it when rows move.
pub fn hover_fill(ui: &Ui, palette: &Palette, id: egui::Id, hovered: bool) -> Option<Color32> {
    let t = ease(ui, id, hovered, HOVER_SECS);
    (t > 0.0).then(|| palette.hover.gamma_multiply(t))
}

/// Selection and hover surface for a row: a soft rounded plate, no colour.
pub fn row_bg(ui: &Ui, painter: &egui::Painter, rect: Rect, palette: &Palette, selected: bool, hover: (egui::Id, bool)) {
    let radius = CornerRadius::same(palette.m.item_radius);
    let fill = hover_fill(ui, palette, hover.0, hover.1 && !selected);
    if selected {
        painter.rect_filled(rect, radius, palette.selection);
        focus_ring(painter, rect, radius, palette);
    } else if let Some(fill) = fill {
        painter.rect_filled(rect, radius, fill);
    }
}

/// Focus outline: the selected item outlined, when Accessibility asks for it.
pub fn focus_ring(painter: &egui::Painter, rect: Rect, radius: CornerRadius, palette: &Palette) {
    if palette.focus_ring {
        painter.rect_stroke(rect, radius, Stroke::new(palette.m.drop_ring, palette.text), egui::StrokeKind::Inside);
    }
}

pub fn row_text(palette: &Palette, selected: bool) -> Color32 {
    if selected { palette.text } else { palette.text_secondary }
}

pub fn row_secondary(palette: &Palette, selected: bool) -> Color32 {
    if selected { palette.text_secondary } else { palette.text_tertiary }
}

pub fn row_icon(palette: &Palette, selected: bool) -> Color32 {
    if selected { palette.text } else { palette.text_tertiary }
}

/// Empty state: an icon, a title and optionally one short line under it.
/// Returns the bottom of what was drawn, for buttons that follow.
pub fn empty_state(
    ui: &Ui,
    rect: Rect,
    palette: &Palette,
    icon: Option<crate::icons::Icon>,
    title: &str,
    detail: &str,
) -> f32 {
    let center = rect.center();
    let mut y = center.y + 9.0;
    if let Some(icon) = icon {
        crate::icons::paint(
            ui.painter(),
            Rect::from_center_size(pos2(center.x, y - 46.0), vec2(34.0, 34.0)),
            icon,
            palette.text_tertiary,
        );
    }
    let title_rect = Rect::from_center_size(pos2(center.x, y), vec2(rect.width() - 48.0, 24.0));
    label_center(ui, title_rect, title, palette.medium_font(17.0), palette.text);
    y += 14.0;
    if !detail.is_empty() {
        let detail_rect = Rect::from_center_size(pos2(center.x, y + 17.0), vec2(rect.width() - 48.0, 20.0));
        label_center(ui, detail_rect, detail, palette.text_font(13.0), palette.text_tertiary);
        y += 30.0;
    }
    y
}

/// Shadow under floating surfaces (menus, dialogs, Quick Look).
pub fn float_shadow(palette: &Palette, offset: i8, blur: u8) -> egui::epaint::Shadow {
    egui::epaint::Shadow {
        offset: [0, offset],
        blur,
        spread: 0,
        color: Color32::from_black_alpha(if palette.dark { 150 } else { 36 }),
    }
}

/// Blocking modal scrim: paints on `Order::Middle` and intercepts pointer/wheel
/// events so clicks behind an open dialog never leak into the file list.
pub fn modal_scrim(ctx: &egui::Context, palette: &Palette, id: egui::Id) {
    let screen = ctx.content_rect();
    egui::Area::new(id).order(egui::Order::Middle).fixed_pos(screen.min).show(ctx, |ui| {
        ui.set_min_size(screen.size());
        ui.painter().rect_filled(screen, CornerRadius::ZERO, palette.scrim);
        let _ = ui.interact(screen, id.with("block"), egui::Sense::click());
    });
}

/// Frame for modal surfaces: prompt and conflict dialog.
pub fn panel_frame(palette: &Palette) -> Frame {
    Frame::NONE
        .fill(palette.dialog)
        .stroke(Stroke::new(palette.m.rule, palette.separator_strong))
        .corner_radius(CornerRadius::same(palette.m.dialog_radius))
        .inner_margin(Margin { left: 26, right: 26, top: 24, bottom: 22 })
        .shadow(float_shadow(palette, 30, 80))
}

/// Vertical hairline on the right edge of `rect`.
pub fn column_divider(painter: &egui::Painter, rect: Rect, palette: &Palette) {
    let x = painter.round_to_pixel_center(rect.right() - 0.5 * palette.hairline());
    painter.line_segment(
        [pos2(x, rect.top()), pos2(x, rect.bottom())],
        Stroke::new(palette.m.rule, palette.separator),
    );
}

/// A refusal or a broken folder: centred, case preserved, in the failure tone.
pub fn notice(ui: &Ui, rect: Rect, palette: &Palette, text: &str) {
    let painter = ui.painter();
    let area = rect.shrink(24.0);
    let mut job =
        egui::text::LayoutJob::simple(text.to_owned(), palette.text_font(12.5), palette.danger, area.width());
    job.halign = Align::Center;
    job.wrap.max_rows = 6;
    let galley = painter.layout_job(job);
    painter.galley(
        pos2(area.center().x - galley.size().x * 0.5, area.center().y - galley.size().y * 0.5),
        galley,
        palette.danger,
    );
}

/// The arrow plate on the lower-left corner of a link's art.
pub fn link_badge(painter: &egui::Painter, palette: &Palette, art: Rect) {
    let square = art.width().min(art.height());
    let ppp = painter.pixels_per_point();
    let snap = |v: f32| (v * ppp).round() / ppp;
    let side = snap((square * 0.42).clamp(11.0, 24.0));
    let left = snap(art.center().x - square / 2.0 - 1.0);
    let bottom = snap(art.center().y + square / 2.0 + 1.0);
    let plate = Rect::from_min_max(pos2(left, bottom - side), pos2(left + side, bottom));
    let radius = CornerRadius::same((side * 0.28) as u8);
    painter.rect(plate, radius, palette.content, Stroke::new(1.0, palette.separator_strong), StrokeKind::Inside);
    // Drawn here rather than from the icon: at 11 px the icon's own margins leave a smudge.
    let at = |x: f32, y: f32| pos2(left + x * side, bottom - side + y * side);
    let stroke = Stroke::new(snap((side * 0.09).max(1.0)), palette.text);
    let tip = at(0.7, 0.3);
    painter.line_segment([at(0.3, 0.7), tip], stroke);
    painter.add(egui::Shape::line(vec![at(0.4, 0.3), tip, at(0.7, 0.6)], stroke));
}

/// Returns `(escape, enter)` for a modal dialog, ignoring Enter on the very
/// first frame the dialog appears so the key that opened it never confirms it.
pub fn modal_keys(ctx: &egui::Context, dialog: &str) -> (bool, bool) {
    let id = egui::Id::unique(("quack-dialog-shown", ctx.viewport_id(), dialog));
    let frame = ctx.cumulative_frame_nr();
    let last = ctx.data(|d| d.get_temp::<u64>(id));
    ctx.data_mut(|d| d.insert_temp(id, frame));
    let shown_before = last.is_some_and(|last| last + 1 == frame);
    let escape = ctx.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::Escape));
    let enter = shown_before && ctx.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::Enter));
    (escape, enter)
}

/// Overwrites a `String`'s UTF-8 buffer with zeros before clearing it.
pub fn wipe_secret_field(secret: &mut String) {
    // SAFETY: zero bytes are valid UTF-8, and we clear the string immediately after.
    let bytes = unsafe { secret.as_bytes_mut() };
    for byte in bytes {
        // SAFETY: mutable reference to owned Vec buffer.
        unsafe { std::ptr::write_volatile(byte, 0) };
    }
    std::sync::atomic::compiler_fence(std::sync::atomic::Ordering::SeqCst);
    secret.clear();
}

#[cfg(test)]
mod tests {
    use super::middle_truncate;

    #[test]
    fn middle_truncate_preserves_extension_and_handles_unicode() {
        let name = "Relatório_financeiro_consolidado_2026_final_v3.pdf";
        let got = middle_truncate(name, |s| s.chars().count() <= 24);
        assert!(got.contains('…'));
        assert!(got.starts_with("Relat"));
        assert!(got.ends_with("v3.pdf"));
        assert!(got.chars().count() <= 24);

        let cjk = "日本語ファイル名の非常に長いテスト文書_2026_最終版.xlsx";
        let got_cjk = middle_truncate(cjk, |s| s.chars().count() <= 16);
        assert!(got_cjk.contains('…'));
        assert!(got_cjk.ends_with(".xlsx"));

        let no_ext = "abcdefghijklmnopqrstuvwxyz0123456789";
        let got_no_ext = middle_truncate(no_ext, |s| s.chars().count() <= 12);
        assert!(got_no_ext.starts_with("abc"));
        assert!(got_no_ext.ends_with("789"));

        assert_eq!(middle_truncate("curto.txt", |s| s.chars().count() <= 20), "curto.txt");
        assert_eq!(middle_truncate("muito_longo.txt", |_| false), "…");

        // Combining marks, ZWJ sequences and flag pairs are never split mid-grapheme.
        let accented = "cafe\u{0301}_relatorio_de\u{0301}bito_final.pdf";
        let truncated_acc = middle_truncate(accented, |s| super::grapheme_clusters(s).len() <= 14);
        assert!(truncated_acc.ends_with(".pdf"));
        assert!(!truncated_acc.starts_with("e\u{0301}"));
        assert!(!truncated_acc.contains("…\u{0301}"));

        let emoji_zwj = "👨\u{200D}👩\u{200D}👧\u{200D}👦_familia_viagem_2026_fotos.jpg";
        let truncated_zwj = middle_truncate(emoji_zwj, |s| super::grapheme_clusters(s).len() <= 12);
        assert!(truncated_zwj.starts_with("👨\u{200D}👩\u{200D}👧\u{200D}👦"));
        assert!(truncated_zwj.ends_with(".jpg"));

        let flag = "🇧🇷_documento_muito_extenso_aqui.txt";
        let truncated_flag = middle_truncate(flag, |s| super::grapheme_clusters(s).len() <= 12);
        assert!(truncated_flag.starts_with("🇧🇷"));
        assert!(truncated_flag.ends_with(".txt"));
    }

    #[test]
    fn modal_keys_ignores_enter_on_first_frame_and_wipes_secret() {
        let ctx = egui::Context::default();
        let enter_input = || egui::RawInput {
            events: vec![egui::Event::Key {
                key: egui::Key::Enter,
                physical_key: None,
                pressed: true,
                repeat: false,
                modifiers: egui::Modifiers::NONE,
            }],
            ..Default::default()
        };
        let mut frame0 = (false, false);
        let mut out = ctx.run_ui(enter_input(), |ui| {
            frame0 = super::modal_keys(ui.ctx(), "test-modal");
        });
        out.textures_delta.clear();
        assert_eq!(frame0, (false, false));

        let mut frame1 = (false, false);
        let mut out = ctx.run_ui(enter_input(), |ui| {
            frame1 = super::modal_keys(ui.ctx(), "test-modal");
        });
        out.textures_delta.clear();
        assert_eq!(frame1, (false, true));

        let mut secret = "super-secret".to_string();
        super::wipe_secret_field(&mut secret);
        assert!(secret.is_empty());
    }
}
