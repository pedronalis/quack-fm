//! Bottom status bar: counts on the left; free space and the index on the right.

use egui::{CornerRadius, Rect, Ui, pos2, vec2};

use qk_core::{SpaceInfo, format_size};

use crate::deco;
use crate::theme::Palette;

/// State of the global index, as the status bar tells it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum IndexState {
    #[default]
    Unknown,
    Building { scanned: usize },
    Ready { total: usize },
    Failed,
}

pub struct StatusInfo {
    /// "12 items", "6 results", "No access".
    pub counted: String,
    pub selected: usize,
    /// Total size of the selected files, when known.
    pub selected_bytes: Option<u64>,
    pub space: Option<SpaceInfo>,
    pub index: IndexState,
    pub message: Option<String>,
    /// A running or paused operation, as it reads ("Copying 3 items · 37 %"),
    /// and its progress; shown instead of the free space.
    pub op: Option<(String, f32)>,
    /// Said after the count and the selection ("4.2 GB in total").
    pub suffix: Option<String>,
    /// The version that is out, newer than this one.
    pub release: Option<String>,
}

/// "1 item", "12 items", "6 results".
pub fn count(n: usize, singular: &str, plural: &str) -> String {
    if n == 1 { format!("1 {singular}") } else { format!("{} {plural}", grouped(n)) }
}

/// "1 file", "1,284,902 files".
pub fn files(n: usize) -> String {
    count(n, tr!("file", "arquivo"), tr!("files", "arquivos"))
}

/// Groups thousands: "1,284,902".
pub fn grouped(n: usize) -> String {
    qk_core::format::grouped(n as i64)
}

/// The index's progress without a total: a quarter-long segment that moves
/// one step per reported batch.
pub fn shuttle(painter: &egui::Painter, palette: &Palette, bar: Rect, scanned: usize) {
    const STEPS: usize = 24;
    painter.rect_filled(bar, CornerRadius::same(1), palette.raised);
    let at = (scanned / 500) % STEPS;
    let span = bar.width() * 0.25;
    let start = bar.left() + (bar.width() - span) * (at as f32 / (STEPS - 1) as f32);
    let fill = Rect::from_min_max(pos2(start, bar.top()), pos2(start + span, bar.bottom()));
    painter.rect_filled(fill, CornerRadius::same(1), palette.text);
}

