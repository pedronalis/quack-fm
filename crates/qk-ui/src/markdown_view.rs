//! A Markdown document drawn formatted: headings, paragraphs with emphasis
//! and inline code, lists, quotes, code blocks, rules and tables. The pane draws it
//! small and clipped; Quick Look draws it full size in a scroll area.

use std::sync::Arc;

use egui::text::{LayoutJob, TextWrapping};
use egui::{Color32, CornerRadius, Galley, Rect, Stroke, TextFormat, Ui, pos2, vec2};

use crate::deco;
use crate::preview_cache::{MarkdownDoc, MdBlock, MdSpan};
use crate::theme::Palette;

/// One block laid out, at `y` from the top of the document.
#[derive(Clone)]
struct Placed {
    galley: Option<Arc<Galley>>,
    x: f32,
    y: f32,
    h: f32,
    kind: Kind,
}

#[derive(Clone, Copy, PartialEq)]
enum Kind {
    Text,
    /// A list item's bullet or number, drawn left of the text.
    Marker,
    Quote,
    Code,
    Rule,
    /// The line under a table row.
    RowLine,
}

/// Lays `doc` out `width` wide, with body text at `size`, stopping once
/// past `limit` (what is below is never seen).
fn place(ui: &Ui, palette: &Palette, doc: &MarkdownDoc, width: f32, size: f32, limit: f32, query: &str) -> (Vec<Placed>, f32, Vec<f32>) {
    let mut out = Vec::new();
    let mut matches = Vec::new();
    let needle = query.trim().to_lowercase();
    let mut y = 0.0;
    let gap = size * 0.75;
    let pad = size * 0.8;
    let layout = |job: LayoutJob| ui.fonts_mut(|f| f.layout_job(job));
    let record_matches = |text: &str, block_y: f32, matches: &mut Vec<f32>| {
        if needle.is_empty() {
            return;
        }
        let low = text.to_lowercase();
        let mut from = 0;
        while let Some(pos) = low[from..].find(&needle) {
            matches.push(block_y);
            from += pos + needle.len();
        }
    };
    let spans_text = |spans: &[MdSpan]| -> String {
        let mut buf = String::new();
        for s in spans {
            buf.push_str(&s.text);
        }
        buf
    };
    for (index, block) in doc.blocks.iter().enumerate() {
        if y > limit {
            break;
        }
        if index > 0 {
            y += match block {
                MdBlock::Item { .. } if matches!(doc.blocks[index - 1], MdBlock::Item { .. }) => size * 0.3,
                MdBlock::Heading { .. } => gap * 1.6,
                _ => gap,
            };
        }
        match block {
            MdBlock::Heading { level, spans } => {
                let (scale, strong) = match level {
                    1 => (1.75, true),
                    2 => (1.4, true),
                    3 => (1.15, true),
                    _ => (1.0, false),
                };
                let font = if strong { palette.strong_font(size * scale) } else { palette.medium_font(size) };
                if !needle.is_empty() {
                    record_matches(&spans_text(spans), y, &mut matches);
                }
                let galley = layout(job(palette, spans, size * scale, font.clone(), font, palette.text, width, &needle));
                let h = galley.size().y;
                out.push(Placed { galley: Some(galley), x: 0.0, y, h, kind: Kind::Text });
                y += h;
            }
            MdBlock::Paragraph(spans) => {
                if !needle.is_empty() {
                    record_matches(&spans_text(spans), y, &mut matches);
                }
                let galley = layout(job(palette, spans, size, palette.text_font(size), palette.strong_font(size), palette.text, width, &needle));
                let h = galley.size().y;
                out.push(Placed { galley: Some(galley), x: 0.0, y, h, kind: Kind::Text });
                y += h;
            }
            MdBlock::Item { depth, number, spans } => {
                let indent = f32::from(*depth) * size * 1.4;
                let marker_w = size * 1.5;
                let mark = number.map_or_else(|| "•".to_string(), |n| format!("{n}."));
                let mut marker = LayoutJob::default();
                marker.append(&mark, 0.0, format(palette.text_font(size), palette.text_tertiary));
                let marker = layout(marker);
                let text_w = (width - indent - marker_w).max(size * 4.0);
                if !needle.is_empty() {
                    record_matches(&spans_text(spans), y, &mut matches);
                }
                let galley = layout(job(palette, spans, size, palette.text_font(size), palette.strong_font(size), palette.text, text_w, &needle));
                let h = galley.size().y;
                out.push(Placed { galley: Some(marker), x: indent, y, h: 0.0, kind: Kind::Marker });
                out.push(Placed { galley: Some(galley), x: indent + marker_w, y, h, kind: Kind::Text });
                y += h;
            }
            MdBlock::Quote(spans) => {
                let bar = size * 1.1;
                if !needle.is_empty() {
                    record_matches(&spans_text(spans), y, &mut matches);
                }
                let galley = layout(job(palette, spans, size, palette.text_font(size), palette.strong_font(size), palette.text_secondary, (width - bar).max(size * 4.0), &needle));
                let h = galley.size().y;
                out.push(Placed { galley: Some(galley), x: bar, y, h, kind: Kind::Quote });
                y += h;
            }
            MdBlock::Code { text, .. } => {
                if !needle.is_empty() {
                    record_matches(text, y, &mut matches);
                }
                let mut code = LayoutJob::default();
                append_highlighted(&mut code, text, format(palette.mono_font(size * 0.9), palette.text), palette, &needle);
                code.wrap = TextWrapping { max_width: (width - 2.0 * pad).max(size * 4.0), ..Default::default() };
                let galley = layout(code);
                let h = galley.size().y + 2.0 * pad * 0.75;
                out.push(Placed { galley: Some(galley), x: pad, y, h, kind: Kind::Code });
                y += h;
            }
            MdBlock::Rule => {
                out.push(Placed { galley: None, x: 0.0, y: y + size * 0.5, h: size, kind: Kind::Rule });
                y += size;
            }
            MdBlock::Table { rows, header } => {
                y = table(ui, palette, rows, *header, width, size, y, limit, &needle, &mut matches, &mut out);
            }
        }
    }
    (out, y, matches)
}

/// Lays a table out from `y`, each column as wide as its longest cell when
/// they all fit, the widest ones sharing what is left when they don't, and
/// cells wrapping inside their column. Returns where the table ends.
#[allow(clippy::too_many_arguments)]
fn table(
    ui: &Ui,
    palette: &Palette,
    rows: &[Vec<String>],
    header: bool,
    width: f32,
    size: f32,
    mut y: f32,
    limit: f32,
    needle: &str,
    matches: &mut Vec<f32>,
    out: &mut Vec<Placed>,
) -> f32 {
    let size = size * 0.92;
    let cols = rows.iter().map(Vec::len).max().unwrap_or(0);
    if cols == 0 {
        return y;
    }
    let gap = size * 1.1;
    let font = |row: usize| if header && row == 0 { palette.strong_font(size) } else { palette.text_font(size) };
    let layout = |text: &str, font: egui::FontId, wrap: f32, hi: &str| {
        let mut job = LayoutJob::default();
        append_highlighted(&mut job, text, format(font, palette.text), palette, hi);
        job.wrap = TextWrapping { max_width: wrap, ..Default::default() };
        ui.fonts_mut(|f| f.layout_job(job))
    };
    // Natural widths from the rows that can be seen, at most a few hundred.
    let mut natural = vec![0.0f32; cols];
    for (r, row) in rows.iter().enumerate().take(400) {
        for (c, cell) in row.iter().enumerate() {
            let w = layout(cell, font(r), f32::INFINITY, "").size().x;
            natural[c] = natural[c].max(w);
        }
    }
    // Columns never squeeze below a readable width: the view scrolls sideways.
    let widths = share(&natural, (width - gap * (cols - 1) as f32).max(0.0), size * 8.0);
    let pad = size * 0.45;
    for (r, row) in rows.iter().enumerate() {
        if y > limit {
            break;
        }
        let mut x = 0.0;
        let mut h: f32 = size;
        let top = y + pad;
        for (c, cell) in row.iter().enumerate() {
            if !needle.is_empty() {
                let low = cell.to_lowercase();
                let mut from = 0;
                while let Some(pos) = low[from..].find(needle) {
                    matches.push(top);
                    from += pos + needle.len();
                }
            }
            let galley = layout(cell, font(r), widths[c], needle);
            let cell_h = galley.size().y;
            h = h.max(cell_h);
            out.push(Placed { galley: Some(galley), x, y: top, h: cell_h, kind: Kind::Text });
            x += widths[c] + gap;
        }
        y = top + h + pad;
        out.push(Placed { galley: None, x: 0.0, y, h: 1.0, kind: Kind::RowLine });
    }
    y
}