/// Whether the notice of a newer version was clicked.
pub fn show(ui: &mut Ui, palette: &Palette, info: &StatusInfo) -> bool {
    let rect = ui.max_rect();
    let painter = ui.painter();
    deco::rule(painter, pos2(rect.left(), rect.top() + 0.5), pos2(rect.right(), rect.top() + 0.5), palette.separator, palette);

    let font = palette.text_font(11.5);
    let inner = rect.shrink2(vec2(16.0, 0.0));
    let mut right = inner.right();

    // Index state, rightmost: a dot and a sentence.
    if let IndexState::Building { scanned } = info.index {
        // A bar whose segment steps along with every batch the indexer reports:
        // no total is known while the disks are walked.
        let bar = Rect::from_min_max(pos2(right - 80.0, rect.center().y - 1.0), pos2(right, rect.center().y + 1.0));
        shuttle(painter, palette, bar, scanned);
        let text = trf!("Building the index · {}", "Montando o índice · {}", files(scanned));
        let area = Rect::from_min_max(pos2(inner.left(), inner.top()), pos2(bar.left() - 8.0, inner.bottom()));
        let drawn = deco::label_right(ui, area, &text, font.clone(), palette.text_secondary);
        right = drawn.left() - 21.0;
        painter.line_segment(
            [pos2(right + 9.0, rect.center().y - 6.0), pos2(right + 9.0, rect.center().y + 6.0)],
            egui::Stroke::new(palette.hairline(), palette.separator_strong),
        );
    }
    let index_text = match info.index {
        IndexState::Unknown | IndexState::Building { .. } => None,
        IndexState::Ready { total } => Some(trf!("Index ready · {}", "Índice pronto · {}", files(total))),
        IndexState::Failed => Some(tr!("Index unavailable", "Índice indisponível").to_string()),
    };
    if let Some(text) = index_text {
        let area = Rect::from_min_max(pos2(inner.left(), inner.top()), pos2(right, inner.bottom()));
        let drawn = deco::label_right(ui, area, &text, font.clone(), palette.text_tertiary);
        let dot = pos2(drawn.left() - 9.0, rect.center().y);
        let color = if matches!(info.index, IndexState::Ready { .. }) { palette.text } else { palette.text_tertiary };
        painter.circle_filled(dot, 6.0, color.gamma_multiply(0.12));
        painter.circle_filled(dot, 3.0, color);
        right = dot.x - 9.0 - 12.0;
        painter.line_segment(
            [pos2(right, rect.center().y - 6.0), pos2(right, rect.center().y + 6.0)],
            egui::Stroke::new(palette.hairline(), palette.separator_strong),
        );
        right -= 12.0;
    }

    if let Some((title, fraction)) = &info.op {
        let bar = Rect::from_min_max(pos2(right - 80.0, rect.center().y - 1.0), pos2(right, rect.center().y + 1.0));
        painter.rect_filled(bar, CornerRadius::same(1), palette.raised);
        let frac = if fraction.is_finite() { fraction.clamp(0.0, 1.0) } else { 0.0 };
        let fill = Rect::from_min_max(bar.min, pos2(bar.left() + bar.width() * frac, bar.bottom()));
        painter.rect_filled(fill, CornerRadius::same(1), palette.text);
        let area = Rect::from_min_max(pos2(inner.left(), inner.top()), pos2(bar.left() - 8.0, inner.bottom()));
        let drawn = deco::label_right(ui, area, title, font.clone(), palette.text_secondary);
        crate::icons::paint(
            painter,
            Rect::from_center_size(pos2(drawn.left() - 12.0, rect.center().y), egui::Vec2::splat(13.0)),
            crate::icons::Icon::Copy,
            palette.text_tertiary,
        );
        right = drawn.left() - 30.0;
    } else if let Some(space) = info.space {
        let bar = Rect::from_min_max(pos2(right - 64.0, rect.center().y - 1.0), pos2(right, rect.center().y + 1.0));
        painter.rect_filled(bar, CornerRadius::same(1), palette.raised);
        let used = 1.0 - space.free as f32 / space.total.max(1) as f32;
        let fill = Rect::from_min_max(bar.min, pos2(bar.left() + bar.width() * used.clamp(0.0, 1.0), bar.bottom()));
        painter.rect_filled(fill, CornerRadius::same(1), palette.text_tertiary);
        right = bar.left() - 8.0;
        let text = trf!("{} free of {}", "{} livres de {}", format_size(space.free), format_size(space.total));
        let area = Rect::from_min_max(pos2(inner.left(), inner.top()), pos2(right, inner.bottom()));
        let drawn = deco::label_right(ui, area, &text, font.clone(), palette.text_tertiary);
        right = drawn.left() - 16.0;
    }

    let mut clicked = false;
    if let Some(version) = &info.release {
        let divider = right - 3.0;
        painter.line_segment(
            [pos2(divider, rect.center().y - 6.0), pos2(divider, rect.center().y + 6.0)],
            egui::Stroke::new(palette.hairline(), palette.separator_strong),
        );
        let area = Rect::from_min_max(inner.min, pos2((divider - 9.0).max(inner.left()), inner.bottom()));
        let text = trf!("Version {version} is out", "Versão {version} disponível");
        let (drawn, hit) = deco::web_link(ui, palette, area, &text, font.clone(), palette.text);
        clicked = hit;
        right = drawn.left() - 16.0;
    }

    let left = match &info.message {
        Some(message) => (message.clone(), palette.text_secondary),
        None => {
            let mut counted = info.counted.clone();
            if info.selected > 0 {
                let (n, s) = (grouped(info.selected), if info.selected == 1 { "" } else { "s" });
                counted.push_str(&trf!(" · {n} selected", " · {n} selecionado{s}"));
                if let Some(bytes) = info.selected_bytes {
                    counted.push_str(&format!(", {}", format_size(bytes)));
                }
            }
            if let Some(suffix) = &info.suffix {
                counted.push_str(&format!(" · {suffix}"));
            }
            (counted, palette.text_tertiary)
        }
    };
    let area = Rect::from_min_max(inner.min, pos2(right.max(inner.left() + 1.0), inner.bottom()));
    deco::label_in(ui, area, &left.0, font, left.1);
    clicked
}

#[cfg(test)]
mod tests {
    use super::grouped;

    #[test]
    fn groups_thousands() {
        assert_eq!(grouped(12), "12");
        assert_eq!(grouped(1284902), "1,284,902");
        assert_eq!(grouped(100000), "100,000");
    }
}