/// Column widths for `natural` in `room`: all of them when they fit;
/// otherwise the narrow columns keep theirs and the rest share evenly,
/// none under `least` (or its own width, when that is less).
fn share(natural: &[f32], room: f32, least: f32) -> Vec<f32> {
    if natural.iter().sum::<f32>() <= room {
        return natural.to_vec();
    }
    let mut fixed = vec![false; natural.len()];
    loop {
        let open = fixed.iter().filter(|f| !**f).count().max(1);
        let left: f32 = room - natural.iter().zip(&fixed).filter(|(_, f)| **f).map(|(w, _)| w).sum::<f32>();
        let each = left / open as f32;
        let mut changed = false;
        for (c, w) in natural.iter().enumerate() {
            if !fixed[c] && *w <= each {
                fixed[c] = true;
                changed = true;
            }
        }
        if !changed {
            return natural.iter().zip(&fixed).map(|(w, f)| if *f { *w } else { each.max(least.min(*w)) }).collect();
        }
    }
}

/// A layout kept between frames: laying a long document or a spreadsheet out
/// costs tens of milliseconds, so it is redone only when the document, the
/// width, the size or the look changes.
struct Layout {
    doc: Arc<MarkdownDoc>,
    key: egui::Id,
    placed: Vec<Placed>,
    /// Prefix maxima of painted block bottoms, including list markers.
    bottoms: Vec<f32>,
    /// Y-offset of each case-insensitive search match in document space.
    matches: Vec<f32>,
    height: f32,
    /// How far right the content reaches: a wide table passes `width`.
    reach: f32,
}

#[allow(clippy::too_many_arguments)]
fn laid_out(ui: &Ui, palette: &Palette, doc: &Arc<MarkdownDoc>, width: f32, size: f32, limit: f32, id: egui::Id, query: &str) -> Arc<Layout> {
    let needle = query.trim().to_lowercase();
    let key = egui::Id::unique(([
        width.to_bits(),
        size.to_bits(),
        limit.to_bits(),
        palette.ppp.to_bits(),
        u32::from_ne_bytes(palette.text.to_array()),
        u32::from(palette.dark),
    ], palette.text_font(size), palette.strong_font(size), palette.medium_font(size), palette.mono_font(size),
        [palette.text_secondary, palette.text_tertiary, palette.raised, palette.separator, palette.separator_strong],
        palette.m.dialog_radius,
        &needle));
    let kept: Option<Arc<Layout>> = ui.ctx().data(|d| d.get_temp(id));
    if let Some(layout) = kept.filter(|l| l.key == key && Arc::ptr_eq(&l.doc, doc)) {
        return layout;
    }
    let (placed, height, matches) = place(ui, palette, doc, width, size, limit, &needle);
    let reach = placed.iter().filter_map(|p| p.galley.as_ref().map(|g| p.x + g.size().x)).fold(width, f32::max);
    let mut bottom = 0.0_f32;
    let bottoms = placed.iter().map(|p| {
        bottom = bottom.max(p.y + p.h.max(p.galley.as_ref().map_or(0.0, |g| g.size().y)));
        bottom
    }).collect();
    let layout = Arc::new(Layout { doc: doc.clone(), key, placed, bottoms, matches, height, reach });
    ui.ctx().data_mut(|d| d.insert_temp(id, layout.clone()));
    layout
}

fn format(font: egui::FontId, color: Color32) -> TextFormat {
    TextFormat { font_id: font, color, ..Default::default() }
}

fn append_highlighted(job: &mut LayoutJob, text: &str, base: TextFormat, palette: &Palette, needle: &str) {
    if needle.is_empty() || text.is_empty() {
        job.append(text, 0.0, base);
        return;
    }
    let mut char_starts = Vec::new();
    let mut low = String::with_capacity(text.len());
    let mut low_starts = Vec::new();
    for (byte_idx, ch) in text.char_indices() {
        char_starts.push(byte_idx);
        for lch in ch.to_lowercase() {
            low_starts.push((low.len(), char_starts.len() - 1));
            low.push(lch);
        }
    }
    let mut ranges: Vec<(usize, usize)> = Vec::new();
    let mut from = 0;
    while let Some(pos) = low[from..].find(needle) {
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
            let e = char_starts.get(ec).copied().unwrap_or(text.len());
            if s < e && text.is_char_boundary(s) && text.is_char_boundary(e) {
                ranges.push((s, e));
            }
        }
        from = end_low;
    }
    if ranges.is_empty() {
        job.append(text, 0.0, base);
        return;
    }
    let mut cursor = 0;
    for (s, e) in ranges {
        if s < cursor {
            continue;
        }
        if s > cursor {
            job.append(&text[cursor..s], 0.0, base.clone());
        }
        let mut hi = base.clone();
        hi.color = palette.selection_text;
        hi.background = palette.selection;
        job.append(&text[s..e], 0.0, hi);
        cursor = e;
    }
    if cursor < text.len() {
        job.append(&text[cursor..], 0.0, base);
    }
}

/// One block's spans as a wrapped text job.
#[allow(clippy::too_many_arguments)]
fn job(palette: &Palette, spans: &[MdSpan], size: f32, plain: egui::FontId, strong: egui::FontId, color: Color32, width: f32, needle: &str) -> LayoutJob {
    let mut job = LayoutJob::default();
    for span in spans {
        let mut f = if span.code {
            // `size` is unscaled so `mono_font` applies `text_scale` exactly once.
            let mut f = format(palette.mono_font(size * 0.9), color);
            f.background = palette.raised;
            f
        } else {
            format(if span.strong { strong.clone() } else { plain.clone() }, color)
        };
        f.italics = span.emph;
        append_highlighted(&mut job, &span.text, f, palette, needle);
    }
    job.wrap = TextWrapping { max_width: width, ..Default::default() };
    job
}

/// Draws the laid-out blocks with the document's top left at `origin`.
fn paint_placed(ui: &Ui, palette: &Palette, layout: &Layout, origin: egui::Pos2, width: f32, clip: Rect) {
    let painter = ui.painter().with_clip_rect(clip);
    let first = layout.bottoms.partition_point(|bottom| origin.y + bottom < clip.top());
    for block in &layout.placed[first..] {
        let top = origin.y + block.y;
        if top > clip.bottom() {
            break;
        }
        let height = block.h.max(block.galley.as_ref().map_or(0.0, |g| g.size().y));
        if top + height < clip.top() {
            continue;
        }
        match block.kind {
            Kind::Code => {
                let card = Rect::from_min_size(pos2(origin.x, top), vec2(width, block.h));
                painter.rect_filled(card, CornerRadius::same(palette.m.dialog_radius / 2), palette.raised);
            }
            Kind::Quote => {
                let x = origin.x + block.x * 0.25;
                painter.line_segment(
                    [pos2(x, top), pos2(x, top + block.h)],
                    Stroke::new(2.0, palette.separator_strong),
                );
            }
            Kind::Rule => {
                deco::rule(&painter, pos2(origin.x, top), pos2(origin.x + width, top), palette.separator, palette);
            }
            Kind::RowLine => {
                deco::rule(&painter, pos2(origin.x, top), pos2(origin.x + width, top), palette.separator, palette);
            }
            Kind::Text | Kind::Marker => {}
        }
        if let Some(galley) = &block.galley {
            let y = if block.kind == Kind::Code { top + (block.h - galley.size().y) * 0.5 } else { top };
            painter.galley(pos2(origin.x + block.x, y), galley.clone(), palette.text);
        }
    }
}

/// The start of the document, small, clipped to `area` (the pane's art).
pub fn paint_fit(ui: &Ui, palette: &Palette, doc: &Arc<MarkdownDoc>, area: Rect) {
    let layout = laid_out(ui, palette, doc, area.width().max(1.0), 11.0, area.height().max(0.0), egui::Id::unique("quack-md-fit"), "");
    paint_placed(ui, palette, &layout, area.min, area.width(), area);
}

/// The whole document in a scroll area filling `area`, with optional find highlight and scroll.
pub fn show(
    ui: &mut Ui,
    palette: &Palette,
    doc: &Arc<MarkdownDoc>,
    area: Rect,
    salt: &str,
    query: &str,
    target_match: Option<usize>,
) {
    let mut child = ui.new_child(egui::UiBuilder::new().max_rect(area));
    // Tables (a spreadsheet's above all) take the whole width, and scroll
    // sideways when their columns still don't fit.
    let has_table = doc.blocks.iter().any(|b| matches!(b, MdBlock::Table { .. }));
    let mut scroll = if has_table { egui::ScrollArea::both() } else { egui::ScrollArea::vertical() };
    let id = egui::Id::unique((ui.ctx().viewport_id(), salt, "layout"));
    let room = area.width().max(1.0);
    let width = if has_table { (room - 48.0).max(80.0) } else { room.min(760.0) };
    let layout = laid_out(ui, palette, doc, width, 15.0, f32::INFINITY, id, query);
    if let Some(idx) = target_match {
        if let Some(&target_y) = layout.matches.get(idx % layout.matches.len().max(1)) {
            scroll = scroll.vertical_scroll_offset((target_y - area.height() * 0.4).max(0.0));
        }
    }
    scroll.id_salt(salt).auto_shrink([false, false]).show(&mut child, |ui| {
        let room = ui.available_width().max(1.0);
        let width = if has_table { (room - 48.0).max(80.0) } else { room.min(760.0) };
        let layout = laid_out(ui, palette, doc, width, 15.0, f32::INFINITY, id, query);
        let left = ((room - width) * 0.5).max(0.0);
        let (rect, _) = ui.allocate_exact_size(vec2(room.max(left + layout.reach + left), layout.height + 8.0), egui::Sense::hover());
        let origin = pos2(rect.left() + left, rect.top());
        paint_placed(ui, palette, &layout, origin, layout.reach, ui.clip_rect());
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn layout_is_reused_and_font_changes_invalidate_it() {
        let ctx = egui::Context::default();
        crate::theme::apply(&ctx, crate::theme::Look::from_config(&qk_core::Config::default()));
        let doc = Arc::new(MarkdownDoc {
            blocks: vec![MdBlock::Paragraph(vec![MdSpan { text: "a long paragraph ".repeat(20), ..Default::default() }]),
                MdBlock::Table { rows: vec![vec!["value".into(), "another cell".into()]; 400], header: true }],
            ..Default::default()
        });
        let mut output = ctx.run_ui(egui::RawInput::default(), |ui| {
                let palette = Palette::new(true);
                let id = egui::Id::unique("test-layout");
                let first = laid_out(ui, &palette, &doc, 500.0, 15.0, f32::INFINITY, id, "");
                assert!(Arc::ptr_eq(&first, &laid_out(ui, &palette, &doc, 500.0, 15.0, f32::INFINITY, id, "")));
                assert!(first.bottoms.windows(2).all(|p| p[0] <= p[1]));
                let mut scaled = palette;
                scaled.text_scale *= 1.5;
                let bigger = laid_out(ui, &scaled, &doc, 500.0, 15.0, f32::INFINITY, id, "");
                assert!(!Arc::ptr_eq(&first, &bigger));
                assert!(bigger.height > first.height);
                assert!(!Arc::ptr_eq(&bigger, &laid_out(ui, &scaled, &doc, 400.0, 15.0, f32::INFINITY, id, "")));
        });
        output.textures_delta.clear();
    }

    #[test]
    fn narrow_columns_keep_their_width_and_wide_ones_share() {
        assert_eq!(share(&[10.0, 20.0], 100.0, 5.0), [10.0, 20.0]);
        assert_eq!(share(&[10.0, 200.0, 300.0], 110.0, 5.0), [10.0, 50.0, 50.0]);
        assert_eq!(share(&[100.0, 100.0], 10.0, 30.0), [30.0, 30.0]);
        assert_eq!(share(&[100.0, 20.0, 100.0], 10.0, 30.0), [30.0, 20.0, 30.0]);
    }
}
